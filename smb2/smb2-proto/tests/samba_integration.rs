// SPDX-License-Identifier: GPL-2.0-only
//! End-to-end integration tests running `smb2-proto` against a real
//! unprivileged local Samba (`smbd`) instance - the same SMB server TrueNAS
//! runs.

use smb2_proto::{
	ClientConfig, DIALECT_SMB_210, DIALECT_SMB_302, DIALECT_SMB_311, SMB2_RESTART_SCANS,
	STATUS_NO_MORE_FILES, SmbClient, SmbError, Transport,
};
use std::{
	fs,
	io::{Read, Write},
	net::{TcpListener, TcpStream},
	path::{Path, PathBuf},
	process::{Child, Command, Stdio},
	thread,
	time::{Duration, Instant},
};

struct TcpTransport(TcpStream);

impl Transport for TcpTransport {
	fn write_all(&mut self, buf: &[u8]) -> smb2_proto::Result<()> {
		self.0
			.write_all(buf)
			.map_err(|_| SmbError::Transport("tcp write failed"))
	}

	fn read_exact(&mut self, buf: &mut [u8]) -> smb2_proto::Result<()> {
		self.0
			.read_exact(buf)
			.map_err(|_| SmbError::Transport("tcp read failed"))
	}
}

struct SambaFixture {
	child: Child,
	port: u16,
	root: PathBuf,
	share_dir: PathBuf,
	user: String,
	pass: String,
}

impl SambaFixture {
	fn start(tag: &str, max_protocol: &str, require_signing: bool) -> Self {
		let port = {
			let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
			l.local_addr().unwrap().port()
		};
		let root = std::env::temp_dir().join(format!(
			"smb2_proto_test_{tag}_{}_{}",
			std::process::id(),
			port
		));
		let _ = fs::remove_dir_all(&root);
		let share_dir = root.join("share");
		let state_dir = root.join("state");
		let lock_dir = root.join("lock");
		let cache_dir = root.join("cache");
		let priv_dir = root.join("private");
		let log_dir = root.join("logs");
		for d in [
			&share_dir, &state_dir, &lock_dir, &cache_dir, &priv_dir, &log_dir,
		] {
			fs::create_dir_all(d).expect("mkdir samba dir");
		}
		fs::write(
			share_dir.join("hello.txt"),
			b"hello from truenas-like samba!",
		)
		.unwrap();

		let user = std::env::var("USER").unwrap_or_else(|_| "lucy".into());
		let pass = "TestPass123!".to_owned();

		let smb_conf = root.join("smb.conf");
		let signing = if require_signing {
			"mandatory"
		} else {
			"desired"
		};
		let conf_text = format!(
			"[global]\n\
			workgroup = WORKGROUP\n\
			netbios name = TESTNAS\n\
			server min protocol = SMB2_02\n\
			server max protocol = {max_protocol}\n\
			server signing = {signing}\n\
			smb encrypt = default\n\
			security = user\n\
			passdb backend = smbpasswd:{priv}/smbpasswd\n\
			map to guest = Bad User\n\
			interfaces = 127.0.0.1\n\
			bind interfaces only = yes\n\
			smb ports = {port}\n\
			lock directory = {lock}\n\
			state directory = {state}\n\
			cache directory = {cache}\n\
			private dir = {priv}\n\
			pid directory = {lock}\n\
			ncalrpc dir = {lock}/ncalrpc\n\
			log file = {logs}/smbd.log\n\
			log level = 2\n\
			load printers = no\n\
			printing = bsd\n\
			disable spoolss = yes\n\
			\n\
			[media]\n\
			path = {share}\n\
			read only = no\n\
			guest ok = yes\n\
			browseable = yes\n",
			priv = priv_dir.display(),
			lock = lock_dir.display(),
			state = state_dir.display(),
			cache = cache_dir.display(),
			logs = log_dir.display(),
			share = share_dir.display(),
		);
		fs::write(&smb_conf, conf_text).unwrap();

		// Populate smbpasswd with our test user using pdbedit.
		let mut pdbedit = Command::new("pdbedit")
			.args(["-s", smb_conf.to_str().unwrap(), "-a", "-t", "-u", &user])
			.stdin(Stdio::piped())
			.stdout(Stdio::null())
			.stderr(Stdio::piped())
			.spawn()
			.expect("spawn pdbedit");
		{
			let stdin = pdbedit.stdin.as_mut().unwrap();
			writeln!(stdin, "{pass}").unwrap();
			writeln!(stdin, "{pass}").unwrap();
		}
		let pdb_out = pdbedit.wait_with_output().unwrap();
		assert!(
			pdb_out.status.success(),
			"pdbedit failed: {}",
			String::from_utf8_lossy(&pdb_out.stderr)
		);

		let child = Command::new("smbd")
			.args([
				"-F",
				"--no-process-group",
				"-s",
				smb_conf.to_str().unwrap(),
				"-p",
				&port.to_string(),
			])
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.spawn()
			.expect("spawn smbd");

		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			if TcpStream::connect(("127.0.0.1", port)).is_ok() {
				break;
			}
			assert!(
				Instant::now() < deadline,
				"smbd did not listen on port {port}; log:\n{}",
				fs::read_to_string(log_dir.join("smbd.log")).unwrap_or_default()
			);
			thread::sleep(Duration::from_millis(40));
		}

		Self {
			child,
			port,
			root,
			share_dir,
			user,
			pass,
		}
	}

	fn config(&self, guest: bool) -> ClientConfig {
		ClientConfig {
			server: "127.0.0.1".into(),
			share: "media".into(),
			username: if guest {
				String::new()
			} else {
				self.user.clone()
			},
			password: if guest {
				String::new()
			} else {
				self.pass.clone()
			},
			domain: String::new(),
			workstation: "NT4PPC".into(),
			client_guid: *b"MACINTOSHNT4SMB2",
			preauth_salt: [0x5A; 32],
			client_challenge: [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0],
			random_session_key: [0x33; 16],
			fallback_filetime: 0x01DB_0000_0000_0000,
		}
	}

	fn connect(&self, guest: bool) -> SmbClient<TcpTransport> {
		let stream = TcpStream::connect(("127.0.0.1", self.port)).expect("tcp connect");
		stream
			.set_read_timeout(Some(Duration::from_secs(5)))
			.unwrap();
		stream
			.set_write_timeout(Some(Duration::from_secs(5)))
			.unwrap();
		SmbClient::connect(TcpTransport(stream), &self.config(guest)).unwrap_or_else(|e| {
			let log = fs::read_to_string(self.root.join("logs/smbd.log")).unwrap_or_default();
			panic!("SMB connect failed: {e}\nsmbd log:\n{log}");
		})
	}
}

impl Drop for SambaFixture {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		let _ = fs::remove_dir_all(&self.root);
	}
}

fn utf16(s: &str) -> Vec<u16> {
	s.encode_utf16().collect()
}

fn exercise_file_ops(client: &mut SmbClient<TcpTransport>, share_dir: &Path) {
	// 1. Open root dir and query volume info + directory listing.
	let root = client
		.create(
			&[],
			0x0010_0081,
			0,
			0x07,
			1,           /* FILE_OPEN */
			0x0000_0001, /* DIRECTORY */
		)
		.expect("open root dir");
	let vol_info = client
		.query_fs_info(root.file_id, 1 /* FileFsVolumeInformation */, 4096)
		.expect("query FileFsVolumeInformation");
	assert!(vol_info.len() >= 18);
	let size_info = client
		.query_fs_info(root.file_id, 3 /* FileFsSizeInformation */, 4096)
		.expect("query FileFsSizeInformation");
	assert!(size_info.len() >= 24);
	let attr_info = client
		.query_fs_info(root.file_id, 5 /* FileFsAttributeInformation */, 4096)
		.expect("query FileFsAttributeInformation");
	assert!(attr_info.len() >= 12);

	let dir_buf = client
		.query_directory(
			root.file_id,
			3, // FileBothDirectoryInformation
			SMB2_RESTART_SCANS,
			&utf16("*"),
			16384,
		)
		.expect("query root dir");
	assert!(!dir_buf.is_empty());
	// Subsequent query with no restart must report STATUS_NO_MORE_FILES.
	let end_err = client
		.query_directory(root.file_id, 3, 0, &utf16("*"), 16384)
		.unwrap_err();
	assert_eq!(end_err, SmbError::NtStatus(STATUS_NO_MORE_FILES));
	client.close(root.file_id).expect("close root");

	// 2. Read existing file.
	let existing = client
		.create(
			&utf16("hello.txt"),
			0x0012_0089, // FILE_GENERIC_READ
			0,
			0x07,
			1,           // FILE_OPEN
			0x0000_0040, // FILE_NON_DIRECTORY_FILE
		)
		.expect("open hello.txt");
	assert_eq!(existing.end_of_file, 30);
	let data = client
		.read(existing.file_id, 0, 4096)
		.expect("read hello.txt");
	assert_eq!(data, b"hello from truenas-like samba!");
	let basic = client
		.query_file_info(existing.file_id, 4 /* FileBasicInformation */, 256)
		.expect("query FileBasicInformation");
	assert_eq!(basic.len(), 40);
	let std_info = client
		.query_file_info(existing.file_id, 5 /* FileStandardInformation */, 256)
		.expect("query FileStandardInformation");
	assert_eq!(std_info.len(), 24);
	client.close(existing.file_id).expect("close hello.txt");

	// 3. Create >64 KiB file, write chunked, flush, read back, rename, delete.
	let payload: Vec<u8> = (0..100_000u32)
		.map(|i| (i.wrapping_mul(31) & 0xFF) as u8)
		.collect();
	let created = client
		.create(
			&utf16("bigfile.bin"),
			0x0013_019F, // READ | WRITE | DELETE | READ_ATTRIBUTES | WRITE_ATTRIBUTES
			0x80,        // FILE_ATTRIBUTE_NORMAL
			0x07,
			5, // FILE_OVERWRITE_IF
			0x0000_0040,
		)
		.expect("create bigfile.bin");
	let written = client
		.write(created.file_id, 0, &payload)
		.expect("write bigfile.bin");
	assert_eq!(written as usize, payload.len());
	client.flush(created.file_id).expect("flush bigfile.bin");

	let mut read_back = Vec::with_capacity(payload.len());
	while read_back.len() < payload.len() {
		let chunk = client
			.read(created.file_id, read_back.len() as u64, 65536)
			.expect("read bigfile.bin chunk");
		if chunk.is_empty() {
			break;
		}
		read_back.extend_from_slice(&chunk);
	}
	assert_eq!(read_back, payload);

	// Rename bigfile.bin -> renamed.bin
	client
		.rename_file(created.file_id, true, &utf16("renamed.bin"))
		.expect("rename bigfile.bin");
	client.close(created.file_id).expect("close renamed.bin");
	assert!(share_dir.join("renamed.bin").exists());
	assert!(!share_dir.join("bigfile.bin").exists());

	// Delete renamed.bin via FileDispositionInformation (class 13)
	let del = client
		.create(
			&utf16("renamed.bin"),
			0x0001_0080, // DELETE | FILE_READ_ATTRIBUTES
			0,
			0x07,
			1,
			0x0000_0040,
		)
		.expect("open renamed.bin for delete");
	client
		.set_file_info(del.file_id, 13, &[1u8])
		.expect("set delete disposition");
	client.close(del.file_id).expect("close deleted file");
	assert!(!share_dir.join("renamed.bin").exists());

	client.echo().expect("echo");
}

#[test]
fn smb311_authenticated_signing_and_file_ops() {
	let fix = SambaFixture::start("smb311", "SMB3_11", true);
	let mut client = fix.connect(false);
	assert_eq!(client.dialect(), DIALECT_SMB_311);
	exercise_file_ops(&mut client, &fix.share_dir);
	client.disconnect().expect("disconnect");
}

#[test]
fn smb302_authenticated_cmac_signing() {
	let fix = SambaFixture::start("smb302", "SMB3_02", true);
	let mut client = fix.connect(false);
	assert_eq!(client.dialect(), DIALECT_SMB_302);
	exercise_file_ops(&mut client, &fix.share_dir);
	client.disconnect().expect("disconnect");
}

#[test]
fn smb210_authenticated_hmac_sha256_signing() {
	let fix = SambaFixture::start("smb210", "SMB2_10", true);
	let mut client = fix.connect(false);
	assert_eq!(client.dialect(), DIALECT_SMB_210);
	exercise_file_ops(&mut client, &fix.share_dir);
	client.disconnect().expect("disconnect");
}

#[test]
fn smb311_guest_share_access() {
	let fix = SambaFixture::start("guest", "SMB3_11", false);
	let mut client = fix.connect(true);
	assert_eq!(client.dialect(), DIALECT_SMB_311);
	let f = client
		.create(&utf16("hello.txt"), 0x0012_0089, 0, 0x07, 1, 0x0000_0040)
		.expect("guest open hello.txt");
	let data = client.read(f.file_id, 0, 1024).expect("guest read");
	assert_eq!(data, b"hello from truenas-like samba!");
	client.close(f.file_id).expect("close");
	client.disconnect().expect("disconnect");
}

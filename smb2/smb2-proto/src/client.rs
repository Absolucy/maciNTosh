// SPDX-License-Identifier: GPL-2.0-only
//! Synchronous SMB 2.0.2 - 3.1.1 client over any stream [`Transport`].
use crate::{
	crypto::{preauth_sha512_chain, sign_smb2_message, sp800_108_kdf_128},
	error::{Result, SmbError},
	ntlm::{build_type1, build_type3, parse_type2, unwrap_ntlm_challenge},
	wire::{
		CMD_CLOSE, CMD_CREATE, CMD_ECHO, CMD_FLUSH, CMD_LOGOFF, CMD_NEGOTIATE, CMD_QUERY_DIRECTORY,
		CMD_QUERY_INFO, CMD_READ, CMD_SESSION_SETUP, CMD_SET_INFO, CMD_TREE_CONNECT,
		CMD_TREE_DISCONNECT, CMD_WRITE, CTX_PREAUTH_INTEGRITY_CAPABILITIES, DIALECT_SMB_202,
		DIALECT_SMB_210, DIALECT_SMB_300, DIALECT_SMB_302, DIALECT_SMB_311, FLAGS_ASYNC_COMMAND,
		FileId, HASH_ALG_SHA512, NEGOTIATE_SIGNING_ENABLED, NEGOTIATE_SIGNING_REQUIRED,
		SESSION_FLAG_ENCRYPT_DATA, SESSION_FLAG_IS_GUEST, SESSION_FLAG_IS_NULL,
		SHAREFLAG_ENCRYPT_DATA, SMB2_0_INFO_FILE, SMB2_0_INFO_FILESYSTEM, SMB2_HEADER_LEN,
		STATUS_BUFFER_OVERFLOW, STATUS_MORE_PROCESSING_REQUIRED, STATUS_PENDING, STATUS_SUCCESS,
		Smb2Header, encode_utf16le, put_u16_le, put_u32_le, put_u64_le, read_u16_le, read_u32_le,
		read_u64_le, utf16_slice_to_le,
	},
};
use alloc::{format, string::String, vec, vec::Vec};

/// Blocking byte stream (TCP port 445 on Winsock or `std::net::TcpStream`).
pub trait Transport {
	fn write_all(&mut self, buf: &[u8]) -> Result<()>;
	fn read_exact(&mut self, buf: &mut [u8]) -> Result<()>;
}

/// Connection credentials and entropy supplied by the platform layer.
#[derive(Clone, Debug)]
pub struct ClientConfig {
	pub server: String,
	pub share: String,
	pub username: String,
	pub password: String,
	pub domain: String,
	pub workstation: String,
	pub client_guid: [u8; 16],
	pub preauth_salt: [u8; 32],
	pub client_challenge: [u8; 8],
	pub random_session_key: [u8; 16],
	/// Windows FILETIME fallback used only if the server omits
	/// `MsvAvTimestamp`.
	pub fallback_filetime: u64,
}

/// Metadata returned by `SMB2 CREATE`.
#[derive(Clone, Copy, Debug)]
pub struct CreateResult {
	pub file_id: FileId,
	pub create_action: u32,
	pub allocation_size: u64,
	pub end_of_file: u64,
	pub file_attributes: u32,
}

/// Connected SMB 2/3 session + tree to a single share.
pub struct SmbClient<T: Transport> {
	transport: T,
	dialect: u16,
	session_id: u64,
	tree_id: u32,
	next_message_id: u64,
	signing_key: Option<[u8; 16]>,
	sign_requests: bool,
	max_read_size: u32,
	max_write_size: u32,
	max_transact_size: u32,
}

impl<T: Transport> SmbClient<T> {
	/// Performs `NEGOTIATE`, `SESSION_SETUP` (NTLMv2 or guest), and
	/// `TREE_CONNECT`.
	pub fn connect(transport: T, cfg: &ClientConfig) -> Result<Self> {
		let mut client = Self {
			transport,
			dialect: 0,
			session_id: 0,
			tree_id: 0,
			next_message_id: 0,
			signing_key: None,
			sign_requests: false,
			max_read_size: 65536,
			max_write_size: 65536,
			max_transact_size: 65536,
		};

		let mut preauth_hash = [0u8; 64];
		let server_sec_mode = client.negotiate(cfg, &mut preauth_hash)?;
		client.session_setup(cfg, server_sec_mode, &mut preauth_hash)?;
		client.tree_connect(&cfg.server, &cfg.share)?;
		Ok(client)
	}

	#[must_use]
	pub fn dialect(&self) -> u16 {
		self.dialect
	}

	#[must_use]
	pub fn max_read_size(&self) -> u32 {
		self.max_read_size
	}

	#[must_use]
	pub fn max_write_size(&self) -> u32 {
		self.max_write_size
	}

	fn negotiate(&mut self, cfg: &ClientConfig, preauth_hash: &mut [u8; 64]) -> Result<u16> {
		let dialects: [u16; 5] = [
			DIALECT_SMB_202,
			DIALECT_SMB_210,
			DIALECT_SMB_300,
			DIALECT_SMB_302,
			DIALECT_SMB_311,
		];

		// Fixed body (36 bytes) + 5 dialects (10 bytes) = 46 bytes; pad 2 bytes
		// so the SMB 3.1.1 negotiate context starts at 8-byte aligned offset
		// 112.
		let neg_ctx_offset = (SMB2_HEADER_LEN + 36 + dialects.len() * 2 + 2) as u32;
		let mut body = Vec::with_capacity(96);
		put_u16_le(&mut body, 36); // StructureSize
		put_u16_le(&mut body, dialects.len() as u16);
		put_u16_le(&mut body, NEGOTIATE_SIGNING_ENABLED);
		put_u16_le(&mut body, 0); // Reserved
		put_u32_le(&mut body, 0); // Capabilities
		body.extend_from_slice(&cfg.client_guid);
		put_u32_le(&mut body, neg_ctx_offset);
		put_u16_le(&mut body, 1); // NegotiateContextCount
		put_u16_le(&mut body, 0); // Reserved2
		for d in dialects {
			put_u16_le(&mut body, d);
		}
		body.extend_from_slice(&[0u8; 2]); // 8-byte alignment pad

		// SMB2_PREAUTH_INTEGRITY_CAPABILITIES
		put_u16_le(&mut body, CTX_PREAUTH_INTEGRITY_CAPABILITIES);
		put_u16_le(&mut body, 38); // DataLength = 2 + 2 + 2 + 32
		put_u32_le(&mut body, 0); // Reserved
		put_u16_le(&mut body, 1); // HashAlgorithmCount
		put_u16_le(&mut body, 32); // SaltLength
		put_u16_le(&mut body, HASH_ALG_SHA512);
		body.extend_from_slice(&cfg.preauth_salt);

		let (req_bytes, resp_hdr, resp_bytes) = self.exchange_raw(CMD_NEGOTIATE, &body, false)?;
		if resp_hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(resp_hdr.status));
		}
		let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
		if resp_body.len() < 64 {
			return Err(SmbError::Protocol("NEGOTIATE response too short"));
		}
		let security_mode = read_u16_le(resp_body, 2)?;
		let dialect = read_u16_le(resp_body, 4)?;
		if !dialects.contains(&dialect) {
			return Err(SmbError::UnsupportedDialect(dialect));
		}
		self.dialect = dialect;
		self.max_transact_size = read_u32_le(resp_body, 32)?.max(65536);
		self.max_read_size = read_u32_le(resp_body, 36)?.max(65536);
		self.max_write_size = read_u32_le(resp_body, 40)?.max(65536);

		if dialect == DIALECT_SMB_311 {
			preauth_sha512_chain(preauth_hash, &req_bytes);
			preauth_sha512_chain(preauth_hash, &resp_bytes);
		}

		Ok(security_mode)
	}

	fn session_setup(
		&mut self,
		cfg: &ClientConfig,
		server_sec_mode: u16,
		preauth_hash: &mut [u8; 64],
	) -> Result<()> {
		let anonymous = cfg.username.is_empty();
		let type1_raw = build_type1(anonymous);

		let body1 = encode_session_setup_body(&type1_raw);
		let (req1_bytes, hdr1, resp1_bytes) =
			self.exchange_raw(CMD_SESSION_SETUP, &body1, false)?;
		if hdr1.status != STATUS_MORE_PROCESSING_REQUIRED {
			return Err(SmbError::NtStatus(hdr1.status));
		}
		self.session_id = hdr1.session_id;
		if self.dialect == DIALECT_SMB_311 {
			preauth_sha512_chain(preauth_hash, &req1_bytes);
			preauth_sha512_chain(preauth_hash, &resp1_bytes);
		}

		let sec_blob1 = extract_session_setup_blob(&resp1_bytes)?;
		let type2_raw = unwrap_ntlm_challenge(sec_blob1)?;
		let challenge = parse_type2(type2_raw)?;

		let auth = build_type3(
			&type1_raw,
			type2_raw,
			&challenge,
			&cfg.username,
			&cfg.password,
			&cfg.domain,
			&cfg.workstation,
			cfg.client_challenge,
			cfg.random_session_key,
			cfg.fallback_filetime,
		);

		let body2 = encode_session_setup_body(&auth.ntlm_message);
		let (req2_bytes, hdr2, resp2_bytes) =
			self.exchange_raw(CMD_SESSION_SETUP, &body2, false)?;
		if hdr2.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr2.status));
		}
		if self.dialect == DIALECT_SMB_311 {
			// Per MS-SMB2 3.2.5.3.1, the final STATUS_SUCCESS response is NOT
			// hashed into PreauthIntegrityHashValue before deriving keys.
			preauth_sha512_chain(preauth_hash, &req2_bytes);
		}

		let resp2_body = &resp2_bytes[SMB2_HEADER_LEN..];
		let session_flags = read_u16_le(resp2_body, 2)?;
		if session_flags & SESSION_FLAG_ENCRYPT_DATA != 0 {
			return Err(SmbError::EncryptionRequired);
		}

		let is_guest_or_null =
			(session_flags & (SESSION_FLAG_IS_GUEST | SESSION_FLAG_IS_NULL)) != 0;
		if !is_guest_or_null && let Some(session_key) = auth.session_key {
			let signing_key = match self.dialect {
				DIALECT_SMB_202 | DIALECT_SMB_210 => session_key,
				DIALECT_SMB_300 | DIALECT_SMB_302 => {
					sp800_108_kdf_128(&session_key, b"SMB2AESCMAC\0", b"SmbSign\0")
				}
				DIALECT_SMB_311 => {
					sp800_108_kdf_128(&session_key, b"SMBSigningKey\0", preauth_hash)
				}
				other => return Err(SmbError::UnsupportedDialect(other)),
			};
			self.signing_key = Some(signing_key);
			// Sign whenever server requires it, or always on 3.x where
			// TREE_CONNECT MUST be signed by authenticated non-guest clients
			// (MS-SMB2 3.2.4.2.4).
			self.sign_requests = (server_sec_mode & NEGOTIATE_SIGNING_REQUIRED != 0)
				|| self.dialect >= DIALECT_SMB_300;
		}

		Ok(())
	}

	fn tree_connect(&mut self, server: &str, share: &str) -> Result<()> {
		let unc = format!("\\\\{server}\\{share}");
		let unc_u16 = encode_utf16le(&unc);
		let mut body = Vec::with_capacity(8 + unc_u16.len());
		put_u16_le(&mut body, 9); // StructureSize
		put_u16_le(&mut body, 0); // Flags/Reserved
		put_u16_le(&mut body, (SMB2_HEADER_LEN + 8) as u16); // PathOffset
		put_u16_le(&mut body, unc_u16.len() as u16);
		body.extend_from_slice(&unc_u16);

		// MS-SMB2 3.2.4.2.4: SMB 3.1.1 TREE_CONNECT must be signed for
		// non-guest sessions.
		let must_sign =
			self.sign_requests || (self.dialect == DIALECT_SMB_311 && self.signing_key.is_some());
		let (_, hdr, resp_bytes) = self.exchange_raw(CMD_TREE_CONNECT, &body, must_sign)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
		if resp_body.len() < 16 {
			return Err(SmbError::Protocol("TREE_CONNECT response too short"));
		}
		let share_flags = read_u32_le(resp_body, 4)?;
		if share_flags & SHAREFLAG_ENCRYPT_DATA != 0 {
			return Err(SmbError::EncryptionRequired);
		}
		self.tree_id = hdr.tree_id;
		Ok(())
	}

	/// Opens or creates a file or directory relative to the share root.
	/// `path_utf16` must not start with a leading backslash (empty slice opens
	/// root).
	#[allow(clippy::too_many_arguments)]
	pub fn create(
		&mut self,
		path_utf16: &[u16],
		desired_access: u32,
		file_attributes: u32,
		share_access: u32,
		create_disposition: u32,
		create_options: u32,
	) -> Result<CreateResult> {
		let name_bytes = utf16_slice_to_le(path_utf16);
		let mut body = Vec::with_capacity(56 + name_bytes.len().max(2));
		put_u16_le(&mut body, 57); // StructureSize
		body.push(0); // SecurityFlags
		body.push(0); // RequestedOplockLevel = NONE
		put_u32_le(&mut body, 2); // ImpersonationLevel = Impersonation
		put_u64_le(&mut body, 0); // SmbCreateFlags
		put_u64_le(&mut body, 0); // Reserved
		put_u32_le(&mut body, desired_access);
		put_u32_le(&mut body, file_attributes);
		put_u32_le(&mut body, share_access);
		put_u32_le(&mut body, create_disposition);
		put_u32_le(&mut body, create_options);
		put_u16_le(&mut body, (SMB2_HEADER_LEN + 56) as u16); // NameOffset
		put_u16_le(&mut body, name_bytes.len() as u16);
		put_u32_le(&mut body, 0); // CreateContextsOffset
		put_u32_le(&mut body, 0); // CreateContextsLength
		if name_bytes.is_empty() {
			// MS-SMB2 2.2.13 requires at least 1 byte in Buffer even for root
			// open.
			body.extend_from_slice(&[0u8; 2]);
		} else {
			body.extend_from_slice(&name_bytes);
		}

		let (_, hdr, resp_bytes) = self.exchange_raw(CMD_CREATE, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
		if resp_body.len() < 88 {
			return Err(SmbError::Protocol("CREATE response too short"));
		}
		Ok(CreateResult {
			create_action: read_u32_le(resp_body, 4)?,
			allocation_size: read_u64_le(resp_body, 40)?,
			end_of_file: read_u64_le(resp_body, 48)?,
			file_attributes: read_u32_le(resp_body, 56)?,
			file_id: FileId::read_from(&resp_body[64..80])?,
		})
	}

	pub fn close(&mut self, file_id: FileId) -> Result<()> {
		let mut body = Vec::with_capacity(24);
		put_u16_le(&mut body, 24); // StructureSize
		put_u16_le(&mut body, 0); // Flags
		put_u32_le(&mut body, 0); // Reserved
		file_id.write_to(&mut body);

		let (_, hdr, _) = self.exchange_raw(CMD_CLOSE, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		Ok(())
	}

	pub fn flush(&mut self, file_id: FileId) -> Result<()> {
		let mut body = Vec::with_capacity(24);
		put_u16_le(&mut body, 24); // StructureSize
		put_u16_le(&mut body, 0); // Reserved1
		put_u32_le(&mut body, 0); // Reserved2
		file_id.write_to(&mut body);

		let (_, hdr, _) = self.exchange_raw(CMD_FLUSH, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		Ok(())
	}

	/// Reads up to `length` bytes at `offset`.
	pub fn read(&mut self, file_id: FileId, offset: u64, length: u32) -> Result<Vec<u8>> {
		let req_len = length.min(self.max_read_size).min(65536);
		let mut body = Vec::with_capacity(49);
		put_u16_le(&mut body, 49); // StructureSize
		body.push(0x50); // Padding
		body.push(0); // Flags
		put_u32_le(&mut body, req_len);
		put_u64_le(&mut body, offset);
		file_id.write_to(&mut body);
		put_u32_le(&mut body, 0); // MinimumCount
		put_u32_le(&mut body, 0); // Channel
		put_u32_le(&mut body, 0); // RemainingBytes
		put_u16_le(&mut body, 0); // ReadChannelInfoOffset
		put_u16_le(&mut body, 0); // ReadChannelInfoLength
		body.push(0); // Required 1-byte buffer placeholder

		let (_, hdr, resp_bytes) = self.exchange_raw(CMD_READ, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS && hdr.status != STATUS_BUFFER_OVERFLOW {
			return Err(SmbError::NtStatus(hdr.status));
		}
		let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
		if resp_body.len() < 16 {
			return Err(SmbError::Protocol("READ response too short"));
		}
		let data_offset = resp_body[2] as usize;
		let data_len = read_u32_le(resp_body, 4)? as usize;
		let slice = resp_bytes
			.get(data_offset..data_offset + data_len)
			.ok_or(SmbError::Protocol("READ data out of bounds"))?;
		Ok(slice.to_vec())
	}

	/// Writes `data` at `offset` and returns bytes written.
	pub fn write(&mut self, file_id: FileId, offset: u64, data: &[u8]) -> Result<u32> {
		let mut total = 0usize;
		let max_chunk = (self.max_write_size as usize).min(65536);
		if data.is_empty() {
			return Ok(0);
		}
		while total < data.len() {
			let chunk = &data[total..(total + max_chunk).min(data.len())];
			let mut body = Vec::with_capacity(48 + chunk.len());
			put_u16_le(&mut body, 49); // StructureSize
			put_u16_le(&mut body, (SMB2_HEADER_LEN + 48) as u16); // DataOffset
			put_u32_le(&mut body, chunk.len() as u32);
			put_u64_le(&mut body, offset + total as u64);
			file_id.write_to(&mut body);
			put_u32_le(&mut body, 0); // Channel
			put_u32_le(&mut body, 0); // RemainingBytes
			put_u16_le(&mut body, 0); // WriteChannelInfoOffset
			put_u16_le(&mut body, 0); // WriteChannelInfoLength
			put_u32_le(&mut body, 0); // Flags
			body.extend_from_slice(chunk);

			let (_, hdr, resp_bytes) = self.exchange_raw(CMD_WRITE, &body, self.sign_requests)?;
			if hdr.status != STATUS_SUCCESS {
				return Err(SmbError::NtStatus(hdr.status));
			}
			let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
			if resp_body.len() < 16 {
				return Err(SmbError::Protocol("WRITE response too short"));
			}
			let written = read_u32_le(resp_body, 4)? as usize;
			total += written;
			if written == 0 {
				break;
			}
		}
		Ok(total as u32)
	}

	/// Queries directory entries in native Windows NT `FileInformationClass`
	/// format.
	pub fn query_directory(
		&mut self,
		file_id: FileId,
		file_info_class: u8,
		flags: u8,
		pattern_utf16: &[u16],
		max_output: u32,
	) -> Result<Vec<u8>> {
		let pat_bytes = if pattern_utf16.is_empty() {
			encode_utf16le("*")
		} else {
			utf16_slice_to_le(pattern_utf16)
		};
		let out_len = max_output.min(self.max_transact_size).min(65536);
		let mut body = Vec::with_capacity(32 + pat_bytes.len());
		put_u16_le(&mut body, 33); // StructureSize
		body.push(file_info_class);
		body.push(flags);
		put_u32_le(&mut body, 0); // FileIndex
		file_id.write_to(&mut body);
		put_u16_le(&mut body, (SMB2_HEADER_LEN + 32) as u16); // FileNameOffset
		put_u16_le(&mut body, pat_bytes.len() as u16);
		put_u32_le(&mut body, out_len);
		body.extend_from_slice(&pat_bytes);

		let (_, hdr, resp_bytes) =
			self.exchange_raw(CMD_QUERY_DIRECTORY, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		extract_output_buffer(&resp_bytes)
	}

	/// Queries native NT `FILE_*_INFORMATION` (`info_type = SMB2_0_INFO_FILE`)
	/// or `FILE_FS_*_INFORMATION` (`info_type = SMB2_0_INFO_FILESYSTEM`).
	pub fn query_info(
		&mut self,
		file_id: FileId,
		info_type: u8,
		info_class: u8,
		max_output: u32,
	) -> Result<Vec<u8>> {
		let out_len = max_output.min(self.max_transact_size).min(65536);
		let mut body = Vec::with_capacity(41);
		put_u16_le(&mut body, 41); // StructureSize
		body.push(info_type);
		body.push(info_class);
		put_u32_le(&mut body, out_len);
		put_u16_le(&mut body, 0); // InputBufferOffset
		put_u16_le(&mut body, 0); // Reserved
		put_u32_le(&mut body, 0); // InputBufferLength
		put_u32_le(&mut body, 0); // AdditionalInformation
		put_u32_le(&mut body, 0); // Flags
		file_id.write_to(&mut body);
		body.push(0); // Required 1-byte placeholder

		let (_, hdr, resp_bytes) = self.exchange_raw(CMD_QUERY_INFO, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS && hdr.status != STATUS_BUFFER_OVERFLOW {
			return Err(SmbError::NtStatus(hdr.status));
		}
		extract_output_buffer(&resp_bytes)
	}

	pub fn query_file_info(
		&mut self,
		file_id: FileId,
		file_info_class: u8,
		max_output: u32,
	) -> Result<Vec<u8>> {
		self.query_info(file_id, SMB2_0_INFO_FILE, file_info_class, max_output)
	}

	pub fn query_fs_info(
		&mut self,
		file_id: FileId,
		fs_info_class: u8,
		max_output: u32,
	) -> Result<Vec<u8>> {
		self.query_info(file_id, SMB2_0_INFO_FILESYSTEM, fs_info_class, max_output)
	}

	/// Sets native NT `FILE_*_INFORMATION` on an open handle.
	pub fn set_file_info(
		&mut self,
		file_id: FileId,
		file_info_class: u8,
		data: &[u8],
	) -> Result<()> {
		let mut body = Vec::with_capacity(32 + data.len().max(1));
		put_u16_le(&mut body, 33); // StructureSize
		body.push(SMB2_0_INFO_FILE);
		body.push(file_info_class);
		put_u32_le(&mut body, data.len() as u32);
		put_u16_le(&mut body, (SMB2_HEADER_LEN + 32) as u16); // BufferOffset
		put_u16_le(&mut body, 0); // Reserved
		put_u32_le(&mut body, 0); // AdditionalInformation
		file_id.write_to(&mut body);
		if data.is_empty() {
			body.push(0);
		} else {
			body.extend_from_slice(data);
		}

		let (_, hdr, _) = self.exchange_raw(CMD_SET_INFO, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		Ok(())
	}

	/// Renames an open handle using SMB2's 64-bit
	/// `FILE_RENAME_INFORMATION_TYPE_2` layout (MS-FSCC 2.4.34.2).
	/// `new_path_utf16` is relative to share root with no leading backslash.
	pub fn rename_file(
		&mut self,
		file_id: FileId,
		replace_if_exists: bool,
		new_path_utf16: &[u16],
	) -> Result<()> {
		let name_bytes = utf16_slice_to_le(new_path_utf16);
		let mut payload = Vec::with_capacity(20 + name_bytes.len());
		payload.push(u8::from(replace_if_exists));
		payload.extend_from_slice(&[0u8; 7]); // Reserved
		put_u64_le(&mut payload, 0); // RootDirectory = 0
		put_u32_le(&mut payload, name_bytes.len() as u32);
		payload.extend_from_slice(&name_bytes);
		// FileRenameInformation = 10
		self.set_file_info(file_id, 10, &payload)
	}

	pub fn echo(&mut self) -> Result<()> {
		let mut body = Vec::with_capacity(4);
		put_u16_le(&mut body, 4); // StructureSize
		put_u16_le(&mut body, 0); // Reserved
		let (_, hdr, _) = self.exchange_raw(CMD_ECHO, &body, self.sign_requests)?;
		if hdr.status != STATUS_SUCCESS {
			return Err(SmbError::NtStatus(hdr.status));
		}
		Ok(())
	}

	pub fn disconnect(mut self) -> Result<()> {
		if self.tree_id != 0 {
			let mut body = Vec::with_capacity(4);
			put_u16_le(&mut body, 4);
			put_u16_le(&mut body, 0);
			let _ = self.exchange_raw(CMD_TREE_DISCONNECT, &body, self.sign_requests);
			self.tree_id = 0;
		}
		if self.session_id != 0 {
			let mut body = Vec::with_capacity(4);
			put_u16_le(&mut body, 4);
			put_u16_le(&mut body, 0);
			let _ = self.exchange_raw(CMD_LOGOFF, &body, self.sign_requests);
			self.session_id = 0;
		}
		Ok(())
	}

	fn exchange_raw(
		&mut self,
		command: u16,
		body: &[u8],
		sign: bool,
	) -> Result<(Vec<u8>, Smb2Header, Vec<u8>)> {
		let msg_id = self.next_message_id;
		self.next_message_id += 1;

		let credit_charge = if self.dialect >= DIALECT_SMB_210 {
			1
		} else {
			0
		};
		let hdr = Smb2Header::request(
			command,
			msg_id,
			self.session_id,
			self.tree_id,
			credit_charge,
			32,
		);

		let mut packet = Vec::with_capacity(SMB2_HEADER_LEN + body.len());
		hdr.encode(&mut packet);
		packet.extend_from_slice(body);

		if sign && let Some(key) = &self.signing_key {
			sign_smb2_message(self.dialect, key, &mut packet);
		}

		self.send_frame(&packet)?;

		// Servers may reply with an interim STATUS_PENDING async response
		// before the real reply arrives.
		loop {
			let resp = self.recv_frame()?;
			let resp_hdr = Smb2Header::decode(&resp)?;
			if resp_hdr.status == STATUS_PENDING && (resp_hdr.flags & FLAGS_ASYNC_COMMAND != 0) {
				continue;
			}
			return Ok((packet, resp_hdr, resp));
		}
	}

	fn send_frame(&mut self, smb_msg: &[u8]) -> Result<()> {
		let len = smb_msg.len();
		if len > 0x00FF_FFFF {
			return Err(SmbError::Protocol(
				"SMB2 frame exceeds 16 MiB transport limit",
			));
		}
		let netbios_hdr = [
			0u8,
			((len >> 16) & 0xFF) as u8,
			((len >> 8) & 0xFF) as u8,
			(len & 0xFF) as u8,
		];
		self.transport.write_all(&netbios_hdr)?;
		self.transport.write_all(smb_msg)?;
		Ok(())
	}

	fn recv_frame(&mut self) -> Result<Vec<u8>> {
		let mut netbios_hdr = [0u8; 4];
		self.transport.read_exact(&mut netbios_hdr)?;
		if netbios_hdr[0] != 0 {
			return Err(SmbError::Protocol(
				"unexpected NetBIOS session message type",
			));
		}
		let len = ((netbios_hdr[1] as usize) << 16)
			| ((netbios_hdr[2] as usize) << 8)
			| (netbios_hdr[3] as usize);
		if !(SMB2_HEADER_LEN..=4 * 1024 * 1024).contains(&len) {
			return Err(SmbError::Protocol("implausible SMB2 response length"));
		}
		let mut buf = vec![0u8; len];
		self.transport.read_exact(&mut buf)?;
		Ok(buf)
	}
}

fn encode_session_setup_body(sec_buf: &[u8]) -> Vec<u8> {
	let mut body = Vec::with_capacity(24 + sec_buf.len());
	put_u16_le(&mut body, 25); // StructureSize
	body.push(0); // Flags
	body.push(NEGOTIATE_SIGNING_ENABLED as u8); // SecurityMode
	put_u32_le(&mut body, 0); // Capabilities
	put_u32_le(&mut body, 0); // Channel
	put_u16_le(&mut body, (SMB2_HEADER_LEN + 24) as u16); // SecurityBufferOffset
	put_u16_le(&mut body, sec_buf.len() as u16);
	put_u64_le(&mut body, 0); // PreviousSessionId
	body.extend_from_slice(sec_buf);
	body
}

fn extract_session_setup_blob(resp_bytes: &[u8]) -> Result<&[u8]> {
	let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
	if resp_body.len() < 8 {
		return Err(SmbError::Protocol("SESSION_SETUP response too short"));
	}
	let off = read_u16_le(resp_body, 4)? as usize;
	let len = read_u16_le(resp_body, 6)? as usize;
	resp_bytes.get(off..off + len).ok_or(SmbError::Protocol(
		"SESSION_SETUP security buffer out of bounds",
	))
}

fn extract_output_buffer(resp_bytes: &[u8]) -> Result<Vec<u8>> {
	let resp_body = &resp_bytes[SMB2_HEADER_LEN..];
	if resp_body.len() < 8 {
		return Err(SmbError::Protocol("query response too short"));
	}
	let off = read_u16_le(resp_body, 2)? as usize;
	let len = read_u32_le(resp_body, 4)? as usize;
	if len == 0 {
		return Ok(Vec::new());
	}
	let slice = resp_bytes
		.get(off..off + len)
		.ok_or(SmbError::Protocol("query output buffer out of bounds"))?;
	Ok(slice.to_vec())
}

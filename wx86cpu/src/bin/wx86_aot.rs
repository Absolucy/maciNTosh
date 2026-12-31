// SPDX-License-Identifier: GPL-2.0-only

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr, bail};
use std::{
	env, fs,
	path::{Path, PathBuf},
	process::Command,
	sync::{
		Mutex,
		atomic::{AtomicUsize, Ordering},
	},
	thread,
};
use wx86cpu::aot::{
	cfg::{discover_block_program, discover_program},
	lift::{TargetMode, lift_program_sharded},
	pe::PeImage,
};

#[derive(Parser)]
#[command(
	name = "wx86-aot",
	about = "Ahead-of-time x86 to PowerPC compiler for NT 4.0 Wx86 and PowerXP WOWPPC"
)]
struct Cli {
	/// Input 32-bit x86 PE (.exe or .dll)
	input: PathBuf,
	/// Output PowerPC .aot.dll path (defaults to <input>.aot.dll)
	#[arg(short, long)]
	output: Option<PathBuf>,
	/// Precompile chainable PowerPC blocks for PowerXP (default is NT 4.0 Wx86)
	#[arg(long)]
	wowppc: bool,
	/// Generate the original LLVM function sidecar instead of PowerPC blocks
	#[arg(long, requires = "wowppc")]
	llvm_functions: bool,
	/// Keep the generated LLVM IR (.ll) at this path (or directory if sharded)
	#[arg(long)]
	emit_ll: Option<PathBuf>,
	/// Path to LLVM toolchain binaries (clang + lld-link)
	#[arg(long, env = "LLVM_BIN", default_value = "/opt/llvm-ppc-nt/bin")]
	llvm_bin: PathBuf,
	/// LLVM CPU tuning (604, 750, 7400). WOWPPC blocks use the common PPC32 ISA
	#[arg(long, default_value = "604")]
	mcpu: String,
	/// LLVM optimization level (0, 1, 2, 3)
	#[arg(short = 'O', long = "opt", default_value = "2")]
	opt_level: String,
	/// Skip functions that write to FS:[0] (SEH frame installation) so they
	/// run on Tier 1 JIT with exact per-instruction hardware AV rollback
	#[arg(long)]
	skip_seh: bool,
	/// Maximum functions per LLVM IR compilation unit (keeps peak RAM low)
	#[arg(long, default_value_t = 64)]
	shard_size: usize,
	/// Parallel clang worker count (defaults to min(2, CPU count))
	#[arg(short = 'j', long)]
	jobs: Option<usize>,
	/// Preferred PowerPC DLL load base (hex, e.g. 0x24000000); defaults to a
	/// hash-derived 32 MiB-aligned slot in 0x20000000..=0x5A000000 so multiple
	/// `.aot.dll`s map demand-paged without colliding at 0x10000000
	#[arg(long, value_parser = parse_u32_hex)]
	base: Option<u32>,
}

fn parse_u32_hex(s: &str) -> Result<u32, String> {
	let trimmed = s.trim();
	if let Some(hex) = trimmed
		.strip_prefix("0x")
		.or_else(|| trimmed.strip_prefix("0X"))
	{
		u32::from_str_radix(hex, 16).map_err(|e| e.to_string())
	} else {
		trimmed.parse::<u32>().map_err(|e| e.to_string())
	}
}

fn auto_preferred_base(code_hash: u64) -> u32 {
	// Spread `.aot.dll` preferred bases across 30 x 32 MiB slots in
	// `0x2000_0000..=0x5A00_0000` (above `0x1000_0000` user DLLs, below
	// `0x5F00_0000+` MFC/system DLLs) so NT 4.0 loads them demand-paged with
	// zero copy-on-write relocation overhead.
	let slot = ((code_hash ^ (code_hash >> 32)) as u32) % 30;
	0x2000_0000 + slot * 0x0200_0000
}

fn default_output_path(input: &Path) -> PathBuf {
	let mut os = input.as_os_str().to_os_string();
	os.push(".aot.dll");
	PathBuf::from(os)
}

fn main() -> Result<()> {
	color_eyre::install()?;
	let cli = Cli::parse();

	let raw =
		fs::read(&cli.input).wrap_err_with(|| format!("failed to read {}", cli.input.display()))?;
	let pe = PeImage::parse(&raw).map_err(|e| color_eyre::eyre::eyre!(e))?;
	let packed = cli.wowppc && !cli.llvm_functions;
	let prog = if packed {
		discover_block_program(&pe, cli.skip_seh)
	} else {
		discover_program(&pe, cli.skip_seh)
	};
	let (mode, subsystem) = if cli.wowppc {
		(TargetMode::WowPpc, "/subsystem:native,5.01")
	} else {
		(TargetMode::Ppc32Nt, "/subsystem:windows,4.00")
	};
	let lifted = if packed {
		wx86cpu::aot::blocks::encode::emit(&pe, &prog)
	} else {
		lift_program_sharded(&prog, pe.fingerprint, mode, cli.shard_size.max(1))
	};

	if packed && lifted.entry_count == 0 {
		bail!("no supported PowerPC blocks for {}", cli.input.display());
	}

	let out_dll = cli
		.output
		.unwrap_or_else(|| default_output_path(&cli.input));

	let pid = std::process::id();
	let tmp_dir = env::temp_dir().join(format!("wx86_aot_{pid}"));
	fs::create_dir_all(&tmp_dir)
		.wrap_err_with(|| format!("failed to create {}", tmp_dir.display()))?;

	let clang = cli.llvm_bin.join("clang");
	let lld_link = cli.llvm_bin.join("lld-link");
	let shard_count = lifted.modules.len();

	if let Some(ref emit_path) = cli.emit_ll {
		if shard_count == 1 {
			fs::write(emit_path, &lifted.modules[0])
				.wrap_err_with(|| format!("failed to write {}", emit_path.display()))?;
		} else {
			fs::create_dir_all(emit_path)
				.wrap_err_with(|| format!("failed to create {}", emit_path.display()))?;
			for (i, ir) in lifted.modules.iter().enumerate() {
				fs::write(emit_path.join(format!("shard_{i:04}.ll")), ir)?;
			}
		}
	}

	let obj_paths: Vec<PathBuf> = (0..shard_count)
		.map(|i| tmp_dir.join(format!("shard_{i:04}.obj")))
		.collect();

	let default_jobs = thread::available_parallelism()
		.map(|n| n.get())
		.unwrap_or(2)
		.min(2);
	let worker_count = cli.jobs.unwrap_or(default_jobs).max(1).min(shard_count);

	let next_idx = AtomicUsize::new(0);
	let first_err: Mutex<Option<String>> = Mutex::new(None);
	let modules_ref = &lifted.modules;
	let obj_ref = &obj_paths;
	let tmp_ref = &tmp_dir;
	let clang_ref = &clang;
	let mcpu_ref = &cli.mcpu;
	let opt_ref = &cli.opt_level;

	thread::scope(|s| {
		for _ in 0..worker_count {
			s.spawn(|| {
				loop {
					if first_err.lock().unwrap().is_some() {
						break;
					}
					let idx = next_idx.fetch_add(1, Ordering::Relaxed);
					if idx >= shard_count {
						break;
					}
					let ll_path = tmp_ref.join(format!("shard_{idx:04}.ll"));
					if let Err(e) = fs::write(&ll_path, &modules_ref[idx]) {
						*first_err.lock().unwrap() = Some(format!("write shard {idx}: {e}"));
						break;
					}
					// Always disable AltiVec on NT PPC32: NT runs in swizzled
					// little-endian (MSR[LE]=1), whereas MPC7400 `lvx`/`stvx`
					// ignore MSR[LE] and LLVM does not emit swizzle `vperm`s.
					let status = Command::new(clang_ref)
						.arg("-target")
						.arg("powerpcle-pc-windows-msvc")
						.arg(format!("-mcpu={mcpu_ref}"))
						.arg("-mno-altivec")
						.arg(format!("-O{opt_ref}"))
						.arg("-Wno-override-module")
						.arg("-c")
						.arg("-x")
						.arg("ir")
						.arg(&ll_path)
						.arg("-o")
						.arg(&obj_ref[idx])
						.status();
					let _ = fs::remove_file(&ll_path);
					match status {
						Ok(st) if st.success() => {}
						Ok(st) => {
							*first_err.lock().unwrap() =
								Some(format!("clang shard {idx} failed with {st}"));
							break;
						}
						Err(e) => {
							*first_err.lock().unwrap() =
								Some(format!("failed to spawn {}: {e}", clang_ref.display()));
							break;
						}
					}
				}
			});
		}
	});

	if let Some(err) = first_err.into_inner().unwrap() {
		let _ = fs::remove_dir_all(&tmp_dir);
		bail!("{err}");
	}

	let rsp_path = tmp_dir.join("link.rsp");
	let mut rsp = String::new();
	for p in &obj_paths {
		rsp.push_str(&format!("\"{}\"\n", p.display()));
	}
	fs::write(&rsp_path, &rsp)?;

	let pref_base = cli
		.base
		.unwrap_or_else(|| auto_preferred_base(pe.fingerprint.code_hash))
		& !0xFFFF;
	let link_status = Command::new(&lld_link)
		.arg("/dll")
		.arg("/machine:ppc")
		.arg("/noentry")
		.arg("/noimplib")
		.arg("/nodefaultlib")
		.arg(subsystem)
		.arg(format!("/base:0x{pref_base:08x}"))
		.arg(format!("/out:{}", out_dll.display()))
		.arg(format!("@{}", rsp_path.display()))
		.status()
		.wrap_err_with(|| format!("failed to spawn {}", lld_link.display()))?;

	let _ = fs::remove_dir_all(&tmp_dir);
	if !link_status.success() {
		bail!("lld-link failed with {link_status}");
	}

	let backend = if packed {
		"WOWPPC blocks"
	} else {
		"LLVM functions"
	};
	let dll_bytes = fs::metadata(&out_dll).map(|m| m.len()).unwrap_or(0);
	println!(
		"wx86-aot: {} -> {} ({backend}, {} bytes, base=0x{:08x}, {} funcs, {} entries, {} shards, \
		 skipped {} seh / {} empty, hash={:016x})",
		cli.input.display(),
		out_dll.display(),
		dll_bytes,
		pref_base,
		lifted.function_count,
		lifted.entry_count,
		shard_count,
		prog.skipped_seh,
		prog.skipped_empty,
		pe.fingerprint.code_hash,
	);
	Ok(())
}

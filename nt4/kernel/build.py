#!/usr/bin/env python3
"""Repeatable Clang/LLVM build harness for Windows NT 4.0 PowerPC ntkrnlmp.exe."""

from __future__ import annotations

import argparse
import io
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

import ninja_syntax

HARNESS_DIR = Path(__file__).resolve().parent
WINNT4 = Path("/home/lucy/Code/sources/misc/winnt4")
DDK_LIB = Path("/home/lucy/Code/sources/misc/winnt40-ddk/ddk/lib/ppc/free")
NTDBG_INC = HARNESS_DIR / "include"
LLVM_BIN = Path("/opt/llvm-ppc-nt/bin")

CLANG = LLVM_BIN / "clang"
LLVM_LIB = LLVM_BIN / "llvm-lib"
LLVM_RC = LLVM_BIN / "llvm-rc"
LLD_LINK = LLVM_BIN / "lld-link"

# Keep copied NT4 sources and build outputs outside the git repo by default.
OUT_DIR = Path(
	os.environ.get(
		"NT4_KERNEL_OUT",
		str(Path.home() / "Code/compiler-stuff/nt4-kernel-build/out"),
	)
)
SRC_DIR = OUT_DIR / "src"
GEN_DIR = OUT_DIR / "gen"
OBJ_DIR = OUT_DIR / "obj"
LIB_DIR = OUT_DIR / "lib"
PATCHES_DIR = HARNESS_DIR / "patches"

# Component archive link order from private/ntos/init/up/makefile.inc.
COMPONENTS: list[tuple[str, str]] = [
	("cache", "cache.lib"),
	("config", "config.lib"),
	("dbgk", "dbgk.lib"),
	("ex", "ex.lib"),
	("fsrtl", "FsRtl.lib"),
	("fstub", "FStub.lib"),
	("init", "init.lib"),
	("io", "io.lib"),
	("kd", "kd.lib"),
	("ke", "ke.lib"),
	("lpc", "lpc.lib"),
	("mm", "mm.lib"),
	("ob", "ob.lib"),
	("po", "po.lib"),
	("ps", "ps.lib"),
	("raw", "raw.lib"),
	("rtl", "ntosrtl.lib"),
	("se", "se.lib"),
	("vdm", "vdm.lib"),
	("pnp", "pnp.lib"),
]

# Linux case-sensitivity aliases required by NT4 headers/sources.
CASE_ALIASES: list[tuple[str, str]] = [
	("private/ntos/inc/FsRtl.h", "fsrtl.h"),
	("private/ntos/fsrtl/FsRtlP.h", "fsrtlp.h"),
	("public/sdk/inc/NtDdFt.h", "ntddft.h"),
	("private/ntos/raw/RawProcs.h", "rawprocs.h"),
	("private/ntos/raw/RawStruc.h", "rawstruc.h"),
]

COMMON_C_FLAGS = [
	"--target=powerpcle-pc-windows-msvc",
	"-mcpu=603",
	"-mhard-float",
	"-fmsc-version=900",
	"-std=gnu89",
	"-fcommon",
	"-fno-builtin",
	"-fasync-exceptions",
	"-O2",
	"-D_WIN32_WINNT=0x0400",
	"-DPPC=1",
	"-D_PPC_=1",
	"-D_NTSYSTEM_",
	"-DDEVL=1",
	"-D_NTSDK",
	"-DNT_UP=0",
	"-DFPO=1",
	"-DLANGUAGE_C",
	"-D__stdcall=",
	"-D__cdecl=",
	"-Werror=jump-seh-finally",
	"-Wno-pragma-pack",
	"-Wno-incompatible-pointer-types",
	"-Wno-incompatible-function-pointer-types",
	"-Wno-int-conversion",
	"-Wno-implicit-function-declaration",
	"-Wno-implicit-int",
	"-Wno-return-type",
]

COMMON_ASM_FLAGS = [
	"--target=powerpcle-pc-windows-msvc",
	"-mcpu=603",
	"-D_NTSDK",
	"-DDEVL=1",
	"-D_NTSYSTEM_",
	"-DPPC=1",
	"-D_PPC_=1",
	"-D_M_PPC=1",
	"-DNT_UP=0",
	"-fdollars-in-identifiers",
	"-x",
	"assembler-with-cpp",
]


def run(cmd: list[str], cwd: Path | None = None, check: bool = True) -> subprocess.CompletedProcess[str]:
	return subprocess.run(
		cmd,
		cwd=cwd,
		text=True,
		capture_output=True,
		check=check,
	)


def copy_tree(rel: str) -> None:
	src = WINNT4 / rel
	dst = SRC_DIR / rel
	if dst.exists():
		shutil.rmtree(dst)
	shutil.copytree(src, dst)


def is_stale(outputs: list[Path], inputs: list[Path]) -> bool:
	if not all(p.exists() and p.stat().st_size > 0 for p in outputs):
		return True
	oldest_out = min(p.stat().st_mtime for p in outputs)
	return any(p.exists() and p.stat().st_mtime > oldest_out for p in inputs)


def prepare_sources(force: bool) -> None:
	if SRC_DIR.exists() and not force:
		print("[prepare] out/src already exists (use --clean to recopy)")
		return

	for d in (SRC_DIR, GEN_DIR, OBJ_DIR, LIB_DIR):
		if d.exists():
			shutil.rmtree(d)
	SRC_DIR.mkdir(parents=True, exist_ok=True)

	print("[prepare] copying NT4 kernel sources into out/src...")
	ntos_dirs = ["inc", "nls", "dd/nlsmsg"] + [comp for comp, _ in COMPONENTS]
	for d in ntos_dirs:
		copy_tree(f"private/ntos/{d}")

	copy_tree("private/inc")
	copy_tree("private/lsa/inc")
	lsa_dst = SRC_DIR / "private/lsa/client"
	lsa_dst.mkdir(parents=True, exist_ok=True)
	for fname in ("austub.c", "lsadllp.h"):
		shutil.copy2(WINNT4 / "private/lsa/client" / fname, lsa_dst / fname)

	copy_tree("public/sdk/inc")
	copy_tree("public/oak/inc")

	for alias_rel, target in CASE_ALIASES:
		link_path = SRC_DIR / alias_rel
		if not link_path.exists():
			os.symlink(target, link_path)

	apply_patches()


def apply_patches() -> None:
	if not PATCHES_DIR.exists():
		return
	patches = sorted(PATCHES_DIR.glob("*.patch"))
	if not patches:
		return
	print(f"[patch] applying {len(patches)} patch(es)...")
	for p in patches:
		res = run(["patch", "-p1", "-f", "-i", str(p)], cwd=SRC_DIR, check=False)
		if res.returncode != 0:
			print(f"[patch] FAILED on {p.name}:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
			sys.exit(1)
		print(f"  applied {p.name}")


def patch_empty_mc_bodies(mc_path: Path, out_path: Path) -> None:
	lines = mc_path.read_text(errors="replace").splitlines(keepends=True)
	fixed: list[str] = []
	prev_lang = False
	for line in lines:
		stripped = line.strip()
		if prev_lang and stripped == ".":
			fixed.append(" \n")
		fixed.append(line)
		prev_lang = "language=" in stripped.lower()
	out_path.write_text("".join(fixed))


def generate_mc(mc_src: Path, out_dir: Path, name: str) -> None:
	outputs = [out_dir / f"{name}.h", out_dir / f"{name}.rc", out_dir / "MSG00001.bin"]
	if not is_stale(outputs, [mc_src]):
		return
	out_dir.mkdir(parents=True, exist_ok=True)
	patched_mc = out_dir / f"{name}.mc"
	patch_empty_mc_bodies(mc_src, patched_mc)
	res = run(
		["x86_64-w64-mingw32-windmc", "-a", "-A", "-h", str(out_dir), "-r", str(out_dir), str(patched_mc)],
		check=False,
	)
	if res.returncode != 0:
		print(f"[gen] windmc failed for {name}:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
		sys.exit(1)


def generate_syscalls() -> None:
	ke_mp = SRC_DIR / "private/ntos/ke/mp"
	sysstubs = SRC_DIR / "private/ntos/ke/ppc/sysstubs.s"
	systable = SRC_DIR / "private/ntos/ke/ppc/systable.s"
	inputs = [
		WINNT4 / "private/sdktools/gensrv/gensrv.c",
		SRC_DIR / "private/ntos/ke/services.tab",
		SRC_DIR / "private/ntos/ke/ppc/services.stb",
		SRC_DIR / "private/ntos/ke/ppc/table.stb",
	]
	if not is_stale([sysstubs, systable], inputs):
		return

	gensrv_dir = GEN_DIR / "gensrv"
	gensrv_dir.mkdir(parents=True, exist_ok=True)
	gensrv_exe = gensrv_dir / "gensrv.exe"
	if not gensrv_exe.exists():
		res = run(
			[
				"x86_64-w64-mingw32-gcc",
				"-std=gnu89",
				"-D_CRTAPI1=",
				str(WINNT4 / "private/sdktools/gensrv/gensrv.c"),
				"-o",
				str(gensrv_exe),
			],
			check=False,
		)
		if res.returncode != 0:
			print(f"[gen] gensrv compile failed:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
			sys.exit(1)

	for f in (sysstubs, systable):
		if f.exists():
			f.unlink()
	env = os.environ.copy()
	env["WINEDEBUG"] = "-all"
	res = subprocess.run(
		["wine", str(gensrv_exe), "-d", "ppc", "-e", "s", "-g", "..", "-B"],
		cwd=ke_mp,
		env=env,
		text=True,
		capture_output=True,
		check=False,
	)
	# gensrv.c declares void main(), so its exit code is non-zero even on success.
	if not (sysstubs.exists() and sysstubs.stat().st_size > 0 and systable.exists() and systable.stat().st_size > 0):
		print(f"[gen] gensrv did not produce outputs:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
		sys.exit(1)


def generate_rtl_error_h() -> None:
	err_h = SRC_DIR / "private/ntos/rtl/error.h"
	generr_src = SRC_DIR / "private/ntos/rtl/generr.c"
	inputs = [
		generr_src,
		SRC_DIR / "public/sdk/inc/winnt.h",
		SRC_DIR / "public/sdk/inc/ntstatus.h",
		SRC_DIR / "public/sdk/inc/winerror.h",
	]
	if not is_stale([err_h], inputs):
		return

	# generr.c only needs NTSTATUS, WINERROR, ISSPERR, and basic WinNT exception
	# status constants. Compile it natively with tiny stub headers so we get the
	# exact NT4 table without needing a Windows CRT link.
	gen_dir = GEN_DIR / "generr"
	stub_inc = gen_dir / "stubs"
	stub_inc.mkdir(parents=True, exist_ok=True)

	# Pull the STATUS_* exception macros from winnt.h by scanning lines that define them.
	winnt_text = (SRC_DIR / "public/sdk/inc/winnt.h").read_text(errors="replace")
	status_defs = [
		line
		for line in winnt_text.splitlines()
		if line.lstrip().startswith("#define STATUS_")
	]

	(stub_inc / "ntos.h").write_text(
		"#include <stdint.h>\n"
		"typedef int32_t LONG;\n"
		"typedef uint32_t ULONG;\n"
		"typedef uint32_t DWORD;\n"
		"typedef int32_t NTSTATUS;\n"
		"typedef unsigned short USHORT;\n"
		"typedef unsigned char UCHAR;\n"
		"typedef char *PCHAR;\n"
		"typedef void VOID;\n"
		"#define IN\n"
		"#define OUT\n"
		"#define _cdecl\n"
		"#define __cdecl\n"
		"#define CCHAR char\n"
		"#include <ntstatus.h>\n"
		+ "\n".join(status_defs)
		+ "\n"
	)
	(stub_inc / "ntrtl.h").write_text("")
	(stub_inc / "nturtl.h").write_text("")
	(stub_inc / "windef.h").write_text(
		"#define NO_ERROR 0L\n"
		"#include <winerror.h>\n"
	)
	(stub_inc / "winbase.h").write_text("")
	(stub_inc / "wtypes.h").write_text("typedef int32_t HRESULT;\n")

	generr_bin = gen_dir / "generr"
	res = run(
		[
			"cc",
			"-std=gnu89",
			"-w",
			f"-I{stub_inc}",
			f"-I{SRC_DIR / 'public/sdk/inc'}",
			str(generr_src),
			"-o",
			str(generr_bin),
		],
		check=False,
	)
	if res.returncode != 0:
		print(f"[gen] generr compile failed:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
		sys.exit(1)

	if err_h.exists():
		err_h.unlink()
	res = run([str(generr_bin), str(err_h)], check=False)
	# generr.c declares VOID main(), so check output presence rather than exit code.
	if not (err_h.exists() and err_h.stat().st_size > 0):
		print(f"[gen] generr run failed:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
		sys.exit(1)


def generate_def() -> Path:
	def_dir = GEN_DIR / "def"
	def_out = def_dir / "ntkrnlmp.def"
	ntoskrnl_path = SRC_DIR / "private/ntos/init/ntoskrnl.src"
	ppcdef_path = SRC_DIR / "private/ntos/init/ppcdef.src"
	if not is_stale([def_out], [ntoskrnl_path, ppcdef_path]):
		return def_out

	def_dir.mkdir(parents=True, exist_ok=True)
	pp_in = def_dir / "ntkrnlmp.pp"
	ntoskrnl_src = ntoskrnl_path.read_text(errors="replace")
	ppcdef_src = ppcdef_path.read_text(errors="replace")
	pp_in.write_text(ntoskrnl_src + "\n" + ppcdef_src + "\n")

	res = run(
		[
			str(CLANG),
			"--target=powerpcle-pc-windows-msvc",
			"-E",
			"-P",
			"-x",
			"c",
			"-D_PPC_=1",
			"-DPPC=1",
			"-D_M_PPC=1",
			"-D_NTSYSTEM_",
			"-DDEVL=1",
			"-DNT_UP=0",
			f"-I{SRC_DIR / 'private/ntos/inc'}",
			f"-I{SRC_DIR / 'public/sdk/inc'}",
			str(pp_in),
			"-o",
			str(def_out),
		],
		check=False,
	)
	if res.returncode != 0:
		print(f"[gen] DEF preprocess failed:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
		sys.exit(1)
	return def_out


def generate_res() -> Path:
	res_dir = GEN_DIR / "res"
	res_out = res_dir / "ntoskrnl.res"
	rc_in = SRC_DIR / "private/ntos/init/ntoskrnl.rc"
	inputs = [
		rc_in,
		GEN_DIR / "bugcodes/bugcodes.rc",
		GEN_DIR / "bugcodes/MSG00001.bin",
		SRC_DIR / "public/sdk/inc/ntverp.h",
	]
	if not is_stale([res_out], inputs):
		return res_out

	res_dir.mkdir(parents=True, exist_ok=True)
	res = run(
		[
			str(LLVM_RC),
			f"/I{GEN_DIR / 'bugcodes'}",
			f"/I{SRC_DIR / 'private/ntos/init'}",
			f"/I{SRC_DIR / 'private/ntos/inc'}",
			f"/I{SRC_DIR / 'public/sdk/inc'}",
			f"/I{SRC_DIR / 'public/sdk/inc/crt'}",
			f"/I{SRC_DIR / 'public/oak/inc'}",
			"/D_PPC_=1",
			"/DPPC=1",
			f"/FO{res_out}",
			str(rc_in),
		],
		check=False,
	)
	if res.returncode != 0:
		print(f"[gen] llvm-rc failed:\n{res.stdout}\n{res.stderr}", file=sys.stderr)
		sys.exit(1)
	return res_out


def generate_inputs() -> tuple[Path, Path]:
	print("[gen] generating bugcodes, ntiologc, syscalls, rtl/error.h, def, res...")
	generate_mc(SRC_DIR / "private/ntos/nls/bugcodes.mc", GEN_DIR / "bugcodes", "bugcodes")
	generate_mc(SRC_DIR / "private/ntos/dd/nlsmsg/ntiologc.mc", GEN_DIR / "ntiologc", "ntiologc")
	generate_syscalls()
	generate_rtl_error_h()
	def_path = generate_def()
	res_path = generate_res()
	return def_path, res_path


def parse_sources_file(path: Path) -> dict[str, list[str]]:
	"""Parse the tiny nmake subset used by NT4 kernel sources/sources.inc files."""
	raw_lines = path.read_text(errors="replace").splitlines()
	# Join backslash continuations first.
	logical: list[str] = []
	buf = ""
	for line in raw_lines:
		stripped = line.rstrip()
		if stripped.endswith("\\"):
			buf += stripped[:-1] + " "
		else:
			logical.append(buf + stripped)
			buf = ""
	if buf:
		logical.append(buf)

	result: dict[str, list[str]] = {
		"SOURCES": [],
		"PPC_SOURCES": [],
		"INCLUDES": [],
		"C_DEFINES": [],
		"ASM_DEFINES": [],
	}

	# Condition stack: list of (active, saw_true)
	cond_stack: list[tuple[bool, bool]] = []

	def is_active() -> bool:
		return all(a for a, _ in cond_stack)

	for line in logical:
		s = line.strip()
		if not s or s.startswith("#"):
			continue

		if s.startswith("!"):
			body = s[1:].strip()
			low = body.lower()
			if low.startswith("if "):
				# Every !if in NT4 MP PPC sources (!IF 0, !IF $(386), !IF "$(NTTEST)"=="") is false.
				cond_stack.append((False, False))
			elif low.startswith("ifdef "):
				cond_stack.append((False, False))
			elif low.startswith("ifndef "):
				cond_stack.append((is_active(), True))
			elif low == "else":
				if cond_stack:
					_, saw_true = cond_stack.pop()
					parent = is_active()
					cond_stack.append((parent and not saw_true, True))
			elif low == "endif":
				if cond_stack:
					cond_stack.pop()
			elif low.startswith("include ") and is_active():
				inc_rel = body[8:].strip().replace("\\", "/")
				inc_path = (path.parent / inc_rel).resolve()
				if inc_path.exists():
					sub = parse_sources_file(inc_path)
					for k, vals in sub.items():
						result[k].extend(vals)
			continue

		if not is_active():
			continue

		if "=" not in s:
			continue
		key, val = s.split("=", 1)
		key = key.strip()
		val = val.strip()
		if key in ("SOURCES", "PPC_SOURCES"):
			tokens = [t.replace("\\", "/") for t in val.split() if t and not t.startswith("$(")]
			result[key].extend(tokens)
		elif key == "INCLUDES":
			tokens = [t.strip().replace("\\", "/") for t in val.split(";") if t.strip()]
			result[key].extend(tokens)
		elif key in ("C_DEFINES", "ASM_DEFINES"):
			tokens = [t for t in val.split() if t and not t.startswith("$(")]
			result[key].extend(tokens)

	return result


def resolve_case_insensitive(path: Path) -> Path:
	if path.exists():
		return path
	parent = path.parent
	if not parent.exists():
		return path
	target = path.name.lower()
	for entry in parent.iterdir():
		if entry.name.lower() == target:
			return entry
	return path


def collect_component(comp: str) -> tuple[list[Path], list[Path], list[str], list[str]]:
	"""Return (source_paths, include_dirs, c_defines, asm_defines) for an MP component."""
	ntos = SRC_DIR / "private/ntos"
	comp_dir = ntos / comp
	mp_dir = comp_dir / "mp"
	parsed = parse_sources_file(mp_dir / "sources")

	# PPC_SOURCES live in either <comp>/mp/ppc/sources (rtl) or <comp>/ppc/sources.
	for ppc_sources in (mp_dir / "ppc/sources", comp_dir / "ppc/sources"):
		if ppc_sources.exists():
			ppc_parsed = parse_sources_file(ppc_sources)
			parsed["PPC_SOURCES"].extend(ppc_parsed["PPC_SOURCES"])
			parsed["INCLUDES"].extend(ppc_parsed["INCLUDES"])
			parsed["C_DEFINES"].extend(ppc_parsed["C_DEFINES"])
			parsed["ASM_DEFINES"].extend(ppc_parsed["ASM_DEFINES"])

	# Put PPC_SOURCES before generic SOURCES, matching NT's _objects.mac order
	# (needed so rtl/ppc/getcalr.c wins over rtl/stktrace.c in ntosrtl.lib).
	raw_sources = parsed["PPC_SOURCES"] + parsed["SOURCES"]

	seen: set[Path] = set()
	sources: list[Path] = []
	for rel in raw_sources:
		if rel.lower().endswith(".rc"):
			continue
		candidate = resolve_case_insensitive((mp_dir / rel).resolve())
		if not candidate.exists():
			# Some ppc/sources paths are relative to comp/mp, some to comp.
			alt = resolve_case_insensitive((comp_dir / rel.removeprefix("../")).resolve())
			if alt.exists():
				candidate = alt
		if candidate not in seen:
			seen.add(candidate)
			sources.append(candidate)

	inc_dirs: list[Path] = [
		NTDBG_INC,
		GEN_DIR / "bugcodes",
		GEN_DIR / "ntiologc",
		comp_dir / "ppc",
		comp_dir,
	]
	for inc in parsed["INCLUDES"]:
		inc = inc.replace("$(TARGET_DIRECTORY)", "ppc")
		if "$" in inc:
			continue
		p = (mp_dir / inc).resolve()
		if p.exists() and p not in inc_dirs:
			inc_dirs.append(p)
	for base_inc in (
		ntos / "inc",
		SRC_DIR / "private/inc",
		SRC_DIR / "public/sdk/inc",
		SRC_DIR / "public/sdk/inc/crt",
		SRC_DIR / "public/oak/inc",
	):
		if base_inc not in inc_dirs:
			inc_dirs.append(base_inc)

	return sources, inc_dirs, parsed["C_DEFINES"], parsed["ASM_DEFINES"]


def rel_out(path: Path) -> str:
	try:
		return str(path.relative_to(OUT_DIR))
	except ValueError:
		return str(path)


def ninja_flags(flags: list[str]) -> str:
	return " ".join(ninja_syntax.escape(shlex.quote(f)) for f in flags)


def write_build_ninja(def_path: Path, res_path: Path) -> Path:
	OUT_DIR.mkdir(parents=True, exist_ok=True)
	OBJ_DIR.mkdir(parents=True, exist_ok=True)
	LIB_DIR.mkdir(parents=True, exist_ok=True)

	buf = io.StringIO()
	w = ninja_syntax.Writer(buf)

	w.variable("ninja_required_version", "1.5")
	w.variable("clang", str(CLANG))
	w.variable("llvm_lib", str(LLVM_LIB))
	w.variable("lld_link", str(LLD_LINK))
	w.variable("common_cflags", ninja_flags(COMMON_C_FLAGS))
	w.variable("common_asflags", ninja_flags(COMMON_ASM_FLAGS))
	w.newline()

	w.rule(
		"cc",
		command="$clang $common_cflags $extra_flags -MD -MF $out.d -c $in -o $out",
		depfile="$out.d",
		deps="gcc",
		description="CC $out",
	)
	w.newline()

	w.rule(
		"as",
		command="$clang $common_asflags $extra_flags -MD -MF $out.d -c $in -o $out",
		depfile="$out.d",
		deps="gcc",
		description="AS $out",
	)
	w.newline()

	w.rule(
		"lib",
		command="rm -f $out && $llvm_lib /out:$out /machine:ppc $in",
		description="LIB $out",
	)
	w.newline()

	w.rule(
		"link",
		command="$lld_link /out:$out $ldflags $in",
		description="LINK $out",
	)
	w.newline()

	comp_libs: list[str] = []

	for comp, lib_name in COMPONENTS:
		sources, inc_dirs, c_defs, asm_defs = collect_component(comp)
		inc_flags = [f"-I{rel_out(p)}" for p in inc_dirs]

		w.variable(f"cflags_{comp}", ninja_flags(c_defs + inc_flags))
		if any(s.suffix.lower() == ".s" for s in sources):
			w.variable(f"asflags_{comp}", ninja_flags(asm_defs + inc_flags))

		objs: list[str] = []
		for src in sources:
			# Avoid obj name collisions between <comp>/foo.c and <comp>/ppc/foo.c
			stem = f"ppc_{src.stem}" if src.parent.name == "ppc" else src.stem
			obj = rel_out(OBJ_DIR / comp / f"{stem}.obj")
			objs.append(obj)
			if src.suffix.lower() == ".s":
				w.build(obj, "as", rel_out(src), variables={"extra_flags": f"$asflags_{comp}"})
			else:
				w.build(obj, "cc", rel_out(src), variables={"extra_flags": f"$cflags_{comp}"})

		lib_rel = rel_out(LIB_DIR / lib_name)
		comp_libs.append(lib_rel)
		w.build(lib_rel, "lib", objs)
		w.build(comp, "phony", lib_rel)
		w.newline()

	# init/ntkrnlmp.c and lsakrnlp (private/lsa/client/austub.c)
	ntkrnlmp_obj = rel_out(OBJ_DIR / "extra" / "ntkrnlmp.obj")
	init_inc = [
		NTDBG_INC,
		GEN_DIR / "bugcodes",
		GEN_DIR / "ntiologc",
		SRC_DIR / "private/ntos/init",
		SRC_DIR / "private/ntos/inc",
		SRC_DIR / "private/inc",
		SRC_DIR / "public/sdk/inc",
		SRC_DIR / "public/sdk/inc/crt",
		SRC_DIR / "public/oak/inc",
	]
	w.build(
		ntkrnlmp_obj,
		"cc",
		rel_out(SRC_DIR / "private/ntos/init/ntkrnlmp.c"),
		variables={"extra_flags": ninja_flags([f"-I{rel_out(p)}" for p in init_inc])},
	)

	lsakrnlp_obj = rel_out(OBJ_DIR / "lsakrnlp" / "austub.obj")
	lsakrnlp_lib = rel_out(LIB_DIR / "lsakrnlp.lib")
	lsa_inc = [
		NTDBG_INC,
		GEN_DIR / "bugcodes",
		GEN_DIR / "ntiologc",
		SRC_DIR / "private/lsa/client",
		SRC_DIR / "private/lsa/inc",
		SRC_DIR / "private/ntos/inc",
		SRC_DIR / "private/inc",
		SRC_DIR / "public/sdk/inc",
		SRC_DIR / "public/sdk/inc/crt",
		SRC_DIR / "public/oak/inc",
	]
	w.build(
		lsakrnlp_obj,
		"cc",
		rel_out(SRC_DIR / "private/lsa/client/austub.c"),
		variables={"extra_flags": ninja_flags(["-D_NTSYSTEM_=1"] + [f"-I{rel_out(p)}" for p in lsa_inc])},
	)
	w.build(lsakrnlp_lib, "lib", lsakrnlp_obj)
	w.build("lsakrnlp", "phony", lsakrnlp_lib)
	w.build("libs", "phony", [*comp_libs, lsakrnlp_lib])
	w.newline()

	ldflags = [
		"/machine:ppc",
		"/nodefaultlib",
		"/driver",
		"/subsystem:native,4.00",
		"/version:4.00",
		"/base:0x80010000",
		"/align:0x40",
		"/entry:KiSystemStartup",
		"/dynamicbase:no",
		"/nxcompat:no",
		"/tsaware:no",
		"/merge:.reldata=.rdata",
		"/merge:.rdata=.text",
		"/merge:_PAGE=PAGE",
		"/merge:_TEXT=.text",
		"/section:.text,erp",
		"/section:.data,rwp",
		"/section:.pdata,rp",
		"/section:INIT,erwd",
		f"/def:{rel_out(def_path)}",
	]
	link_inputs = [
		rel_out(res_path),
		ntkrnlmp_obj,
		*comp_libs,
		rel_out(DDK_LIB / "HAL.LIB"),
		lsakrnlp_lib,
		rel_out(DDK_LIB / "LIBCNTPR.LIB"),
	]
	exe_rel = rel_out(OUT_DIR / "ntkrnlmp.exe")
	w.build(
		exe_rel,
		"link",
		link_inputs,
		implicit=rel_out(def_path),
		variables={"ldflags": ninja_flags(ldflags)},
	)
	w.default(exe_rel)

	ninja_file = OUT_DIR / "build.ninja"
	content = buf.getvalue()
	changed = not ninja_file.exists() or ninja_file.read_text() != content
	if changed:
		ninja_file.write_text(content)
		print(f"[ninja] wrote {ninja_file}")

	compdb = OUT_DIR / "compile_commands.json"
	if changed or not compdb.exists():
		res = run(["ninja", "-C", str(OUT_DIR), "-t", "compdb", "cc", "as"], check=False)
		if res.returncode == 0:
			compdb.write_text(res.stdout)

	return ninja_file


def run_ninja(targets: list[str], jobs: int | None) -> int:
	cmd = ["ninja", "-C", str(OUT_DIR)]
	if jobs is not None:
		cmd.extend(["-j", str(jobs)])
	cmd.extend(targets)
	res = subprocess.run(cmd)
	return res.returncode


def main() -> int:
	parser = argparse.ArgumentParser(description="Build NT 4.0 PPC ntkrnlmp.exe with LLVM/Clang + Ninja")
	parser.add_argument("--clean", action="store_true", help="Re-copy winnt4 sources, reapply patches, and rebuild")
	parser.add_argument("--configure-only", action="store_true", help="Prepare sources and generate build.ninja without running ninja")
	parser.add_argument("--no-link", action="store_true", help="Compile and archive component libraries only")
	parser.add_argument("--link-only", action="store_true", help="Force relink ntkrnlmp.exe via ninja")
	parser.add_argument("--component", help="Build only a single component (e.g. ke, rtl)")
	parser.add_argument("-j", "--jobs", type=int, default=None, help="Parallel ninja workers (default: ninja auto)")
	args = parser.parse_args()

	if args.link_only:
		exe_out = OUT_DIR / "ntkrnlmp.exe"
		if exe_out.exists():
			exe_out.unlink()
		return run_ninja(["ntkrnlmp.exe"], jobs=args.jobs)

	prepare_sources(force=args.clean)
	def_path, res_path = generate_inputs()
	write_build_ninja(def_path, res_path)

	if args.configure_only:
		return 0

	targets: list[str] = []
	if args.component:
		targets = [args.component]
	elif args.no_link:
		targets = ["libs"]

	return run_ninja(targets, jobs=args.jobs)


if __name__ == "__main__":
	sys.exit(main())

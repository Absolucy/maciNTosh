#!/usr/bin/env python3
"""Declarative Ninja build system for maciNTosh C targets (*/build.toml)."""

from __future__ import annotations

import argparse
import io
import os
import shlex
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any

import ninja_syntax

ROOT = Path(__file__).resolve().parent
BUILD_DIR = ROOT / "build"
LLVM_BIN = Path(os.environ.get("LLVM_BIN", "/opt/llvm-ppc-nt/bin"))
DEVKITPPC = Path(os.environ.get("DEVKITPPC", "/opt/devkitpro/devkitPPC"))

NT_CC = LLVM_BIN / "clang"
NT_RC = LLVM_BIN / "llvm-rc"
NT_LD = LLVM_BIN / "lld-link"

ARC_PREFIX = DEVKITPPC / "bin" / "powerpc-eabi-"
ARC_CC = Path(f"{ARC_PREFIX}gcc")
ARC_AR = Path(f"{ARC_PREFIX}ar")
ARC_STRIP = Path(f"{ARC_PREFIX}strip")

NT_MACHDEP = [
	"--target=powerpcle-pc-windows-msvc",
	"-mcpu=603",
	"-mhard-float",
	"-fmsc-version=900",
	"-fno-builtin",
	"-D_WIN32_WINNT=0x0400",
	"-D_PPC_",
	"-D_DLL=1",
]

NT_COMMON_WARN = [
	"-Wall",
	"-Wno-unused-function",
	"-Wno-pragma-pack",
	"-Wno-ignored-attributes",
	"-Wno-nonportable-include-path",
	"-Wno-visibility",
]

NT_COMMON_INC = ["-Int4/sdk", "-Int4/crt", "-Int4/ddk", "-Int4/hal", "-Iinc"]
NT_RC_INC = ["-Int4/sdk", "-Int4/crt", "-Int4/ddk"]
SKIP_DIRS = {".git", "build", "target", "__pycache__"}


def nflags(flags: list[str]) -> str:
	return " ".join(ninja_syntax.escape(shlex.quote(f)) for f in flags)


def rel(p: Path) -> str:
	return str(p.resolve().relative_to(ROOT))


def discover_manifests() -> list[Path]:
	manifests: list[Path] = []
	for dirpath, dirnames, filenames in os.walk(ROOT):
		dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
		if "build.toml" in filenames:
			manifests.append(Path(dirpath) / "build.toml")
	return sorted(manifests)


def load_manifests() -> list[tuple[Path, dict[str, Any]]]:
	loaded: list[tuple[Path, dict[str, Any]]] = []
	for m in discover_manifests():
		with m.open("rb") as f:
			loaded.append((m, tomllib.load(f)))
	return loaded


def emit_nt_target(
	w: ninja_syntax.Writer,
	base: Path,
	cfg: dict[str, Any],
	extra_defines: list[str],
) -> str:
	kind = cfg["kind"]
	name = cfg["name"]
	output = rel(base / cfg["output"])
	src_dir = base / cfg.get("src", "source")

	c_files = sorted(src_dir.glob("*.c"))
	if "rc" in cfg:
		rc_files = [base / p for p in cfg["rc"]]
	else:
		rc_files = sorted(src_dir.glob("*.rc"))

	# Optional generated headers (e.g. r128disp/gamma.py -> r128disp/build/gamma.h)
	extra_obj_deps: dict[str, list[str]] = {}
	for gen in cfg.get("gen", []):
		gen_out = rel(base / gen["output"])
		w.build(gen_out, "gen_py", rel(base / gen["script"]))
		extra_obj_deps.setdefault(gen["for_obj"], []).append(gen_out)

	includes = [*NT_COMMON_INC, *(f"-I{rel(base / inc)}" for inc in cfg.get("extra_includes", []))]
	defines = [f"-D{d}" for d in cfg.get("defines", [])]
	if kind == "nt-sys" and cfg.get("ntdriver", True):
		defines.insert(0, "-D_NTDRIVER_")

	cflags = [
		"-O2",
		*NT_COMMON_WARN,
		*cfg.get("extra_cflags", []),
		*NT_MACHDEP,
		*includes,
		*defines,
		*extra_defines,
	]

	def_file = rel(base / cfg["def"]) if "def" in cfg else None
	if kind == "nt-sys":
		ldflags = ["-DRIVER", "-DLL"]
		if cfg.get("noimplib", True):
			ldflags.append("-NOIMPLIB")
		if def_file:
			ldflags.append(f"-DEF:{def_file}")
		ldflags += [
			"-SECTION:INIT,d",
			"-NODEFAULTLIB",
			"-ALIGN:0x20",
			f"-SUBSYSTEM:{cfg.get('subsystem', 'NATIVE')}",
			*cfg.get("extra_ldflags", []),
			f"-ENTRY:{cfg.get('entry', 'DriverEntry')}",
			f"-BASE:{cfg.get('base', '0x10000')}",
		]
		default_libs = ["NTOSKRNL.LIB", "HAL.LIB"]
	elif kind == "nt-dll":
		ldflags = ["-DLL", "-NOIMPLIB", "-NODEFAULTLIB", f"-SUBSYSTEM:{cfg.get('subsystem', 'WINDOWS,4.00')}"]
		if def_file:
			ldflags.append(f"-DEF:{def_file}")
		ldflags += [
			*cfg.get("extra_ldflags", []),
			f"-ENTRY:{cfg.get('entry', 'DllMain')}",
			f"-BASE:{cfg['base']}",
		]
		default_libs = []
	else:
		raise ValueError(f"Unsupported NT target kind: {kind}")

	libs = [f"nt4/lib/{lib}" for lib in cfg.get("libs", default_libs)]

	w.variable(f"cflags_{name}", nflags(cflags))
	objs: list[str] = []
	for c in c_files:
		obj = f"build/{name}/{c.stem}.obj"
		objs.append(obj)
		w.build(
			obj,
			"nt_cc",
			rel(c),
			order_only=extra_obj_deps.get(c.stem),
			variables={"cflags": f"$cflags_{name}"},
		)

	res_list: list[str] = []
	for rc in rc_files:
		res = f"build/{name}/{rc.stem}.res"
		res_list.append(res)
		w.build(res, "nt_rc", rel(rc))

	w.build(
		output,
		"nt_link",
		objs + res_list + libs,
		implicit=[def_file] if def_file else None,
		variables={"ldflags": nflags(ldflags)},
	)
	w.build(name, "phony", output)
	w.newline()
	return output


def emit_arc_lib(w: ninja_syntax.Writer, base: Path, cfg: dict[str, Any]) -> str:
	name = cfg["name"]
	endian_flag = "-mlittle" if cfg["endian"] == "little" else "-mbig"
	cflags = [
		"-g",
		"-Os",
		"-Wall",
		"-Werror",
		f"-I{rel(base / 'include')}",
		f"-I{rel(base / 'src/templates')}",
		"-DBASELIBC_INTERNAL",
		"-DWITH_MALLOC",
		"-DWITH_STDIO",
		"-DPRINTF_LONG_SUPPORT",
		"-mcpu=750",
		"-m32",
		"-mhard-float",
		"-mno-eabi",
		"-mno-sdata",
		endian_flag,
	]
	w.variable(f"cflags_{name}", nflags(cflags))
	objs: list[str] = []
	for c in sorted((base / "src").glob("*.c")):
		obj = f"build/{name}/{c.stem}.o"
		objs.append(obj)
		w.build(obj, "arc_cc", rel(c), variables={"cflags": f"$cflags_{name}"})

	out_lib = rel(base / cfg.get("output", "libcbase.a"))
	w.build(out_lib, "arc_ar", objs)
	w.build(name, "phony", out_lib)
	w.newline()
	return out_lib


def emit_arc_elf(w: ninja_syntax.Writer, base: Path, cfg: dict[str, Any]) -> str:
	name = cfg["name"]
	is_le = cfg["endian"] == "little"
	ldscript = rel(base / cfg.get("ldscript", "of.ld"))
	lib_dirs = [f"-L{rel(base / d)}" for d in cfg.get("lib_dirs", [])]
	lib_deps = [rel(base / p) for p in cfg.get("lib_deps", [])]
	src_dir = base / cfg.get("src", "source")
	sources = sorted(src_dir.glob("*.S")) + sorted(src_dir.glob("*.c"))

	base_cflags = [
		"-mcpu=750",
		"-m32",
		*(["-mlittle"] if is_le else []),
		"-mhard-float",
		"-mno-eabi",
		"-mno-sdata",
		"-ffreestanding",
		"-ffunction-sections",
		"-fdata-sections",
		"-Ibaselibc/include",
		"-Wall",
		"-Wextra",
		cfg.get("opt", "-O2"),
		*(["-g"] if cfg.get("debug", False) else []),
		"-DWITH_STDIO",
		"-DBASELIBC_INTERNAL",
		*(f"-D{d}" for d in cfg.get("defines", [])),
	]
	base_ldflags = [
		"-mcpu=750",
		"-m32",
		*(["-mlittle"] if is_le else []),
		"-n",
		"-nostartfiles",
		"-nodefaultlibs",
		"-Wl,-gc-sections",
		*lib_dirs,
	]

	def emit_one(
		target_name: str,
		output: str,
		unstripped: str,
		map_file: str,
		extra_defs: list[str],
		max_bytes: int | None,
	) -> None:
		w.variable(f"cflags_{target_name}", nflags(base_cflags + extra_defs))
		objs: list[str] = []
		for src in sources:
			obj = f"build/{target_name}/{src.stem}.o"
			objs.append(obj)
			rule = "arc_as" if src.suffix == ".S" else "arc_cc"
			w.build(obj, rule, rel(src), variables={"cflags": f"$cflags_{target_name}"})

		ldflags = [*base_ldflags, f"-Wl,-Map,{map_file}", f"-Wl,-T{ldscript}"]
		rule = "arc_link_checked" if max_bytes is not None else "arc_link"
		link_vars = {"ldflags": nflags(ldflags), "unstripped": unstripped}
		if max_bytes is not None:
			link_vars["max_bytes"] = str(max_bytes)

		w.build(output, rule, objs, implicit=[ldscript, *lib_deps], variables=link_vars)
		w.build(target_name, "phony", output)
		w.newline()

	out_path = base / cfg["output"]
	output = rel(out_path)
	unstripped = rel(out_path.with_name(f"{out_path.stem}_unstripped{out_path.suffix}"))
	map_file = f"{output}.map"
	emit_one(name, output, unstripped, map_file, [], cfg.get("max_bytes"))

	for variant_name, variant_defs in cfg.get("variants", {}).items():
		v_out = f"build/{variant_name}/{out_path.name}"
		v_unstripped = f"build/{variant_name}/{out_path.stem}_unstripped{out_path.suffix}"
		emit_one(
			variant_name,
			v_out,
			v_unstripped,
			f"{v_out}.map",
			[f"-D{d}" for d in variant_defs],
			None,
		)

	return output


def write_build_ninja(
	manifests: list[tuple[Path, dict[str, Any]]],
	raw_defines: list[str],
	with_arc: bool,
) -> None:
	extra_defines = [f"-D{d}" for d in raw_defines]
	buf = io.StringIO()
	w = ninja_syntax.Writer(buf)

	w.variable("ninja_required_version", "1.5")
	w.variable("nt_cc", str(NT_CC))
	w.variable("nt_rc", str(NT_RC))
	w.variable("nt_ld", str(NT_LD))
	w.variable("nt_rc_inc", nflags(NT_RC_INC))
	if with_arc:
		w.variable("arc_cc", str(ARC_CC))
		w.variable("arc_ar", str(ARC_AR))
		w.variable("arc_strip", str(ARC_STRIP))
	w.newline()

	regen_args = ["python3", "build.py", "--configure-only"]
	for d in raw_defines:
		regen_args.extend(["-D", d])
	w.rule(
		"regen",
		command=nflags(regen_args),
		generator=True,
		description="REGEN build.ninja",
	)
	w.newline()

	w.rule(
		"nt_cc",
		command="$nt_cc $cflags -MMD -MP -MF $out.d -c $in -o $out",
		depfile="$out.d",
		deps="gcc",
		description="CC $out",
	)
	w.newline()

	w.rule(
		"nt_rc",
		command="$nt_cc --target=powerpcle-pc-windows-msvc -E -xc -DRC_INVOKED $nt_rc_inc $in -o $out.pp && $nt_rc /fo $out $out.pp",
		description="RC $out",
	)
	w.newline()

	w.rule("nt_link", command="$nt_ld /OUT:$out $ldflags $in", description="LINK $out")
	w.newline()

	w.rule("gen_py", command="python3 $in > $out", description="GEN $out")
	w.newline()

	if with_arc:
		w.rule(
			"arc_cc",
			command="$arc_cc $cflags -MMD -MP -MF $out.d -c $in -o $out",
			depfile="$out.d",
			deps="gcc",
			description="ARC CC $out",
		)
		w.newline()

		w.rule(
			"arc_as",
			command="$arc_cc $cflags -MMD -MP -MF $out.d -c $in -o $out",
			depfile="$out.d",
			deps="gcc",
			description="ARC AS $out",
		)
		w.newline()

		w.rule("arc_ar", command="rm -f $out && $arc_ar ru $out $in", description="ARC AR $out")
		w.newline()

		w.rule(
			"arc_link",
			command="$arc_cc $ldflags $in -lcbase -lgcc -o $out && cp $out $unstripped && $arc_strip $out",
			description="ARC LINK $out",
		)
		w.newline()

		w.rule(
			"arc_link_checked",
			command="$arc_cc $ldflags $in -lcbase -lgcc -o $out && cp $out $unstripped && $arc_strip $out && { test $$(wc -c < $out) -le $max_bytes || { echo '$out exceeds $max_bytes bytes'; rm -f $out; exit 1; }; }",
			description="ARC LINK $out",
		)
		w.newline()

	manifest_rels = [rel(m) for m, _ in manifests]
	w.build("build.ninja", "regen", ["build.py", *manifest_rels])
	w.newline()

	nt_outputs: list[str] = []
	arc_outputs: list[str] = []

	for manifest_path, doc in manifests:
		base = manifest_path.parent
		group_outputs: list[str] = []
		for cfg in doc.get("target", []):
			kind = cfg["kind"]
			if kind in ("nt-sys", "nt-dll"):
				out = emit_nt_target(w, base, cfg, extra_defines)
				nt_outputs.append(out)
				group_outputs.append(out)
			elif kind == "arc-lib":
				if with_arc:
					emit_arc_lib(w, base, cfg)
			elif kind == "arc-elf":
				if with_arc:
					out = emit_arc_elf(w, base, cfg)
					arc_outputs.append(out)
					group_outputs.append(out)
			else:
				raise ValueError(f"{rel(manifest_path)}: unknown target kind '{kind}'")

		if "group" in doc and group_outputs:
			w.build(doc["group"], "phony", group_outputs)
			w.newline()

	if nt_outputs:
		w.build("drivers", "phony", nt_outputs)
	if arc_outputs:
		w.build("arc", "phony", arc_outputs)
	w.default(nt_outputs + arc_outputs)

	ninja_file = ROOT / "build.ninja"
	content = buf.getvalue()
	changed = not ninja_file.exists() or ninja_file.read_text() != content
	if changed:
		ninja_file.write_text(content)
		print(f"[ninja] wrote {ninja_file} ({len(manifests)} manifests)")
	else:
		# Advance mtime so Ninja's generator rule doesn't keep re-firing on a touched build.toml.
		ninja_file.touch()

	compdb = ROOT / "compile_commands.json"
	if changed or not compdb.exists():
		rules = ["nt_cc", "arc_cc"] if with_arc else ["nt_cc"]
		res = subprocess.run(
			["ninja", "-C", str(ROOT), "-t", "compdb", *rules],
			text=True,
			capture_output=True,
			check=False,
		)
		if res.returncode == 0:
			compdb.write_text(res.stdout)


def clean_outputs(manifests: list[tuple[Path, dict[str, Any]]]) -> None:
	if BUILD_DIR.exists():
		shutil.rmtree(BUILD_DIR)
	for manifest_path, doc in manifests:
		base = manifest_path.parent
		for cfg in doc.get("target", []):
			kind = cfg["kind"]
			for gen in cfg.get("gen", []):
				p = base / gen["output"]
				if p.exists():
					p.unlink()
			if kind in ("nt-sys", "nt-dll"):
				out = base / cfg["output"]
				for p in (out, out.with_suffix(".lib"), out.with_suffix(".exp"), out.with_suffix(".dbg")):
					if p.exists():
						p.unlink()
			elif kind == "arc-lib":
				p = base / cfg.get("output", "libcbase.a")
				if p.exists():
					p.unlink()
			elif kind == "arc-elf":
				out = base / cfg["output"]
				for p in (
					out,
					out.with_name(f"{out.stem}_unstripped{out.suffix}"),
					Path(f"{out}.map"),
				):
					if p.exists():
						p.unlink()


def main() -> int:
	parser = argparse.ArgumentParser(description="Build maciNTosh C targets from */build.toml via Ninja")
	parser.add_argument("targets", nargs="*", help="Ninja targets (e.g. halunin, macusb, drivers, arcunin, arc)")
	parser.add_argument("--clean", action="store_true", help="Remove build outputs before building")
	parser.add_argument("--configure-only", action="store_true", help="Generate build.ninja and compile_commands.json only")
	parser.add_argument("-D", "--define", action="append", default=[], help="Extra -D macro for NT4 C targets (e.g. -D HAL_DIAG)")
	parser.add_argument("-j", "--jobs", type=int, default=None, help="Parallel ninja workers")
	args = parser.parse_args()

	manifests = load_manifests()
	if args.clean:
		clean_outputs(manifests)

	with_arc = ARC_CC.exists()
	write_build_ninja(manifests=manifests, raw_defines=args.define, with_arc=with_arc)

	if args.configure_only:
		return 0

	cmd = ["ninja", "-C", str(ROOT)]
	if args.jobs is not None:
		cmd.extend(["-j", str(args.jobs)])
	cmd.extend(args.targets)
	return subprocess.run(cmd).returncode


if __name__ == "__main__":
	sys.exit(main())

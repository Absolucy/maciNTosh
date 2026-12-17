LLVM_BIN ?= /opt/llvm-ppc-nt/bin
export LLVM_BIN
ISO ?= $(HOME)/Documents/Microsoft-Windows-NT-4.0-Workstation-PowerPC.iso
EXE := build/out/nt4/release/probe.exe

.PHONY: all smoke check imports
all: build/prepared
	__CARGO_TESTS_ONLY_SRC_ROOT="$(CURDIR)/build/library" \
	CARGO_TARGET_DIR=build/out \
	RUSTFLAGS="-Clinker=$(CURDIR)/link.sh" \
	cargo +nt-ppc build --locked --release -Zjson-target-spec --target build/nt4.json \
	  -Zbuild-std=std,panic_unwind -Zbuild-std-features=panic-unwind,compiler-builtins-mem

# Cargo assumes its sysroot sources never change. Invalidate the cached
# target artifacts on changes to the overlay or the non-Cargo link inputs.
build/prepared: prepare.py lookup.rs ws2_32.def msvcrt.def futex.rs runtime.c link.sh Makefile
	mkdir -p build
	python3 prepare.py
	$(LLVM_BIN)/llvm-lib /machine:ppc /def:ws2_32.def /out:build/ws2_32.lib
	$(LLVM_BIN)/llvm-lib /machine:ppc /def:msvcrt.def /out:build/msvcrt.lib
	$(LLVM_BIN)/clang --target=powerpcle-pc-windows-msvc -mcpu=603 -O2 -c runtime.c -o build/runtime.obj
	python3 -c 'import shutil, pathlib; p = pathlib.Path("build/out/nt4"); p.exists() and shutil.rmtree(p)'
	touch $@

smoke: all
	python3 smoke.py

imports: all
	python3 imports.py $(EXE) "$(ISO)"
	python3 imports.py build/out/nt4/release/netprobe.exe "$(ISO)"
	python3 imports.py build/out/nt4/release/threads.exe "$(ISO)"
	python3 imports.py build/out/nt4/release/unwind.exe "$(ISO)"

check: imports smoke

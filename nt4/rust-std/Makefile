LLVM_BIN ?= /opt/llvm-ppc-nt/bin
export LLVM_BIN
ISO ?= $(HOME)/Documents/Microsoft-Windows-NT-4.0-Workstation-PowerPC.iso
OUT := build/out/powerpcle-pc-windows-msvc/release
EXE := $(OUT)/probe.exe

.PHONY: all smoke check imports
all: build/prepared
	CARGO_TARGET_DIR=build/out \
	RUSTFLAGS="-Clinker=$(CURDIR)/link.sh" \
	cargo +nt-ppc build --locked --release --target powerpcle-pc-windows-msvc \
	  -Zbuild-std=std,panic_unwind -Zbuild-std-features=panic-unwind,compiler-builtins-mem

# Cargo doesn't track the link inputs below, so drop the cached target
# artifacts whenever one of them changes.
build/prepared: ws2_32.def msvcrt.def runtime.c link.sh Makefile
	mkdir -p build
	$(LLVM_BIN)/llvm-lib /machine:ppc /def:ws2_32.def /out:build/ws2_32.lib
	$(LLVM_BIN)/llvm-lib /machine:ppc /def:msvcrt.def /out:build/msvcrt.lib
	$(LLVM_BIN)/clang --target=powerpcle-pc-windows-msvc -mcpu=603 -O2 -c runtime.c -o build/runtime.obj
	rm -rf build/out/powerpcle-pc-windows-msvc
	touch $@

smoke: all
	python3 smoke.py

imports: all
	python3 imports.py $(EXE) "$(ISO)"
	python3 imports.py $(OUT)/netprobe.exe "$(ISO)"
	python3 imports.py $(OUT)/threads.exe "$(ISO)"
	python3 imports.py $(OUT)/unwind.exe "$(ISO)"

check: imports smoke

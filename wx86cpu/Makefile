LLVM_BIN ?= /opt/llvm-ppc-nt/bin
export LLVM_BIN
LIBTOOL := $(LLVM_BIN)/llvm-lib
PPC := powerpcle-pc-windows-msvc
OUT_DLL := target/$(PPC)/release/wx86cpu.dll

.PHONY: all test clean
all: wx86cpu.dll

build:
	mkdir -p $@

build/wx86.lib: wx86.def | build
	$(LIBTOOL) /machine:ppc /def:$< /out:$@

wx86cpu.dll: build/wx86.lib wx86cpu.def link.sh Cargo.toml $(wildcard src/*.rs src/*/*.rs)
	RUSTFLAGS="-Clinker=$(CURDIR)/link.sh" \
	cargo +nt-ppc rustc --lib --crate-type cdylib --target $(PPC) --release \
		-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem
	cp -f $(OUT_DLL) $@

test:
	cargo nextest run

clean:
	rm -rf build target wx86cpu.dll

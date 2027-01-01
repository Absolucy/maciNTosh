LLVM_BIN ?= /opt/llvm-ppc-nt/bin
export LLVM_BIN
LIBTOOL := $(LLVM_BIN)/llvm-lib
PPC := powerpcle-pc-windows-msvc
RUST_SOURCES := $(wildcard src/*.rs src/*/*.rs src/cpu/fpu/*.rs src/jit/compile/*.rs src/jit/compile/x87/*.rs src/wowppc/profile/*.rs)
OUT_DLL := target/$(PPC)/release/wx86cpu.dll

.PHONY: all wowppc wowppc-profile test clean
all: wx86cpu.dll

build:
	mkdir -p $@

build/wx86.lib: wx86.def | build
	$(LIBTOOL) /machine:ppc /def:$< /out:$@

wx86cpu.dll: build/wx86.lib wx86cpu.def link.sh Cargo.toml $(RUST_SOURCES)
	RUSTFLAGS="-Clinker=$(CURDIR)/link.sh" \
	cargo +nt-ppc rustc --lib --crate-type cdylib --target $(PPC) --release \
		-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem
	cp -f $(OUT_DLL) $@

wowppc: wowppc.dll

wowppc.dll: wowppc.def link_wowppc.sh Cargo.toml $(RUST_SOURCES)
	RUSTFLAGS="-Clinker=$(CURDIR)/link_wowppc.sh" \
	cargo +nt-ppc rustc --lib --crate-type cdylib --features wowppc --target $(PPC) --release \
		-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem
	cp -f $(OUT_DLL) $@

# Separate target directory keeps the instrumented DLL out of normal images.
wowppc-profile: | build
	RUSTFLAGS="-Clinker=$(CURDIR)/link_wowppc.sh -Clink-arg=/map:$(CURDIR)/build/wowppc.map" \
	cargo +nt-ppc rustc --target-dir target/profile --lib --crate-type cdylib --features hw-profile --target $(PPC) --release \
		-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem
	cp -f target/profile/$(PPC)/release/wx86cpu.dll build/wowppc.dll

test:
	cargo nextest run
	cargo nextest run --features wowppc

clean:
	rm -rf build target wx86cpu.dll wowppc.dll

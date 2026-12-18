LLVM_BIN ?= /opt/llvm-ppc-nt/bin
NT4_DIR := ../../nt4
LD := $(LLVM_BIN)/lld-link
LIB := $(NT4_DIR)/lib
PPC := powerpcle-pc-windows-msvc

APP_LIB := target/$(PPC)/release/wghelper.lib
DRV_OUT := ../../crates/target/$(PPC)/release/wgdrv.exe

.PHONY: all clean driver dist wgdrv.sys

all: wghelper.exe wgdrv.sys

$(APP_LIB): Cargo.toml $(wildcard src/*.rs) ../wg-ipc/src/lib.rs $(wildcard ../wg-proto/src/*.rs)
	cargo +nt-ppc build -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --target $(PPC) --release

wghelper.exe: $(APP_LIB)
	$(LD) -out:$@ -machine:ppc -nodefaultlib -entry:mainCRTStartup -subsystem:console,4.00 -base:0x00400000 $^ \
		$(addprefix $(LIB)/,KERNEL32.LIB ADVAPI32.LIB WS2_32.LIB)

wgdrv.sys:
	cd ../../crates && CARGO_TARGET_POWERPCLE_PC_WINDOWS_MSVC_LINKER=$(LD) cargo +nt-ppc build -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --release -p wgdrv
	cp $(DRV_OUT) $@

dist: all
	mkdir -p ../dist
	cp wghelper.exe wgdrv.sys ../../crates/wgdrv/OEMSETUP.INF ../README.md ../dist/

clean:
	rm -rf target wghelper.exe wgdrv.sys

LLVM_BIN ?= /opt/llvm-ppc-nt/bin
NT4_DIR := ../../nt4
CC := $(LLVM_BIN)/clang
LD := $(LLVM_BIN)/lld-link
RC := $(LLVM_BIN)/llvm-rc
LIB := $(NT4_DIR)/lib
PPC := powerpcle-pc-windows-msvc
HOST_WIN := x86_64-pc-windows-gnu

APP_LIB := target/$(PPC)/release/smb2mount.lib
DRV_OUT := ../../crates/target/$(PPC)/release/smb2fs.exe

.PHONY: all clean driver dist smoke smb2fs.sys

all: smb2mount.exe smb2fs.sys

build:
	mkdir -p $@

$(APP_LIB): Cargo.toml $(wildcard src/*.rs) ../smb2-ipc/src/lib.rs $(wildcard ../smb2-proto/src/*.rs)
	cargo +nt-ppc build --target $(PPC) --release

build/smb2mount.res: smb2mount.rc ids.h netdrive.ico | build
	$(CC) --target=$(PPC) -E -xc -DRC_INVOKED $< -o build/smb2mount.i
	$(RC) /fo $@ build/smb2mount.i

smb2mount.exe: $(APP_LIB) build/smb2mount.res
	$(LD) -out:$@ -machine:ppc -nodefaultlib -entry:WinMainCRTStartup -subsystem:windows,4.00 -base:0x00400000 $^ \
		$(addprefix $(LIB)/,KERNEL32.LIB USER32.LIB GDI32.LIB ADVAPI32.LIB SHELL32.LIB WS2_32.LIB)

smb2fs.sys:
	cd ../../crates && cargo +nt-ppc build --release -p smb2fs
	cp $(DRV_OUT) $@

dist: all
	mkdir -p ../dist
	cp smb2mount.exe smb2fs.sys ../README.md ../dist/

smoke: | build
	cargo +stable build --release --features smoke --target $(HOST_WIN)
	x86_64-w64-mingw32-windres smb2mount.rc -o build/resources.o
	x86_64-w64-mingw32-gcc -O2 -mwindows -Wl,-u,WinMain target/$(HOST_WIN)/release/libsmb2mount.a build/resources.o -o build/smb2mount_smoke.exe -luser32 -lgdi32 -ladvapi32 -lshell32 -lws2_32 -lkernel32

clean:
	rm -rf build target smb2mount.exe smb2fs.sys

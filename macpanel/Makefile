LLVM_BIN ?= /opt/llvm-ppc-nt/bin
ENTII_DIR ?= /home/lucy/Code/sources/misc/entii-for-workcubes
CC := $(LLVM_BIN)/clang
LD := $(LLVM_BIN)/lld-link
RC := $(LLVM_BIN)/llvm-rc
LIB := $(ENTII_DIR)/lib
TARGET := --target=powerpcle-pc-windows-msvc
FLAGS := $(TARGET) -mcpu=603 -mhard-float -fmsc-version=900 -fno-builtin -O2 \
 -D_WIN32_WINNT=0x0400 -D_PPC_ -D_DLL=1 -Wall -Wno-pragma-pack -Wno-ignored-attributes \
 -Wno-nonportable-include-path -Wno-visibility -Wno-microsoft-anon-tag \
 -I$(ENTII_DIR)/nt4/sdk -I$(ENTII_DIR)/nt4/crt -I$(ENTII_DIR)/nt4/ddk -I../inc
LINK := -dll -noimplib -nodefaultlib
.PHONY: all clean
all: macintosh.cpl macinfo.sys
build:
	mkdir -p $@
build/%.obj: %.c ../inc/macinfo.h | build
	$(CC) $(FLAGS) -D_NTDRIVER_ -c $< -o $@
macinfo.sys: build/info.obj build/fan.obj
	$(LD) $(LINK) -out:$@ -driver -subsystem:native -entry:DriverEntry -base:0x10000 $^ $(LIB)/NTOSKRNL.LIB $(LIB)/HAL.LIB
build/panel.obj: panel.c ids.h ../inc/macinfo.h ../macsnddrv/inc/macsnd_ioctl.h | build
	$(CC) $(FLAGS) -DWIN32 -c $< -o $@
build/panel.res: panel.rc ids.h imac.ico tower.ico classic.ico | build
	$(CC) $(TARGET) -E -xc -DRC_INVOKED $< -o build/panel.i
	$(RC) /fo $@ build/panel.i
macintosh.cpl: build/panel.obj build/panel.res
	$(LD) $(LINK) -out:$@ -entry:DllMain -export:CPlApplet -subsystem:windows,4.00 -base:0x6be00000 $^ \
	  $(addprefix $(LIB)/,KERNEL32.LIB USER32.LIB GDI32.LIB COMCTL32.LIB ADVAPI32.LIB WINMM.LIB NTDLL.LIB)
clean:
	rm -rf build macintosh.cpl macinfo.sys

.PHONY: smoke
smoke: | build
	x86_64-w64-mingw32-windres panel.rc -o build/resources.o
	x86_64-w64-mingw32-gcc -O2 -I../inc smoke.c build/resources.o -o build/smoke.exe -lgdi32 -lcomctl32 -lwinmm

DEVKITPPC ?= /opt/devkitpro/devkitPPC
export DEVKITPPC
.PHONY: kit
kit: all
	$(MAKE) -C ../arcloader_unin
	$(MAKE) -C ../arcunin
	$(MAKE) -C ../macusbdrv
	$(MAKE) -C ../macsnddrv macsnd.sys
	$(MAKE) -C ../gmacdrv
	$(MAKE) -C ../r128drv
	$(MAKE) -C ../r128disp
	mkdir -p build/kit/firmware build/kit/drivers build/kit/SOUND build/kit/RAGE128 build/kit/GMAC
	cp ../macsnddrv/OEMSETUP.INF ../macsnddrv/macsnd.dll ../macsnddrv/macsnd.sys build/kit/SOUND/
	cp ../r128drv/r128mp.sys ../r128disp/r128disp.dll build/kit/RAGE128/
	sed 's/\r$$//;s/$$/\r/' ../r128disp/r128.inf > build/kit/RAGE128/r128.inf
	cp ../gmacdrv/gmacdrv.sys build/kit/GMAC/
	sed 's/\r$$//;s/$$/\r/' ../gmacdrv/OEMSETUP.INF > build/kit/GMAC/OEMSETUP.INF
	cp ../arcloader_unin/stage1.elf ../arcunin/stage2.elf build/kit/firmware/
	cp ../macusbdrv/macusb.sys ../macsnddrv/macsnd.sys ../r128disp/r128disp.dll build/kit/drivers/
	cp macintosh.cpl macinfo.sys build/kit/
	sed 's/$$/\r/' macinfo.reg > build/kit/macinfo.reg
	sed 's/$$/\r/' README.md > build/kit/README.TXT
	cd build/kit && zip -q -r -FS ../Macintosh-NT4-PPC.zip .

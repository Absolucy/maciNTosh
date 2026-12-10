.SUFFIXES:

THIS_MAKEFILE     := $(abspath $(lastword $(MAKEFILE_LIST)))
CURRENT_DIRECTORY := $(abspath $(dir $(THIS_MAKEFILE)))

ENTII_DIR ?= /home/lucy/Code/sources/misc/entii-for-workcubes
LLVM_BIN  ?= /home/lucy/Code/compiler-stuff/llvm-project/build/bin

BUILD   := build
SYS_DIR := sys
DLL_DIR := dll

CC      := $(LLVM_BIN)/clang
RC      := $(LLVM_BIN)/llvm-rc
LD      := $(LLVM_BIN)/lld-link

INCLUDE := \
	-I$(ENTII_DIR)/nt4/sdk \
	-I$(ENTII_DIR)/nt4/crt \
	-I$(ENTII_DIR)/inc \
	-I$(ENTII_DIR)/nt4/ddk \
	-I$(ENTII_DIR)/nt4/hal \
	-I$(CURRENT_DIRECTORY)/inc \
	-I$(CURRENT_DIRECTORY)/../inc

MACHDEP := \
	--target=powerpcle-pc-windows-msvc -mcpu=603 -mhard-float \
	-fmsc-version=900 -fno-builtin \
	-D_WIN32_WINNT=0x0400 -D_PPC_ -D_DLL=1

COMMON_WARN := \
	-Wall -Wno-unused-function -Wno-pragma-pack \
	-Wno-ignored-attributes -Wno-nonportable-include-path \
	-Wno-visibility -Wno-microsoft-anon-tag

# Kernel-mode driver (macsnd.sys)
SYS_CFLAGS  := -O2 $(COMMON_WARN) $(MACHDEP) $(INCLUDE) -D_NTDRIVER_
SYS_LDFLAGS := -DRIVER -DLL -NOIMPLIB -SECTION:INIT,d -NODEFAULTLIB -ALIGN:0x20 \
               -SUBSYSTEM:NATIVE -ENTRY:DriverEntry -BASE:0x10000
SYS_LIBS    := $(ENTII_DIR)/lib/NTOSKRNL.LIB $(ENTII_DIR)/lib/HAL.LIB

# User-mode WinMM driver DLL (macsnd.dll)
DLL_CFLAGS  := -O2 $(COMMON_WARN) $(MACHDEP) $(INCLUDE) -DWIN32 -DUNICODE -D_UNICODE
DLL_LDFLAGS := -DLL -NOIMPLIB -NODEFAULTLIB -SUBSYSTEM:WINDOWS,4.00 \
               -ENTRY:DllMain -DEF:$(DLL_DIR)/macsnd.def -BASE:0x6BC00000
DLL_LIBS    := $(ENTII_DIR)/lib/KERNEL32.LIB $(ENTII_DIR)/lib/USER32.LIB \
               $(ENTII_DIR)/lib/ADVAPI32.LIB $(ENTII_DIR)/lib/WINMM.LIB \
               $(ENTII_DIR)/lib/NTDLL.LIB

SYS_CFILES  := $(wildcard $(SYS_DIR)/*.c)
SYS_OFILES  := $(patsubst $(SYS_DIR)/%.c,$(BUILD)/sys_%.obj,$(SYS_CFILES))
SYS_RES     := $(BUILD)/macsnd_sys.res

DLL_CFILES  := $(wildcard $(DLL_DIR)/*.c)
DLL_OFILES  := $(patsubst $(DLL_DIR)/%.c,$(BUILD)/dll_%.obj,$(DLL_CFILES))
DLL_RES     := $(BUILD)/macsnd_dll.res

.PHONY: all clean

all: macsnd.sys macsnd.dll

$(BUILD):
	@mkdir -p $(BUILD)

$(BUILD)/sys_%.obj: $(SYS_DIR)/%.c | $(BUILD)
	@echo "  CC    $<"
	@$(CC) -MMD -MP -MF $(BUILD)/sys_$*.d $(SYS_CFLAGS) -c $< -o $@

$(BUILD)/dll_%.obj: $(DLL_DIR)/%.c | $(BUILD)
	@echo "  CC    $<"
	@$(CC) -MMD -MP -MF $(BUILD)/dll_$*.d $(DLL_CFLAGS) -c $< -o $@

$(SYS_RES): $(SYS_DIR)/macsnd_sys.rc | $(BUILD)
	@echo "  RC    $<"
	@$(CC) --target=powerpcle-pc-windows-msvc -E -xc -DRC_INVOKED \
		-I$(ENTII_DIR)/nt4/sdk -I$(ENTII_DIR)/nt4/crt -I$(ENTII_DIR)/nt4/ddk \
		$< -o $(BUILD)/macsnd_sys.rc.pp
	@$(RC) /fo $@ $(BUILD)/macsnd_sys.rc.pp

$(DLL_RES): $(DLL_DIR)/macsnd_dll.rc | $(BUILD)
	@echo "  RC    $<"
	@$(CC) --target=powerpcle-pc-windows-msvc -E -xc -DRC_INVOKED \
		-I$(ENTII_DIR)/nt4/sdk -I$(ENTII_DIR)/nt4/crt -I$(ENTII_DIR)/nt4/ddk \
		$< -o $(BUILD)/macsnd_dll.rc.pp
	@$(RC) /fo $@ $(BUILD)/macsnd_dll.rc.pp

macsnd.sys: $(SYS_OFILES) $(SYS_RES)
	@echo "  LINK  $@"
	@$(LD) /OUT:$@ $(SYS_LDFLAGS) $^ $(SYS_LIBS)

macsnd.dll: $(DLL_OFILES) $(DLL_RES) $(DLL_DIR)/macsnd.def
	@echo "  LINK  $@"
	@$(LD) /OUT:$@ $(DLL_LDFLAGS) $(DLL_OFILES) $(DLL_RES) $(DLL_LIBS)

clean:
	@rm -rf $(BUILD) macsnd.sys macsnd.dll

-include $(wildcard $(BUILD)/*.d)

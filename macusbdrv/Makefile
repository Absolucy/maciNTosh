.SUFFIXES:

THIS_MAKEFILE     := $(abspath $(lastword $(MAKEFILE_LIST)))
CURRENT_DIRECTORY := $(abspath $(dir $(THIS_MAKEFILE)))

NT4_DIR := ../nt4
LLVM_BIN  ?= /opt/llvm-ppc-nt/bin

TARGET  := macusb
BUILD   := build
SOURCES := source

CC      := $(LLVM_BIN)/clang
RC      := $(LLVM_BIN)/llvm-rc
LD      := $(LLVM_BIN)/lld-link

INCLUDE := \
	-I$(NT4_DIR)/sdk \
	-I$(NT4_DIR)/crt \
	-I$(NT4_DIR)/ddk \
	-I$(NT4_DIR)/hal \
	-I$(CURRENT_DIRECTORY)/../inc

MACHDEP := \
	--target=powerpcle-pc-windows-msvc -mcpu=603 -mhard-float \
	-fmsc-version=900 -fno-builtin \
	-D_WIN32_WINNT=0x0400 -D_PPC_ -D_DLL=1

# DEFINES=-DUSB_DIAG adds the [probe] bring-up lines, see source/entry.c.
CFLAGS   := -O2 -Wall -Wno-unused-function -Wno-pragma-pack \
            -Wno-ignored-attributes -Wno-nonportable-include-path \
            -Wno-visibility $(MACHDEP) $(INCLUDE) -D_NTDRIVER_ $(DEFINES)
LDFLAGS  := -DRIVER -DLL -NOIMPLIB -SECTION:INIT,d -NODEFAULTLIB -ALIGN:0x20 \
            -SUBSYSTEM:NATIVE -ENTRY:DriverEntry -BASE:0x10000
LIBS     := $(NT4_DIR)/lib/NTOSKRNL.LIB $(NT4_DIR)/lib/HAL.LIB

CFILES   := $(wildcard $(SOURCES)/*.c)
RCFILES  := $(wildcard $(SOURCES)/*.rc)
OFILES   := $(patsubst $(SOURCES)/%.c,$(BUILD)/%.obj,$(CFILES))
RESFILES := $(patsubst $(SOURCES)/%.rc,$(BUILD)/%.res,$(RCFILES))

.PHONY: all clean

all: $(TARGET).sys

$(BUILD):
	@mkdir -p $(BUILD)

$(BUILD)/%.obj: $(SOURCES)/%.c | $(BUILD)
	@echo "  CC    $<"
	@$(CC) -MMD -MP -MF $(BUILD)/$*.d $(CFLAGS) -c $< -o $@

$(BUILD)/%.res: $(SOURCES)/%.rc | $(BUILD)
	@echo "  RC    $<"
	@$(CC) --target=powerpcle-pc-windows-msvc -E -xc -DRC_INVOKED \
		-I$(NT4_DIR)/sdk -I$(NT4_DIR)/crt -I$(NT4_DIR)/ddk \
		$< -o $(BUILD)/$*.rc.pp
	@$(RC) /fo $@ $(BUILD)/$*.rc.pp

$(TARGET).sys: $(OFILES) $(RESFILES)
	@echo "  LINK  $@"
	@$(LD) /OUT:$@ $(LDFLAGS) $^ $(LIBS)

clean:
	@rm -rf $(BUILD) $(TARGET).sys $(TARGET).dbg

-include $(wildcard $(BUILD)/*.d)

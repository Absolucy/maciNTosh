.SUFFIXES:

THIS_MAKEFILE     := $(abspath $(lastword $(MAKEFILE_LIST)))
CURRENT_DIRECTORY := $(abspath $(dir $(THIS_MAKEFILE)))

ENTII_DIR ?= /home/lucy/Code/sources/misc/entii-for-workcubes
LLVM_BIN  ?= /opt/llvm-ppc-nt/bin

TARGET  := r128disp
BUILD   := build
SOURCES := source

CC      := $(LLVM_BIN)/clang
RC      := $(LLVM_BIN)/llvm-rc
LD      := $(LLVM_BIN)/lld-link

INCLUDE := \
	-I$(ENTII_DIR)/nt4/sdk \
	-I$(ENTII_DIR)/nt4/crt \
	-I$(ENTII_DIR)/inc \
	-I$(ENTII_DIR)/nt4/ddk \
	-I$(ENTII_DIR)/nt4/hal \
	-I$(CURRENT_DIRECTORY)/../inc

MACHDEP := \
	--target=powerpcle-pc-windows-msvc -mcpu=603 -mhard-float \
	-fmsc-version=900 -fno-builtin \
	-D_WIN32_WINNT=0x0400 -D_PPC_ -D_DLL=1

CFLAGS   := -O2 -Wall -Wno-unused-function -Wno-pragma-pack \
            -Wno-ignored-attributes -Wno-nonportable-include-path \
            -Wno-visibility $(MACHDEP) $(INCLUDE) -D_NTDRIVER_
LDFLAGS  := -DRIVER -DLL -NOIMPLIB -SECTION:INIT,d -NODEFAULTLIB -ALIGN:0x20 \
            -SUBSYSTEM:NATIVE,3.50 -VERSION:3.50 -OSVERSION:3.50 \
            -ENTRY:DrvEnableDriver -BASE:0x62200000
LIBS     := $(ENTII_DIR)/lib/WIN32K.LIB

CFILES   := $(wildcard $(SOURCES)/*.c)
RCFILES  := $(wildcard $(SOURCES)/*.rc)
OFILES   := $(patsubst $(SOURCES)/%.c,$(BUILD)/%.obj,$(CFILES))
RESFILES := $(patsubst $(SOURCES)/%.rc,$(BUILD)/%.res,$(RCFILES))

.PHONY: all clean

all: $(TARGET).dll

$(BUILD):
	@mkdir -p $(BUILD)

$(BUILD)/%.obj: $(SOURCES)/%.c | $(BUILD)
	@echo "  CC    $<"
	@$(CC) -MMD -MP -MF $(BUILD)/$*.d $(CFLAGS) -c $< -o $@

$(BUILD)/%.res: $(SOURCES)/%.rc | $(BUILD)
	@echo "  RC    $<"
	@$(CC) --target=powerpcle-pc-windows-msvc -E -xc -DRC_INVOKED \
		-I$(ENTII_DIR)/nt4/sdk -I$(ENTII_DIR)/nt4/crt -I$(ENTII_DIR)/nt4/ddk \
		$< -o $(BUILD)/$*.rc.pp
	@$(RC) /fo $@ $(BUILD)/$*.rc.pp

$(TARGET).dll: $(OFILES) $(RESFILES)
	@echo "  LINK  $@"
	@$(LD) /OUT:$@ $(LDFLAGS) $^ $(LIBS)

clean:
	@rm -rf $(BUILD) $(TARGET).dll $(TARGET).dbg

-include $(wildcard $(BUILD)/*.d)

$(BUILD)/enable.obj: $(BUILD)/gamma.h
$(BUILD)/gamma.h: gamma.py | $(BUILD)
	python3 $< > $@

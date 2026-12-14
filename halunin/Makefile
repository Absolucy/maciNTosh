.SUFFIXES:

THIS_MAKEFILE     := $(abspath $(lastword $(MAKEFILE_LIST)))
CURRENT_DIRECTORY := $(abspath $(dir $(THIS_MAKEFILE)))

NT4_DIR := ../nt4
LLVM_BIN  ?= /opt/llvm-ppc-nt/bin

TARGET  := halunin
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
	-I$(CURRENT_DIRECTORY)/../inc \
	-I$(CURRENT_DIRECTORY)/$(SOURCES)

MACHDEP := \
	--target=powerpcle-pc-windows-msvc -mcpu=603 -mhard-float \
	-fmsc-version=900 -fno-builtin \
	-D_WIN32_WINNT=0x0400 -D_PPC_ -D_DLL=1 -D_NTHALDLL_ \
	-D__FORCE_MSR_LE__ -D__BIG_ENDIAN_SYSTEM__

# DEFINES=-DHAL_DIAG builds the G4 test HAL (counters, report, USB log), see
# source/diag.inc. Add -DHAL_DIAG_ACK for the manual MPIC ack experiment.
CFLAGS   := -O2 -Wall -Wno-unused-function -Wno-pragma-pack \
            -Wno-ignored-attributes -Wno-unknown-attributes \
            -Wno-nonportable-include-path -Wno-visibility \
            -Wno-microsoft-anon-tag -Wno-multichar \
            $(MACHDEP) $(INCLUDE) $(DEFINES)
LDFLAGS  := -DRIVER -DLL -DEF:$(SOURCES)/hal.def -SECTION:INIT,d -NODEFAULTLIB \
            -ALIGN:0x20 -SUBSYSTEM:NATIVE -ENTRY:HalInitSystem -BASE:0x80010000
LIBS     := $(NT4_DIR)/lib/NTOSKRNL.LIB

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
		-I$(NT4_DIR)/sdk -I$(NT4_DIR)/crt -I$(NT4_DIR)/ddk \
		$< -o $(BUILD)/$*.rc.pp
	@$(RC) /fo $@ $(BUILD)/$*.rc.pp

$(TARGET).dll: $(OFILES) $(RESFILES) $(SOURCES)/hal.def
	@echo "  LINK  $@"
	@$(LD) /OUT:$@ $(LDFLAGS) $(OFILES) $(RESFILES) $(LIBS)

clean:
	@rm -rf $(BUILD) $(TARGET).dll $(TARGET).lib $(TARGET).exp $(TARGET).dbg

-include $(wildcard $(BUILD)/*.d)

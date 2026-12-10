.SUFFIXES:

THIS_MAKEFILE     := $(abspath $(lastword $(MAKEFILE_LIST)))
CURRENT_DIRECTORY := $(abspath $(dir $(THIS_MAKEFILE)))

ENTII_DIR ?= /home/lucy/Code/sources/misc/entii-for-workcubes
PEPPC     ?= /usr/bin

TARGET  := gmacdrv
BUILD   := build
SOURCES := source

PREFIX  := powerpcle-pe-winnt-
CC      := $(PEPPC)/$(PREFIX)gcc
GCPP    := $(PEPPC)/$(PREFIX)cpp

WINE_BIN := $(shell winepath -w $(ENTII_DIR)/msvc-ppc/bin)
WINE_LIB := $(shell winepath -w $(ENTII_DIR)/lib)
WINE_ENV := WINEDEBUG=-all WINEPATH="$(WINE_BIN);$(WINE_LIB)"
WIN_RUN  := $(WINE_ENV) wine cmd.exe /c

WPATH = $(subst \,\\,$(shell winepath -w $(1)))

INCLUDE := \
	-I$(ENTII_DIR)/nt4/sdk \
	-I$(ENTII_DIR)/nt4/crt \
	-I$(ENTII_DIR)/inc \
	-I$(ENTII_DIR)/nt4/ddk \
	-I$(ENTII_DIR)/nt4/hal \
	-I$(CURRENT_DIRECTORY)/../inc

MACHDEP := \
	-D_WIN32_WINNT=0x0400 -mcpu=603 -mhard-float -fms-extensions \
	-Wno-builtin-declaration-mismatch \
	-D"__int64=long long" -D_M_PPC -D_PPC_ -D_WIN32 \
	-D__unaligned= -D_DLL=1 -D__STDC__=0 -D_MSC_VER=0 \
	-D__cdecl= -D__stdcall= -fno-builtin

CFLAGS   := -O1 -Wall -Wno-unused-function $(MACHDEP) $(INCLUDE) -D_NTDRIVER_ -DNDIS_MINIPORT_DRIVER=1 -DNDIS40_MINIPORT=1 -DBINARY_COMPATIBLE=0
LDFLAGS  := -DRIVER -DLL -SECTION:INIT,d -NODEFAULTLIB -ALIGN:0x20 \
            -SUBSYSTEM:NATIVE -ENTRY:DriverEntry -BASE:0x10000
LIBS     := $(ENTII_DIR)/lib/NDIS.LIB $(ENTII_DIR)/lib/NTOSKRNL.LIB $(ENTII_DIR)/lib/HAL.LIB

CFILES   := $(wildcard $(SOURCES)/*.c)
RCFILES  := $(wildcard $(SOURCES)/*.rc)
OFILES   := $(patsubst $(SOURCES)/%.c,$(BUILD)/%.obj,$(CFILES))
RESFILES := $(patsubst $(SOURCES)/%.rc,$(BUILD)/%.res,$(RCFILES))

.PHONY: all clean

all: $(TARGET).sys

$(BUILD):
	@mkdir -p $(BUILD)

$(BUILD)/%.as: $(SOURCES)/%.c | $(BUILD)
	@echo "  CC    $<"
	@$(CC) -MMD -MP -MF $(BUILD)/$*.d $(CFLAGS) -S $< -o $@

$(BUILD)/%.asm: $(BUILD)/%.as
	@$(GCPP) -P -w -o $@ $<

$(BUILD)/%.obj: $(BUILD)/%.asm
	@echo "  PASM  $(notdir $<)"
	@$(WIN_RUN) pasm.exe -o $(call WPATH,$@) $(call WPATH,$<)

$(BUILD)/%.res: $(SOURCES)/%.rc | $(BUILD)
	@echo "  RC    $<"
	@$(WIN_RUN) rc.exe -fo $(call WPATH,$@) \
		-i $(call WPATH,$(ENTII_DIR)/nt4/sdk) \
		-i $(call WPATH,$(ENTII_DIR)/nt4/sdk/crt) \
		-i $(call WPATH,$(ENTII_DIR)/nt4/ddk) \
		$(call WPATH,$<)

$(TARGET).sys: $(OFILES) $(RESFILES)
	@echo "  LINK  $@"
	@$(WIN_RUN) link.exe \
		/OUT:$(call WPATH,$(CURRENT_DIRECTORY)/$@) \
		$(LDFLAGS) \
		$(foreach f,$^,$(call WPATH,$(CURRENT_DIRECTORY)/$(f))) \
		$(foreach l,$(LIBS),$(call WPATH,$(l)))

clean:
	@rm -rf $(BUILD) $(TARGET).sys $(TARGET).dbg

-include $(wildcard $(BUILD)/*.d)

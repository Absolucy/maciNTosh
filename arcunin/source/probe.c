// Debug probes for the Sawtooth G4 NT freeze. See probe.h and probe_blob.S.
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "arc.h"
#include "arcconsole.h"
#include "ide.h"
#include "processor.h"
#include "runtime.h"
#include "timer.h"
#include "usblog.h"
#include "probe.h"
#include "probe_blob.h"

extern char ProbeBlobStart[], ProbeBlobEnd[];
extern char ProbeExcEntry[];
extern char ProbeStubKernelEntry[], ProbeStubKernelEntry_displaced[], ProbeStubKernelEntry_back[];
extern char ProbeStubBugCheck[], ProbeStubBugCheck_displaced[], ProbeStubBugCheck_back[];
extern char ProbeStubKePhase0MapIo[], ProbeStubKePhase0MapIo_displaced[], ProbeStubKePhase0MapIo_back[];
extern char ProbeStubHalInitProcessor[], ProbeStubHalInitProcessor_displaced[], ProbeStubHalInitProcessor_back[];
extern char ProbeStubHalSweepDcache[], ProbeStubHalSweepDcache_displaced[], ProbeStubHalSweepDcache_back[];
extern char ProbeStubHalInitSystem[], ProbeStubHalInitSystem_displaced[], ProbeStubHalInitSystem_back[];
extern char ProbeStubHalClearScreen[], ProbeStubHalClearScreen_displaced[], ProbeStubHalClearScreen_back[];
extern char ProbeStubHalMacIoCheck[], ProbeStubHalMacIoCheck_displaced[], ProbeStubHalMacIoCheck_back[];
extern char ProbeStubHalMapMacIo[], ProbeStubHalMapMacIo_displaced[], ProbeStubHalMapMacIo_back[];
extern char ProbeStubHalMpicSetup[], ProbeStubHalMpicSetup_displaced[], ProbeStubHalMpicSetup_back[];
extern char ProbeStubHalInitMpic[], ProbeStubHalInitMpic_displaced[], ProbeStubHalInitMpic_back[];
extern char ProbeStubMpicLoopDone[], ProbeStubMpicLoopDone_displaced[], ProbeStubMpicLoopDone_back[];
extern char ProbeStubHalEnableInterrupt[], ProbeStubHalEnableInterrupt_displaced[], ProbeStubHalEnableInterrupt_back[];
extern char ProbeStubRealEntered[], ProbeStubRealEntered_displaced[], ProbeStubRealEntered_back[];
extern char ProbeStubTrapsCopied[], ProbeStubTrapsCopied_displaced[], ProbeStubTrapsCopied_back[];
extern char ProbeStubSegments[], ProbeStubSegments_displaced[], ProbeStubSegments_back[];
extern char ProbeStubBatsLoaded[], ProbeStubBatsLoaded_displaced[], ProbeStubBatsLoaded_back[];
extern char ProbeStubKiVirtual[], ProbeStubKiVirtual_displaced[], ProbeStubKiVirtual_back[];
extern char ProbeStubGoVirtual[], ProbeStubGoVirtual_displaced[], ProbeStubGoVirtual_back[];

extern void UsbStopAllControllers(void);
void sync_before_exec(const void* p, ULONG len);

#define PB_OFF(sym) ((ULONG)(sym) - (ULONG)ProbeBlobStart)
#define PB_WORD(off) (*(volatile ULONG*)(PB_VA + (off)))

// setupldr loads everything into low memory; stop before arcunin's heaps near 256MB
#define PROBE_SCAN_END 0x88000000u

// Emulator test builds set this to a slot number to freeze right after that
// square is painted, before NT paints over the screen. 0 means never.
#ifndef PROBE_HOLD_SLOT
#define PROBE_HOLD_SLOT 0
#endif

// Slots are numbered in boot order, so the squares read left to right.
static const ULONG s_SlotColors[32] = {
	0x0000FF00, 0x0000FF00, // 0 DCACHEMODE hook, 1 hooks installed
	0x0000FFFF, 0x0000FFFF, // 2 kernel entry callback, 3 log saved
	0x0000FFFF, 0x0000FFFF, // 4 USB stopped, 5 caches flushed, back to the kernel
	0x00FF8000, 0x00FF8000, // 6-11 KiSystemStartup's real-mode body, see s_RealPoints
	0x00FF8000, 0x00FF8000,
	0x00FF8000, 0x00FF8000,
	0x00FFFF00, 0x00FFFF00, // 12 HalInitializeProcessor, 13 HalSweepDcache
	0x00FF00FF, 0x00FF00FF, // 14 HalInitSystem phase 0, 15 KePhase0MapIo
	// Second row. HalpClearScreen only wipes the top 400 scanlines on the
	// G4 (it ignores the 3072-byte stride), so only squares painted after it,
	// slots 17 on, stay visible.
	0x00FFFFFF,             // 16 HalpClearScreen
	0x00FFFF00, 0x00FFFF00, // 17 Mac-IO check, 18 Mac-IO mapped
	0x00FF00FF, 0x00FF00FF, // 19 MPIC setup, 20 HalpInitMpic
	0x0000FF00,             // 21 all 63 MPIC sources programmed
	0x00FFFFFF,             // 22 HalInitSystem phase 1
	0x00FF8000,             // 23 first HalEnableSystemInterrupt (a driver hooking up its interrupt)
	0x00808080, 0x00808080, 0x00808080, 0x00808080, 0x00808080, 0x00808080, 0x00808080, 0x00808080,
};

// halunin.dll internals around HalInitSystem phase 0 after the display is up,
// as image offsets with the instruction each hook displaces. Found in IDA.
typedef struct {
	const char* Name;
	ULONG Rva;
	ULONG Word;
	char* Stub;
	char* Displaced;
	char* Back;
} PROBE_HAL_POINT;

static const PROBE_HAL_POINT s_HalPoints[] = {
	{ "HalpClearScreen", 0x2A80, 0x81228194u, ProbeStubHalClearScreen, ProbeStubHalClearScreen_displaced, ProbeStubHalClearScreen_back },
	// checks the Mac-IO node in the ARC tree, bugchecks 0x79 on Cuda machines
	{ "macio check", 0x582C, 0x7C0802A6u, ProbeStubHalMacIoCheck, ProbeStubHalMacIoCheck_displaced, ProbeStubHalMacIoCheck_back },
	// KePhase0MapIo(0x80000000, 0x80000)
	{ "macio map", 0x5954, 0x81228108u, ProbeStubHalMapMacIo, ProbeStubHalMapMacIo_displaced, ProbeStubHalMapMacIo_back },
	// disables EE, copies the runtime "in emulator" flag, calls HalpInitMpic
	{ "mpic setup", 0x46F0, 0x7C0802A6u, ProbeStubHalMpicSetup, ProbeStubHalMpicSetup_displaced, ProbeStubHalMpicSetup_back },
	{ "HalpInitMpic", 0x3F74, 0x7C0802A6u, ProbeStubHalInitMpic, ProbeStubHalInitMpic_displaced, ProbeStubHalInitMpic_back },
	// first instruction after the 63-source loop
	{ "mpic loop done", 0x4234, 0x3D5B0004u, ProbeStubMpicLoopDone, ProbeStubMpicLoopDone_displaced, ProbeStubMpicLoopDone_back },
};

// HalpInitMpic, HalEnableSystemInterrupt and HalDisableSystemInterrupt spin
// until an MPIC source's Activity bit clears, before and after rewriting its
// vector/priority register, unless a flag the HAL copies from arcunin's
// "in emulator" runtime pointer is set. The enable spin runs with IRQL at 31,
// so a device holding its line asserted when its driver connects the interrupt
// never gets serviced and the spin never ends. Linux drives this MPIC with no
// Activity waits at all. The patch replaces the subfe that computes the copy
// (r10 = flag != 0) with li r10,1; the runtime pointer itself stays 0, so the
// HAL keeps its real-hardware IRQL table (with the emulator flag, sources 13
// and 14 also get the IRQLs of sources 20 and 21).
#define HAL_MPIC_NOWAIT_RVA  0x471Cu
#define HAL_MPIC_NOWAIT_WORD 0x7D4A4910u // subfe r10,r10,r9
#define HAL_MPIC_NOWAIT_LI   0x39400001u // li r10,1

// QEMU test builds can clear arcunin's "in emulator" flag so the HAL takes the
// same MPIC path as on real hardware, which exercises the wait-loop stubs.
#ifndef PROBE_FORCE_HW_PATH
#define PROBE_FORCE_HW_PATH 0
#endif

// ntkrnlmp.exe from the NT 4.0 PPC CD, which text-mode setup runs as ntoskrnl.exe.
// Real-mode points in KiSystemStartup (real0.s), as offsets from its entry,
// with the instruction each one displaces. Found in IDA.
#define NTKRNLMP_TIMESTAMP 0x32559C04u

typedef struct {
	const char* Name;
	ULONG Offset;
	ULONG Word;
	char* Stub;
	char* Displaced;
	char* Back;
} PROBE_REAL_POINT;

static const PROBE_REAL_POINT s_RealPoints[] = {
	// back from ki.real: running untranslated, still on the firmware's BATs
	{ "real mode", 0x008, 0x3900FFFCu, ProbeStubRealEntered, ProbeStubRealEntered_displaced, ProbeStubRealEntered_back },
	// trap handlers copied to physical 0, just before sdr1 is zeroed
	{ "traps copied", 0x100, 0x38600000u, ProbeStubTrapsCopied, ProbeStubTrapsCopied_displaced, ProbeStubTrapsCopied_back },
	// set_segment_registers: KSEG0 code copied and patched, PCR addresses set
	{ "segments", 0x348, 0xA14300A0u, ProbeStubSegments, ProbeStubSegments_displaced, ProbeStubSegments_back },
	// skip_bat_not_601: the kernel's own KSEG0 BAT0 is loaded
	{ "bats", 0x494, 0x39600001u, ProbeStubBatsLoaded, ProbeStubBatsLoaded_displaced, ProbeStubBatsLoaded_back },
	// ki.virtual: about to take the HPT lock, touch 256KB, tlbie/tlbsync, icbi
	{ "ki.virtual", 0x588, 0x7C0802A6u, ProbeStubKiVirtual, ProbeStubKiVirtual_displaced, ProbeStubKiVirtual_back },
	// go_virtual: releases the HPT lock, then rfi into virtual mode
	{ "go_virtual", 0x6B8, 0x39400000u, ProbeStubGoVirtual, ProbeStubGoVirtual_displaced, ProbeStubGoVirtual_back },
};

// 3x5 hex digits, rows top to bottom, bit 14 = top left
static const USHORT s_HexFont[16] = {
	0x7B6F, 0x2C97, 0x73E7, 0x73CF, 0x5BC9, 0x79CF, 0x79EF, 0x7249,
	0x7BEF, 0x7BCF, 0x7BED, 0x6BAE, 0x7927, 0x6B6E, 0x79E7, 0x79E4,
};

static ULONG Rd32(ULONG Va) { return *(volatile ULONG*)Va; }
static USHORT Rd16(ULONG Va) { return *(volatile USHORT*)Va; }

// Same mapping as main.c's PciPhysToVirt: the 0x8xxxxxxx PCI window sits behind
// DBAT2 at 0x6xxxxxxx (0x8xxxxxxx is RAM), anything else is mapped 1:1 on a DSI.
static ULONG ProbePciVirt(ULONG Phys) {
	if ((Phys & 0xF0000000u) == 0x80000000u) return (Phys & 0x0FFFFFFFu) | 0x60000000u;
	return Phys;
}

// Text next to the squares, as a second witness in case they don't show:
// written to setupldr's screen below the hex area (console rows are 16 px, from 1).
// One ArcConsoleWrite call, because printf hands the console the escape byte
// and its parameters separately and the cursor move gets lost.
static void ProbeSay(ULONG Row, const char* Text) {
	char Line[96];
	int Length = snprintf(Line, sizeof(Line), "\x9B%u;1H[probe] %s", Row, Text);
	if (Length > 0) ArcConsoleWrite((const BYTE*)Line, (size_t)Length);
}

static void ProbePaintSlotC(ULONG Slot) {
	ULONG Fb = ProbePciVirt(s_RuntimeFb.PointerArc);
	ULONG Stride = s_RuntimeFb.Stride;
	if (Fb == 0 || Stride == 0) return;
	ULONG Colour = s_SlotColors[Slot & 15];
	ULONG Row = Fb + PB_SLOT_Y * Stride + (PB_SLOT_X + Slot * PB_SLOT_PITCH) * 4;
	for (ULONG y = 0; y < PB_SLOT_SIZE; y++, Row += Stride) {
		for (ULONG x = 0; x < PB_SLOT_SIZE; x++) NativeWrite32((PVOID)(Row + x * 4), Colour);
	}
}

static ULONG s_CrcTable[256];
static bool s_CrcReady = false;
static bool s_RunActive = false;
static ULONG s_RunLba, s_RunCount, s_RunCrc;
static ULONG s_Runs = 0, s_RunSectors = 0;

static void CrcInit(void) {
	for (ULONG i = 0; i < 256; i++) {
		ULONG c = i;
		for (int k = 0; k < 8; k++) c = (c & 1) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
		s_CrcTable[i] = c;
	}
	s_CrcReady = true;
}

static ULONG CrcUpdate(ULONG Crc, const UCHAR* p, ULONG Length) {
	while (Length--) Crc = s_CrcTable[(Crc ^ *p++) & 0xFF] ^ (Crc >> 8);
	return Crc;
}

void ProbeCrcFlushRun(void) {
	if (!s_RunActive) return;
	UsbLogPrintf("R %u %u %08x\n", s_RunLba, s_RunCount, s_RunCrc ^ 0xFFFFFFFFu);
	s_RunActive = false;
	s_Runs++;
}

// Called for every successful read from the logging USB stick, so the host can
// recompute the same checksums from the image and spot silent corruption.
// Contiguous reads are merged into one run.
void ProbeCrcRead(const void* Dev, ULONG Lba, ULONG Count, const void* Buffer) {
	if (!UsbLogIsDevice(Dev)) return;
	if (!s_CrcReady) CrcInit();
	if (s_RunActive && Lba != s_RunLba + s_RunCount) ProbeCrcFlushRun();
	if (!s_RunActive) {
		s_RunActive = true;
		s_RunLba = Lba;
		s_RunCount = 0;
		s_RunCrc = 0xFFFFFFFFu;
	}
	s_RunCrc = CrcUpdate(s_RunCrc, Buffer, Count * 512);
	s_RunCount += Count;
	s_RunSectors += Count;
}

// Uni-North PCI config cycles, as Linux's macrisc_cfg_map_bus does them for the
// host bridge's own bus (devices 11-31 only).
static ULONG UniCfgSelect(ULONG Host, ULONG Dev, ULONG Off) {
	PVOID Addr = (PVOID)(Host + 0x800000);
	ULONG Sel = (1u << Dev) | (Off & 0xFC);
	for (int i = 0; i < 100; i++) {
		MmioWrite32L(Addr, Sel);
		if (MmioRead32L(Addr) == Sel) break;
	}
	return Host + 0xC00000 + (Off & 7);
}

static ULONG UniCfgRead(ULONG Host, ULONG Dev, ULONG Off) {
	return MmioRead32L((PVOID)UniCfgSelect(Host, Dev, Off));
}

static void UniCfgWrite(ULONG Host, ULONG Dev, ULONG Off, ULONG Value) {
	MmioWrite32L((PVOID)UniCfgSelect(Host, Dev, Off), Value);
}

// Copies with 32-bit loads through a cache-inhibited mapping (ProbePciVirt).
// Source and destination share their alignment mod 8,
// so the copy is exact in physical memory; the USB path then reverses each
// 8-byte group on its way to the stick, which the host script undoes.
static bool ProbeDumpRange(ULONG Phys, ULONG Length, ULONG Lba, PULONG Chunk) {
	for (ULONG Off = 0; Off < Length; Off += 0x10000) {
		ULONG This = (Length - Off) < 0x10000 ? (Length - Off) : 0x10000;
		volatile const ULONG* Src = (volatile const ULONG*)ProbePciVirt(Phys + Off);
		for (ULONG i = 0; i < This / 4; i++) Chunk[i] = Src[i];
		if (!UsbLogWriteSectors(Lba + Off / 512, Chunk, This / 512)) return false;
		printf("\r[probe] %08x: %u KB of %u KB ", Phys, (Off + This) / 1024, Length / 1024);
	}
	printf("\r\n");
	return true;
}

// Each dump writes its header before every risky step, so if one hangs the
// machine the next boot skips that dump instead of hanging the same way again.
static void ProbeDumpBootRom(PULONG Chunk) {
	static char Header[512];
	if (!UsbLogReadSector(PROBE_ROMDUMP_LBA, Header)) return;
	if (memcmp(Header, "ROMDUMP1", 8) == 0) {
		printf("[probe] boot ROM already on the stick\r\n");
		return;
	}
	memset(Header, 0, sizeof(Header));
	snprintf(Header, sizeof(Header), "ROMDUMP1\nstarted\n");
	if (!UsbLogWriteSectors(PROBE_ROMDUMP_LBA, Header, 1)) return;
	printf("[probe] dumping boot ROM to the stick\r\n");
	if (!ProbeDumpRange(0xFFF00000u, 0x100000, PROBE_BOOTROM_LBA, Chunk)) {
		printf("[probe] boot ROM dump failed\r\n");
		return;
	}
	memset(Header, 0, sizeof(Header));
	snprintf(Header, sizeof(Header), "ROMDUMP1\nboot phys=fff00000 len=00100000 lba=%u\nEND\n", PROBE_BOOTROM_LBA);
	UsbLogWriteSectors(PROBE_ROMDUMP_LBA, Header, 1);
}

// The Rage 128 hides its ROM until MPP_TB_CONFIG's top byte is 0x04 (Linux
// aty128fb: "Fix from ATI for problem with Rage128 hardware not leaving ROM
// enabled"). The register is at 0x1C0 in the MMIO aperture, BAR2 on the Rage 128.
#define R128_MPP_TB_CONFIG 0x1C0

static void ProbeDumpCardRom(PULONG Chunk) {
	static char Header[512];
	if (!UsbLogReadSector(PROBE_CARDHDR_LBA, Header)) return;
	if (memcmp(Header, "CARDROM2", 8) == 0) {
		printf("[probe] card ROM already on the stick\r\n");
		return;
	}
	memset(Header, 0, sizeof(Header));
	int Len = snprintf(Header, sizeof(Header), "CARDROM2\nstarted\n");
	if (!UsbLogWriteSectors(PROBE_CARDHDR_LBA, Header, 1)) return;
	printf("[probe] looking for the display card's ROM\r\n");

	static const ULONG Hosts[] = { 0xF0000000u, 0xF2000000u };
	bool Done = false;
	for (ULONG h = 0; h < sizeof(Hosts) / sizeof(Hosts[0]) && !Done; h++) {
		for (ULONG Dev = 11; Dev < 32 && !Done; Dev++) {
			ULONG Id = UniCfgRead(Hosts[h], Dev, 0);
			if (Id == 0xFFFFFFFFu || Id == 0) continue;
			ULONG Class = UniCfgRead(Hosts[h], Dev, 8) >> 24;
			Len += snprintf(Header + Len, sizeof(Header) - Len, "pci host=%08x dev=%u id=%08x class=%02x\n", Hosts[h], Dev, Id, Class);
			if (Class != 0x03) continue;
			Done = true;
			ULONG Regs = UniCfgRead(Hosts[h], Dev, 0x18);
			ULONG Bar = UniCfgRead(Hosts[h], Dev, 0x30);
			UniCfgWrite(Hosts[h], Dev, 0x30, 0xFFFFF800u);
			ULONG Mask = UniCfgRead(Hosts[h], Dev, 0x30) & 0xFFFFF800u;
			UniCfgWrite(Hosts[h], Dev, 0x30, Bar);
			ULONG Size = Mask != 0 ? (~Mask + 1) : 0;
			ULONG Base = Bar & 0xFFFFF800u;
			if (Size > 0x40000) Size = 0x40000;
			Len += snprintf(Header + Len, sizeof(Header) - Len, "card regs=%08x bar=%08x size=%08x lba=%u\n", Regs, Bar, Size, PROBE_ATIROM_LBA);
			if (Base == 0 || Size == 0) break;
			UsbLogWriteSectors(PROBE_CARDHDR_LBA, Header, 1);
			if ((Id & 0xFFFF) == 0x1002 && (Regs & 1) == 0 && (Regs & ~0xFu) != 0) {
				PVOID Mpp = (PVOID)ProbePciVirt((Regs & ~0xFu) + R128_MPP_TB_CONFIG);
				ULONG Before = MmioRead32L(Mpp);
				MmioWrite32L(Mpp, (Before & 0x00FFFFFFu) | 0x04000000u);
				Len += snprintf(Header + Len, sizeof(Header) - Len, "mpp_tb_config %08x -> %08x\n", Before, MmioRead32L(Mpp));
			}
			UniCfgWrite(Hosts[h], Dev, 0x30, Base | 1);
			PVOID Rom = (PVOID)ProbePciVirt(Base);
			Len += snprintf(Header + Len, sizeof(Header) - Len, "rom starts %02x %02x %02x %02x\n",
				MmioRead8(Rom), MmioRead8((PUCHAR)Rom + 1), MmioRead8((PUCHAR)Rom + 2), MmioRead8((PUCHAR)Rom + 3));
			printf("[probe] dumping card ROM %08x (%u KB)\r\n", Base, Size / 1024);
			bool Ok = ProbeDumpRange(Base, Size, PROBE_ATIROM_LBA, Chunk);
			UniCfgWrite(Hosts[h], Dev, 0x30, Bar);
			Len += snprintf(Header + Len, sizeof(Header) - Len, "card dump %s\n", Ok ? "ok" : "failed");
		}
	}
	snprintf(Header + Len, sizeof(Header) - Len, "END\n");
	if (UsbLogWriteSectors(PROBE_CARDHDR_LBA, Header, 1)) printf("[probe] card ROM step done\r\n");
}

void ProbeDumpRoms(void) {
	PVOID ChunkRaw = malloc(0x10000 + 8);
	if (ChunkRaw == NULL) return;
	// 8-byte aligned like the ROM, see ProbeDumpRange
	PULONG Chunk = (PULONG)(((ULONG)ChunkRaw + 7) & ~7u);
	ProbeDumpBootRom(Chunk);
	ProbeDumpCardRom(Chunk);
	free(ChunkRaw);
}

typedef struct {
	ULONG Base;
	ULONG Size;
} PROBE_IMAGE;

static ULONG ProbeOptHeader(const PROBE_IMAGE* Img) {
	return Img->Base + Rd32(Img->Base + 0x3C) + 24;
}

// Returns the VA of the export's function descriptor (code address, TOC).
static ULONG ProbeExportDesc(const PROBE_IMAGE* Img, const char* Name) {
	ULONG ExportRva = Rd32(ProbeOptHeader(Img) + 96);
	if (ExportRva == 0 || ExportRva + 40 > Img->Size) return 0;
	ULONG Dir = Img->Base + ExportRva;
	ULONG Count = Rd32(Dir + 24);
	ULONG Funcs = Rd32(Dir + 28), Names = Rd32(Dir + 32), Ords = Rd32(Dir + 36);
	if (Funcs >= Img->Size || Names >= Img->Size || Ords >= Img->Size || Count > 4096) return 0;
	for (ULONG i = 0; i < Count; i++) {
		ULONG NameRva = Rd32(Img->Base + Names + i * 4);
		if (NameRva >= Img->Size || strcmp((const char*)(Img->Base + NameRva), Name) != 0) continue;
		ULONG FuncRva = Rd32(Img->Base + Funcs + Rd16(Img->Base + Ords + i * 2) * 4);
		return FuncRva < Img->Size ? Img->Base + FuncRva : 0;
	}
	return 0;
}

static ULONG ProbeDescCode(const PROBE_IMAGE* Img, ULONG Desc) {
	if (Desc == 0) return 0;
	ULONG Code = Rd32(Desc);
	return (Code >= Img->Base && Code < Img->Base + Img->Size) ? Code : 0;
}

// Finds a loaded (relocated) PE image by its export directory name. A raw copy
// of the file elsewhere in memory fails the relocated-descriptor check.
static bool ProbeFindImage(const char* ExportName, const char* CheckExport, PROBE_IMAGE* Out) {
	for (ULONG Va = 0x80008000u; Va < PROBE_SCAN_END; Va += 0x1000) {
		if (Rd16(Va) != 0x5A4D) continue;
		ULONG Pe = Rd32(Va + 0x3C);
		if (Pe < 0x40 || Pe > 0x800 || (Pe & 3) != 0) continue;
		if (Rd32(Va + Pe) != 0x00004550u || Rd16(Va + Pe + 4) != 0x01F0) continue;
		ULONG Opt = Va + Pe + 24;
		if (Rd16(Opt) != 0x010B || Rd32(Opt + 92) < 1) continue;
		PROBE_IMAGE Img = { Va, Rd32(Opt + 56) };
		if (Img.Size < 0x1000 || Img.Size > 0x1000000) continue;
		ULONG ExportRva = Rd32(Opt + 96);
		if (ExportRva == 0 || ExportRva + 40 > Img.Size) continue;
		ULONG NameRva = Rd32(Va + ExportRva + 12);
		if (NameRva == 0 || NameRva >= Img.Size || strcmp((const char*)(Va + NameRva), ExportName) != 0) continue;
		if (ProbeDescCode(&Img, ProbeExportDesc(&Img, CheckExport)) == 0) continue;
		*Out = Img;
		return true;
	}
	return false;
}

static ULONG MakeBranch(ULONG From, ULONG To) {
	LONG Delta = (LONG)(To - From);
	if (Delta < -0x2000000 || Delta >= 0x2000000) return 0;
	return 0x48000000u | ((ULONG)Delta & 0x03FFFFFCu);
}

// Expected == 0 accepts any first instruction that is safe to run from the
// stub, i.e. anything but a branch (b, bc, bclr/bcctr are opcodes 18, 16, 19).
static bool ProbeHook(const char* Name, ULONG Target, ULONG Expected, char* Stub, char* Displaced, char* Back) {
	if (Target == 0) {
		UsbLogPrintf("HOOK %s not found\n", Name);
		return false;
	}
	ULONG Original = Rd32(Target);
	ULONG Opcode = Original >> 26;
	bool Ok = (Expected != 0) ? (Original == Expected) : (Opcode != 16 && Opcode != 18 && Opcode != 19);
	if (!Ok) {
		UsbLogPrintf("HOOK %s @%08x word %08x expected %08x\n", Name, Target, Original, Expected);
		return false;
	}
	ULONG BackVa = PB_VA + PB_OFF(Back);
	ULONG BranchBack = MakeBranch(BackVa, Target + 4);
	ULONG BranchHook = MakeBranch(Target, PB_VA + PB_OFF(Stub));
	if (BranchBack == 0 || BranchHook == 0) {
		UsbLogPrintf("HOOK %s @%08x out of branch range\n", Name, Target);
		return false;
	}
	PB_WORD(PB_OFF(Displaced)) = Original;
	PB_WORD(PB_OFF(Back)) = BranchBack;
	sync_before_exec((PVOID)(PB_VA + PB_OFF(Displaced)), 8);
	*(volatile ULONG*)Target = BranchHook;
	sync_before_exec((PVOID)Target, 4);
	UsbLogPrintf("HOOK %s @%08x ok\n", Name, Target);
	return true;
}

static void ProbeLogBats(void) {
	UsbLogPrintf("IBAT %08x %08x %08x %08x %08x %08x %08x %08x\n",
		mfspr(528), mfspr(529), mfspr(530), mfspr(531), mfspr(532), mfspr(533), mfspr(534), mfspr(535));
	UsbLogPrintf("DBAT %08x %08x %08x %08x %08x %08x %08x %08x\n",
		mfspr(536), mfspr(537), mfspr(538), mfspr(539), mfspr(540), mfspr(541), mfspr(542), mfspr(543));
}

extern ULONG s_MacIoStart;

// KeyLargo's OpenPIC where the HAL finds it, Mac-IO + 0x40000, little-endian.
static ULONG MpicRead(ULONG Offset) {
	return MmioRead32L((PVOID)ProbePciVirt(s_MacIoStart + 0x40000 + Offset));
}

// Counts sources with the Activity bit set, which the HAL's MPIC init waits on
// forever. With Log, also logs every source that is busy or unmasked.
static ULONG ProbeCheckMpic(const char* When, bool Log) {
	if (Log) {
		UsbLogPrintf("MPIC %s gcr0=%08x frr0=%08x vid=%08x ctpr=%08x\n", When,
			MpicRead(0x1020), MpicRead(0x1000), MpicRead(0x1080), MpicRead(0x20080));
	}
	ULONG Busy = 0;
	for (ULONG i = 0; i < 64; i++) {
		ULONG Vpr = MpicRead(0x10000 + i * 32);
		if (Vpr & 0x40000000u) Busy++;
		if (Log && (Vpr & 0xC0000000u) != 0x80000000u) {
			UsbLogPrintf("MPIC src %u vpr=%08x dest=%08x\n", i, Vpr, MpicRead(0x10010 + i * 32));
		}
	}
	return Busy;
}

static void MpicWrite(ULONG Offset, ULONG Value) {
	MmioWrite32L((PVOID)ProbePciVirt(s_MacIoStart + 0x40000 + Offset), Value);
}

// Does to each idle source what the HAL's MPIC init is about to do (vector i,
// priority 0, level, unmasked) and records the ones whose Activity bit then
// sets: an input some device is holding asserted. The HAL spins on those
// forever. Each source is masked again (which drops a level request) and its
// old setting put back. Fills Sources with up to MaxSources numbers.
static ULONG ProbePreflightMpic(PULONG Sources, ULONG MaxSources) {
	ULONG Count = 0;
	for (ULONG i = 0; i < 64; i++) {
		ULONG Reg = 0x10000 + i * 32;
		ULONG Old = MpicRead(Reg);
		bool Asserted = (Old & 0x40000000u) != 0;
		if (!Asserted) {
			MpicWrite(Reg, 0x00400000u | i);
			udelay(20);
			Asserted = (MpicRead(Reg) & 0x40000000u) != 0;
			MpicWrite(Reg, 0x80400000u | i);
			udelay(20);
			MpicWrite(Reg, Old);
		}
		if (!Asserted) continue;
		if (Count < MaxSources) Sources[Count] = i;
		Count++;
	}
	return Count;
}

static void ProbeLogPreflight(const char* When, PULONG Sources, ULONG Count, ULONG MaxSources) {
	UsbLogPrintf("MPIC preflight %s: %u asserted", When, Count);
	for (ULONG i = 0; i < Count && i < MaxSources; i++) UsbLogPrintf(" %u", Sources[i]);
	UsbLogPrintf("\n");
}

static void ProbeReportIde(int Channel, int Unit, unsigned char Status) {
	UsbLogPrintf("IDE ack ch=%d u=%d status=%02x\n", Channel, Unit, Status);
}

static bool ProbeInList(ULONG Va) {
	return Va >= 0x80000000u && Va < 0x90000000u;
}

// Runs at KiSystemStartup's first instruction, still under the firmware's
// BATs and with USB alive, called from ProbeStubKernelEntry.
static void ProbeKernelEntry(ULONG Lpb) {
	ProbePaintSlotC(2);
	UsbLogPrintf("KENTRY lpb=%08x msr=%08x hid0=%08x l2cr=%08x sdr1=%08x\n", Lpb, mfmsr(), mfhid0(), mfspr(1017), mfspr(25));
	ProbeLogBats();
	if (ProbeInList(Lpb)) {
		for (ULONG Off = 0; Off < 0xC0; Off += 0x20) {
			UsbLogPrintf("LPB+%02x %08x %08x %08x %08x %08x %08x %08x %08x\n", Off,
				Rd32(Lpb + Off), Rd32(Lpb + Off + 4), Rd32(Lpb + Off + 8), Rd32(Lpb + Off + 12),
				Rd32(Lpb + Off + 16), Rd32(Lpb + Off + 20), Rd32(Lpb + Off + 24), Rd32(Lpb + Off + 28));
		}
		// MEMORY_ALLOCATION_DESCRIPTOR: links, type, base page, page count
		ULONG Head = Lpb + 8;
		ULONG Entry = Rd32(Head);
		for (int i = 0; i < 128 && Entry != Head && ProbeInList(Entry); i++, Entry = Rd32(Entry)) {
			UsbLogPrintf("MD %u %08x %08x\n", Rd32(Entry + 8), Rd32(Entry + 12), Rd32(Entry + 16));
		}
		// LDR_DATA_TABLE_ENTRY: DllBase +24, SizeOfImage +32, BaseDllName +44
		Head = Lpb;
		Entry = Rd32(Head);
		for (int i = 0; i < 256 && Entry != Head && ProbeInList(Entry); i++, Entry = Rd32(Entry)) {
			char Name[32];
			ULONG NameLength = Rd16(Entry + 44) / 2;
			ULONG NameBuffer = Rd32(Entry + 48);
			if (NameLength >= sizeof(Name)) NameLength = sizeof(Name) - 1;
			if (!ProbeInList(NameBuffer)) NameLength = 0;
			for (ULONG c = 0; c < NameLength; c++) Name[c] = (char)Rd16(NameBuffer + c * 2);
			Name[NameLength] = 0;
			UsbLogPrintf("IMG %08x %08x %08x %s\n", Rd32(Entry + 24), Rd32(Entry + 32), Rd32(Entry + 28), Name);
		}
	}
	ULONG Sources[8];
	ProbeCheckMpic("at kernel entry", true);
	ULONG AtEntry = ProbePreflightMpic(Sources, 8);
	ProbeLogPreflight("at kernel entry", Sources, AtEntry, 8);
	ob_ide_ack_interrupts(ProbeReportIde);
	ULONG AfterIde = ProbePreflightMpic(Sources, 8);
	ProbeLogPreflight("after IDE ack", Sources, AfterIde, 8);
	UsbLogPrintf("KENTRY done, stopping USB\n");
	UsbLogFlush();
	ProbePaintSlotC(3);
	ProbeSay(26, "kernel reached, log saved");
	UsbStopAllControllers();
	ULONG AfterUsb = ProbePreflightMpic(Sources, 8);
	ProbePaintSlotC(4);
	ProbeSay(27, "USB stopped");
	// Shown on screen too: the log is already closed by now, and this row is
	// below what the HAL's clear reaches on the G4.
	char Summary[80];
	int Length = snprintf(Summary, sizeof(Summary), "irq lines held: %u, %u after IDE, %u after USB:",
		AtEntry, AfterIde, AfterUsb);
	for (ULONG i = 0; i < AfterUsb && i < 8 && Length > 0 && Length < (int)sizeof(Summary) - 4; i++) {
		Length += snprintf(Summary + Length, sizeof(Summary) - Length, " %u", Sources[i]);
	}
	ProbeSay(29, Summary);

	// Same cache handling the earlier test boots ended with: push L1 and the
	// 1MB L2 out by reading 2MB, then flash-invalidate the I-cache.
	volatile const UCHAR* p = (volatile const UCHAR*)0x80000000u;
	UCHAR Sink = 0;
	for (ULONG Off = 0; Off < 0x200000; Off += 32) Sink ^= p[Off];
	(void)Sink;
	__asm__ __volatile__("sync");
	ULONG Hid0 = mfhid0();
	__asm__ __volatile__("isync");
	mthid0(Hid0 | 0x0800u);
	__asm__ __volatile__("isync");
	ProbePaintSlotC(5);
	ProbeSay(28, "caches flushed, starting the kernel");
}

static void ProbeInstallVectors(void) {
	static const USHORT Vectors[] = {
		0x200, 0x400, 0x500, 0x600, 0x700, 0x800, 0x900, 0xA00, 0xB00, 0xC00, 0xD00, 0xE00, 0xF00, 0xF20,
		0x1300, 0x1400, 0x1600, 0x1700,
	};
	ULONG Entry = PB_PHYS + PB_OFF(ProbeExcEntry);
	for (ULONG i = 0; i < sizeof(Vectors) / sizeof(Vectors[0]); i++) {
		ULONG Vector = Vectors[i];
		*(volatile ULONG*)(0x80000000u + Vector) = 0x38600000u | Vector; // li r3, Vector
		*(volatile ULONG*)(0x80000000u + Vector + 4) = MakeBranch(Vector + 4, Entry);
		sync_before_exec((PVOID)(0x80000000u + Vector), 8);
	}
}

static bool s_KernelEntryHooked = false;

static bool ProbeInstall(void) {
	ULONG FbPhys = s_RuntimeFb.PointerArc;
	ULONG Stride = s_RuntimeFb.Stride;
	ULONG BlobLength = (ULONG)ProbeBlobEnd - (ULONG)ProbeBlobStart;
	if (FbPhys == 0 || Stride == 0 || BlobLength > 0x2000) {
		UsbLogPrintf("PROBE no fb or blob too big (%x)\n", BlobLength);
		return false;
	}
	memcpy((PVOID)PB_VA, ProbeBlobStart, BlobLength);
	PB_WORD(PB_BATU) = 0xE0000000u | 0x1FFCu | 2u;
	PB_WORD(PB_BATL) = (FbPhys & 0xF0000000u) | 0x28u | 2u;
	PB_WORD(PB_FB) = 0xE0000000u | (FbPhys & 0x0FFFFFFFu);
	PB_WORD(PB_STRIDE) = Stride;
	PB_WORD(PB_KENTRY_FN) = (ULONG)ProbeKernelEntry;
	for (ULONG i = 0; i < 32; i++) PB_WORD(PB_COLORS + i * 4) = s_SlotColors[i];
	for (ULONG i = 0; i < 16; i++) *(volatile USHORT*)(PB_VA + PB_FONT + i * 2) = s_HexFont[i];
	for (ULONG k = 0; k < 15; k++) {
		ULONG FontX = k % 3, FontY = k / 3;
		PB_WORD(PB_PIXOFF + (14 - k) * 4) = FontX * 16 + FontY * 4 * Stride;
	}
	PB_WORD(PB_HOLD) = PROBE_HOLD_SLOT;
	PB_WORD(PB_MAGIC) = PB_MAGIC_VALUE;
	sync_before_exec((PVOID)PB_VA, BlobLength);
	UsbLogPrintf("PROBE blob %x bytes at %08x, fb va %08x\n", BlobLength, PB_VA, PB_WORD(PB_FB));

	PROBE_IMAGE Kernel = { 0 }, Hal = { 0 };
	bool HaveKernel = ProbeFindImage("ntoskrnl.exe", "KeBugCheckEx", &Kernel);
	bool HaveHal = ProbeFindImage("HAL.dll", "HalInitSystem", &Hal);
	// Text-mode setup runs ntkrnlmp.exe under the name ntoskrnl.exe; the timestamp says which.
	UsbLogPrintf("PROBE kernel %08x+%x ts %08x hal %08x+%x ts %08x\n",
		Kernel.Base, Kernel.Size, HaveKernel ? Rd32(ProbeOptHeader(&Kernel) - 16) : 0,
		Hal.Base, Hal.Size, HaveHal ? Rd32(ProbeOptHeader(&Hal) - 16) : 0);

	if (HaveKernel) {
		ULONG EntryDesc = Kernel.Base + Rd32(ProbeOptHeader(&Kernel) + 16);
		ULONG Entry = ProbeDescCode(&Kernel, EntryDesc);
		s_KernelEntryHooked = ProbeHook("KiSystemStartup", Entry, 0,
			ProbeStubKernelEntry, ProbeStubKernelEntry_displaced, ProbeStubKernelEntry_back);
		if (Entry != 0 && Rd32(ProbeOptHeader(&Kernel) - 16) == NTKRNLMP_TIMESTAMP) {
			for (ULONG i = 0; i < sizeof(s_RealPoints) / sizeof(s_RealPoints[0]); i++) {
				const PROBE_REAL_POINT* p = &s_RealPoints[i];
				ProbeHook(p->Name, Entry + p->Offset, p->Word, p->Stub, p->Displaced, p->Back);
			}
		}
		ProbeHook("KeBugCheckEx", ProbeDescCode(&Kernel, ProbeExportDesc(&Kernel, "KeBugCheckEx")), 0,
			ProbeStubBugCheck, ProbeStubBugCheck_displaced, ProbeStubBugCheck_back);
		ProbeHook("KePhase0MapIo", ProbeDescCode(&Kernel, ProbeExportDesc(&Kernel, "KePhase0MapIo")), 0,
			ProbeStubKePhase0MapIo, ProbeStubKePhase0MapIo_displaced, ProbeStubKePhase0MapIo_back);
	}
	if (HaveHal) {
		ProbeHook("HalInitializeProcessor", ProbeDescCode(&Hal, ProbeExportDesc(&Hal, "HalInitializeProcessor")), 0,
			ProbeStubHalInitProcessor, ProbeStubHalInitProcessor_displaced, ProbeStubHalInitProcessor_back);
		ProbeHook("HalSweepDcache", ProbeDescCode(&Hal, ProbeExportDesc(&Hal, "HalSweepDcache")), 0,
			ProbeStubHalSweepDcache, ProbeStubHalSweepDcache_displaced, ProbeStubHalSweepDcache_back);
		ProbeHook("HalInitSystem", ProbeDescCode(&Hal, ProbeExportDesc(&Hal, "HalInitSystem")), 0,
			ProbeStubHalInitSystem, ProbeStubHalInitSystem_displaced, ProbeStubHalInitSystem_back);
		for (ULONG i = 0; i < sizeof(s_HalPoints) / sizeof(s_HalPoints[0]); i++) {
			const PROBE_HAL_POINT* p = &s_HalPoints[i];
			ProbeHook(p->Name, Hal.Base + p->Rva, p->Word, p->Stub, p->Displaced, p->Back);
		}
		ProbeHook("HalEnableSystemInterrupt", ProbeDescCode(&Hal, ProbeExportDesc(&Hal, "HalEnableSystemInterrupt")), 0,
			ProbeStubHalEnableInterrupt, ProbeStubHalEnableInterrupt_displaced, ProbeStubHalEnableInterrupt_back);
		ULONG NoWait = Hal.Base + HAL_MPIC_NOWAIT_RVA;
		if (Rd32(NoWait) == HAL_MPIC_NOWAIT_WORD) {
			*(volatile ULONG*)NoWait = HAL_MPIC_NOWAIT_LI;
			sync_before_exec((PVOID)NoWait, 4);
			UsbLogPrintf("HALFIX mpic activity waits off @%08x\n", NoWait);
		} else {
			UsbLogPrintf("HALFIX mpic @%08x word %08x, left alone\n", NoWait, Rd32(NoWait));
		}
	}
	if (PROBE_FORCE_HW_PATH) s_RuntimePointers[RUNTIME_IN_EMULATOR].v = 0;
	ProbeInstallVectors();
	return true;
}

// setupldr's BlSetupForNt reads DCACHEMODE shortly before jumping to the kernel,
// after every image is loaded and relocated.
void ProbeOnDcacheMode(void) {
	static bool s_Done = false;
	if (s_Done) return;
	s_Done = true;
	ProbePaintSlotC(0);
	ProbeCrcFlushRun();
	UsbLogPrintf("PROBE %u read runs, %u sectors\n", s_Runs, s_RunSectors);
	ProbeLogBats();
	bool Installed = ProbeInstall();
	if (Installed) ProbePaintSlotC(1);
	ProbeSay(25, Installed ? "loader done, hooks installed" : "loader done, hooks FAILED");
	UsbLogFlush();
	// Without the kernel entry hook nothing else stops USB before NT starts.
	if (!s_KernelEntryHooked) UsbStopAllControllers();
}

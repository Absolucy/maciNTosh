// ATI Rage 128 / Rage 128 Pro VideoPort miniport driver for PowerPC Mac99 NT4.
#define DEVL 1
#include <ntddk.h>
#include <miniport.h>
#include <ntstatus.h>
#include <devioctl.h>
#include <ntddvdeo.h>
#define VIDEOPORT_API __declspec(dllimport)
#define _NTOSDEF_ 1
#include <video.h>
#include <winerror.h>
#include "r128_regs.h"

#define R128_MMIO_SIZE      0x4000u
#define R128_MAX_VRAM_MAP   0x01000000u // 16 MB

// Standard VESA modes exposed to NT4 Display Properties (16bpp RGB565 & 32bpp XRGB8888).
typedef struct _R128_TIMING {
    ULONG Width;
    ULONG Height;
    ULONG RefreshHz;
    ULONG PixelClock10k; // Pixel clock in 10 kHz units (e.g. 6500 = 65.00 MHz)
    ULONG HTotal;
    ULONG HSyncStart;
    ULONG HSyncWidth;
    BOOLEAN HSyncNeg;
    ULONG VTotal;
    ULONG VSyncStart;
    ULONG VSyncWidth;
    BOOLEAN VSyncNeg;
} R128_TIMING, *PR128_TIMING;

static const R128_TIMING s_Timings[] = {
    // 640x480 @ 60 Hz (25.175 MHz)
    { 640,  480,  60,  2518,  800,  656,  96, TRUE,   525,  490, 2, TRUE  },
    // 640x480 @ 75 Hz (31.500 MHz)
    { 640,  480,  75,  3150,  840,  656,  64, TRUE,   500,  481, 3, TRUE  },
    // 800x600 @ 60 Hz (40.000 MHz)
    { 800,  600,  60,  4000, 1056,  840, 128, FALSE,  628,  601, 4, FALSE },
    // 800x600 @ 75 Hz (49.500 MHz)
    { 800,  600,  75,  4950, 1056,  816,  80, FALSE,  625,  601, 3, FALSE },
    // 1024x768 @ 60 Hz (65.000 MHz) - native on most 15" LCDs/CRTs
    { 1024, 768,  60,  6500, 1344, 1048, 136, TRUE,   806,  771, 6, TRUE  },
    // 1024x768 @ 75 Hz (78.750 MHz, 60.0 kHz H) - VESA 75 Hz & slot-loading iMac G3 CRT
    { 1024, 768,  75,  7875, 1312, 1040,  96, FALSE,  800,  769, 3, FALSE },
    // 1152x864 @ 75 Hz (108.000 MHz)
    { 1152, 864,  75, 10800, 1600, 1216, 128, FALSE,  900,  865, 3, FALSE },
    // 1280x960 @ 60 Hz (108.000 MHz)
    { 1280, 960,  60, 10800, 1800, 1376, 112, FALSE, 1000,  961, 3, FALSE },
    // 1280x1024 @ 60 Hz (108.000 MHz)
    { 1280, 1024, 60, 10800, 1688, 1328, 112, FALSE, 1066, 1025, 3, FALSE },
    // 1280x1024 @ 75 Hz (135.000 MHz)
    { 1280, 1024, 75, 13500, 1688, 1296, 144, FALSE, 1066, 1025, 3, FALSE },
    // 1600x1200 @ 60 Hz (162.000 MHz)
    { 1600, 1200, 60, 16200, 2160, 1664, 192, FALSE, 1250, 1201, 3, FALSE },
};

#define R128_NUM_TIMINGS (sizeof(s_Timings) / sizeof(s_Timings[0]))
#define R128_NUM_MODES   (R128_NUM_TIMINGS * 3u) // 32bpp, 16bpp, and 8bpp per resolution

typedef struct _R128_BOOT_STATE {
    BOOLEAN Valid;
    ULONG CrtcGenCntl;
    ULONG CrtcExtCntl;
    ULONG DacCntl;
    ULONG CrtcHTotalDisp;
    ULONG CrtcHSyncStrtWid;
    ULONG CrtcVTotalDisp;
    ULONG CrtcVSyncStrtWid;
    ULONG CrtcOffset;
    ULONG CrtcOffsetCntl;
    ULONG CrtcPitch;
    ULONG DdaConfig;
    ULONG DdaOnOff;
    ULONG ConfigCntl;
    ULONG SurfaceCntl;
    ULONG ClockCntlIndex;
    ULONG PpllCntl;
    ULONG PpllRefDiv;
    ULONG PpllDiv[4];
    ULONG HTotalCntl;
    ULONG VclkEcpCntl;
} R128_BOOT_STATE, *PR128_BOOT_STATE;

typedef struct _R128_DEVICE_EXT {
    USHORT VendorId;
    USHORT DeviceId;
    ULONG BusNumber;
    ULONG SlotNumber;
    PHYSICAL_ADDRESS VramPhys;
    PVOID VramBase;
    ULONG VramMappedLength;
    ULONG VramMapCount;
    ULONG VramApertureSize;
    ULONG VramSize;
    PHYSICAL_ADDRESS MmioPhys;
    PUCHAR MmioBase;
    BOOLEAN BusIsLittleEndian;
    BOOLEAN IsPro;
    BOOLEAN ModeWasSet;
    R128_BOOT_STATE BootState;
    ULONG RefClk10k;    // Crystal frequency in 10 kHz (2950 = 29.50 MHz on Mac99)
    ULONG XClk10k;      // Memory/engine clock in 10 kHz
    ULONG PllMin10k;
    ULONG PllMax10k;
    ULONG CurrentMode;
    ULONG NumModes;
    ULONG ModeTimingIdx[R128_NUM_MODES];
    VIDEO_MODE_INFORMATION Modes[R128_NUM_MODES];
} R128_DEVICE_EXT, *PR128_DEVICE_EXT;

static BOOLEAN s_FoundAdapter = FALSE;

static PVOID R128MapPhysical(PR128_DEVICE_EXT Ext, ULONG PhysAddr, ULONG Length) {
    PHYSICAL_ADDRESS busAddr, translated;
    ULONG addrSpace = 0;

    busAddr.QuadPart = (ULONGLONG)PhysAddr;
    if (!HalTranslateBusAddress(PCIBus, Ext->BusNumber, busAddr, &addrSpace, &translated)) {
        translated = busAddr;
    }
    return MmMapIoSpace(translated, Length, MmNonCached);
}

static BOOLEAN R128DetectBusLittleEndian(VOID) {
    ULONG ibat3l;
    __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
    return (BOOLEAN)((ibat3l & 1u) == 0);
}

static ULONG R128Read32(PR128_DEVICE_EXT Ext, ULONG Offset) {
    ULONG addr = (ULONG)Ext->MmioBase + Offset;
    ULONG val;
    if (Ext->BusIsLittleEndian) {
        __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
        return val;
    }
    addr ^= 4u;
    __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(val) : "r"(addr) : "memory");
    return val;
}

static VOID R128Write32(PR128_DEVICE_EXT Ext, ULONG Offset, ULONG Value) {
    ULONG addr = (ULONG)Ext->MmioBase + Offset;
    if (Ext->BusIsLittleEndian) {
        __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
        return;
    }
    addr ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Value), "r"(addr) : "memory");
}

static ULONG R128ReadPll(PR128_DEVICE_EXT Ext, UCHAR Index) {
    ULONG idx = R128Read32(Ext, R128_CLOCK_CNTL_INDEX);
    idx = (idx & ~0xBFu) | (ULONG)(Index & 0x3Fu);
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, idx);
    return R128Read32(Ext, R128_CLOCK_CNTL_DATA);
}

static VOID R128WritePll(PR128_DEVICE_EXT Ext, UCHAR Index, ULONG Value) {
    ULONG idx = R128Read32(Ext, R128_CLOCK_CNTL_INDEX);
    idx = (idx & ~0x3Fu) | (ULONG)(Index & 0x3Fu) | R128_PLL_WR_EN;
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, idx);
    R128Write32(Ext, R128_CLOCK_CNTL_DATA, Value);
}

static VOID R128PllWaitUpdate(PR128_DEVICE_EXT Ext) {
    ULONG timeout;
    for (timeout = 0; timeout < 1000u; timeout++) {
        if ((R128ReadPll(Ext, R128_PLL_PPLL_REF_DIV) & R128_PPLL_ATOMIC_UPDATE_R) == 0) {
            return;
        }
        VideoPortStallExecution(10);
    }
}

static VOID R128PllLatchUpdate(PR128_DEVICE_EXT Ext) {
    ULONG refDiv;
    R128PllWaitUpdate(Ext);
    refDiv = R128ReadPll(Ext, R128_PLL_PPLL_REF_DIV);
    R128WritePll(Ext, R128_PLL_PPLL_REF_DIV, refDiv | R128_PPLL_ATOMIC_UPDATE_R);
}

static BOOLEAN R128IsSupportedDeviceId(USHORT DeviceId, BOOLEAN *IsProOut) {
    BOOLEAN isPro = FALSE;
    switch (DeviceId) {
    // Rage 128 Pro (Sawtooth G4 AGP = 0x5046, iMac G3 2000/2001, Cube, etc.)
    case 0x5041: case 0x5042: case 0x5043: case 0x5044:
    case 0x5045: case 0x5046: case 0x5047: case 0x5048:
    case 0x5049: case 0x504A: case 0x504B: case 0x504C:
    case 0x504D: case 0x504E: case 0x504F: case 0x5050:
    case 0x5051: case 0x5052: case 0x5053: case 0x5054:
    case 0x5055: case 0x5056: case 0x5057: case 0x5058:
    case 0x5446: case 0x544C: case 0x5452: case 0x5453:
    case 0x5454: case 0x5455:
        isPro = TRUE;
        break;
    // Rage 128 GL / VR (1999 slot-loading iMac G3, B&W G3)
    case 0x5245: case 0x5246: case 0x5247: case 0x524B: case 0x524C:
    case 0x5345: case 0x5346: case 0x5347: case 0x5348:
    case 0x534B: case 0x534C: case 0x534D: case 0x534E:
    // Rage 128 Mobility M3 / M4 (PowerBook G3 Pismo, iBook)
    case 0x4C45: case 0x4C46: case 0x4D46: case 0x4D4C:
        isPro = FALSE;
        break;
    default:
        return FALSE;
    }
    if (IsProOut != NULL) {
        *IsProOut = isPro;
    }
    return TRUE;
}

static VOID R128ProbeClocks(PR128_DEVICE_EXT Ext) {
    static const ULONG kXclkPostDiv[8] = { 0, 1, 2, 4, 8, 3, 6, 12 };
    ULONG xmRefFb, xclkCntl, refDiv, xFbDiv, postDiv;

    // Apple PowerPC Rage 128 cards use a 29.50 MHz reference crystal.
    Ext->RefClk10k = 2950u;
    Ext->PllMin10k = 12500u;
    Ext->PllMax10k = 25000u;

    // Compute current XCLK from PLL registers programmed by Open Firmware.
    xmRefFb = R128ReadPll(Ext, R128_PLL_X_MPLL_REF_FB_DIV);
    xclkCntl = R128ReadPll(Ext, R128_PLL_XCLK_CNTL) & 0x07u;
    refDiv = xmRefFb & 0xFFu;
    xFbDiv = (xmRefFb >> 8) & 0xFFu;
    postDiv = kXclkPostDiv[xclkCntl];
    if (refDiv != 0 && xFbDiv != 0 && postDiv != 0) {
        ULONG den = refDiv * postDiv;
        Ext->XClk10k = (Ext->RefClk10k * 2u * xFbDiv + den / 2u) / den;
    } else {
        Ext->XClk10k = 0;
    }
    // Sanity-clamp for emulators (QEMU ati-vga returns 0 for PLL regs) or bogus reads.
    if (Ext->XClk10k < 5000u || Ext->XClk10k > 25000u) {
        Ext->XClk10k = Ext->IsPro ? 12500u : 10000u;
    }
}

static VOID R128BuildModeTable(PR128_DEVICE_EXT Ext) {
    static const ULONG kBpps[3] = { 32u, 16u, 8u };
    ULONG t, idx = 0;

    for (t = 0; t < R128_NUM_TIMINGS; t++) {
        const R128_TIMING *tm = &s_Timings[t];
        ULONG d;
        for (d = 0; d < 3u; d++) {
            ULONG bpp = kBpps[d];
            ULONG stride = tm->Width * (bpp / 8u);
            ULONG fbBytes = stride * tm->Height;
            PVIDEO_MODE_INFORMATION m;

            // Leave 64 KB offscreen headroom at the top of mapped VRAM (hardware cursor lives here).
            if (fbBytes + 0x10000u > Ext->VramApertureSize) {
                continue;
            }

            m = &Ext->Modes[idx];
            VideoPortZeroMemory(m, sizeof(*m));
            m->Length = sizeof(VIDEO_MODE_INFORMATION);
            m->ModeIndex = idx;
            m->VisScreenWidth = tm->Width;
            m->VisScreenHeight = tm->Height;
            m->ScreenStride = stride;
            m->NumberOfPlanes = 1;
            m->BitsPerPlane = bpp;
            m->Frequency = tm->RefreshHz;
            m->XMillimeter = 300;
            m->YMillimeter = 225;
            m->AttributeFlags = VIDEO_MODE_COLOR | VIDEO_MODE_GRAPHICS | VIDEO_MODE_NO_OFF_SCREEN;

            if (bpp == 32u) {
                m->NumberRedBits = 8;
                m->NumberGreenBits = 8;
                m->NumberBlueBits = 8;
                m->RedMask = 0x00FF0000u;
                m->GreenMask = 0x0000FF00u;
                m->BlueMask = 0x000000FFu;
            } else if (bpp == 16u) {
                m->NumberRedBits = 5;
                m->NumberGreenBits = 6;
                m->NumberBlueBits = 5;
                m->RedMask = 0x0000F800u;
                m->GreenMask = 0x000007E0u;
                m->BlueMask = 0x0000001Fu;
            } else {
                m->AttributeFlags |= VIDEO_MODE_PALETTE_DRIVEN | VIDEO_MODE_MANAGED_PALETTE;
                m->NumberRedBits = 8;
                m->NumberGreenBits = 8;
                m->NumberBlueBits = 8;
                m->RedMask = 0;
                m->GreenMask = 0;
                m->BlueMask = 0;
            }

            m->VideoMemoryBitmapWidth = tm->Width;
            m->VideoMemoryBitmapHeight = tm->Height;
            Ext->ModeTimingIdx[idx] = t;
            idx++;
        }
    }

    Ext->NumModes = idx;
    Ext->CurrentMode = 0;
}

static VOID R128ProgramPll(PR128_DEVICE_EXT Ext, ULONG PixelClock10k) {
    // Prefer power-of-two post-dividers first (same order as Linux aty128fb).
    static const struct { ULONG Div; ULONG Code; } kPostDivs[] = {
        { 1, 0 }, { 2, 1 }, { 4, 2 }, { 8, 3 }, { 3, 4 }, { 6, 6 }, { 12, 7 }
    };
    ULONG refDiv, fbDiv, postCode = 1;
    ULONG i, vco, ppllCntl, clkIdx, div3;

    // Preserve Open Firmware's PPLL_REF_DIV if valid, else 0x3B (59 -> exact 0.5 MHz steps on 29.5 MHz).
    refDiv = R128ReadPll(Ext, R128_PLL_PPLL_REF_DIV) & R128_PPLL_REF_DIV_MASK;
    if (refDiv < 2u || refDiv > 255u) {
        refDiv = 0x3Bu;
    }

    // Pick first post-divider that puts VCO inside [PllMin, PllMax].
    for (i = 0; i < sizeof(kPostDivs) / sizeof(kPostDivs[0]); i++) {
        vco = PixelClock10k * kPostDivs[i].Div;
        if (vco >= Ext->PllMin10k && vco <= Ext->PllMax10k) {
            postCode = kPostDivs[i].Code;
            break;
        }
    }
    if (i == sizeof(kPostDivs) / sizeof(kPostDivs[0])) {
        vco = PixelClock10k * 2u;
        postCode = 1u;
    }

    // Rage 128 PPLL: f_vco = (RefClk * fbDiv) / refDiv  =>  fbDiv = round(vco * refDiv / RefClk)
    fbDiv = (vco * refDiv + (Ext->RefClk10k / 2u)) / Ext->RefClk10k;
    if (fbDiv < 4u) fbDiv = 4u;
    if (fbDiv > R128_PPLL_FB3_DIV_MASK) fbDiv = R128_PPLL_FB3_DIV_MASK;

    // Select PPLL_DIV_3 in CLOCK_CNTL_INDEX.
    clkIdx = R128Read32(Ext, R128_CLOCK_CNTL_INDEX);
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, (clkIdx & ~R128_PPLL_DIV_SEL_MASK) | R128_PPLL_DIV_SEL_3);

    // Put PPLL in reset and enable atomic updates.
    ppllCntl = R128ReadPll(Ext, R128_PLL_PPLL_CNTL);
    ppllCntl |= R128_PPLL_RESET | R128_PPLL_ATOMIC_UPDATE_EN;
    ppllCntl &= ~R128_PPLL_SLEEP;
    R128WritePll(Ext, R128_PLL_PPLL_CNTL, ppllCntl);

    R128PllWaitUpdate(Ext);
    R128WritePll(Ext, R128_PLL_PPLL_REF_DIV, refDiv);
    R128PllLatchUpdate(Ext);

    div3 = R128ReadPll(Ext, R128_PLL_PPLL_DIV_3);
    div3 &= ~(R128_PPLL_FB3_DIV_MASK | R128_PPLL_POST3_DIV_MASK);
    div3 |= (fbDiv & R128_PPLL_FB3_DIV_MASK) | (postCode << R128_PPLL_POST3_DIV_SHIFT);
    R128PllWaitUpdate(Ext);
    R128WritePll(Ext, R128_PLL_PPLL_DIV_3, div3);
    R128PllLatchUpdate(Ext);

    R128PllWaitUpdate(Ext);
    R128WritePll(Ext, R128_PLL_HTOTAL_CNTL, 0);
    R128PllLatchUpdate(Ext);

    // Release PPLL reset, disable atomic updates, and select PPLLCLK.
    R128PllWaitUpdate(Ext);
    ppllCntl = R128ReadPll(Ext, R128_PLL_PPLL_CNTL);
    ppllCntl &= ~(R128_PPLL_RESET | R128_PPLL_SLEEP |
                  R128_PPLL_ATOMIC_UPDATE_EN | R128_PPLL_VGA_ATOMIC_UPDATE_EN);
    R128WritePll(Ext, R128_PLL_PPLL_CNTL, ppllCntl);
    R128WritePll(Ext, R128_PLL_VCLK_ECP_CNTL,
        (R128ReadPll(Ext, R128_PLL_VCLK_ECP_CNTL) & ~R128_VCLK_SRC_SEL_MASK) | R128_VCLK_SRC_SEL_PPLLCLK);
}

static VOID R128ProgramDda(PR128_DEVICE_EXT Ext, ULONG PixelClock10k, ULONG Bpp) {
    // Memory latency parameters indexed by MEM_CNTL[1:0] (SDR 128, SDR SGRAM, DDR SGRAM).
    static const struct { ULONG mb, trcd, trp, twr, cl, tr2w, rloop; } kMemCfg[4] = {
        { 4, 3, 3, 1, 3, 1, 16 }, // 0: 128-bit SDR SGRAM (1:1)
        { 4, 1, 2, 1, 2, 1, 16 }, // 1: 64-bit SDR SGRAM (2:1)
        { 4, 3, 3, 2, 3, 1, 16 }, // 2: 64-bit DDR SGRAM
        { 4, 1, 2, 1, 2, 1, 16 }, // 3: fallback
    };
    const ULONG fifoWidth = 128u;
    const ULONG fifoDepth = 32u;
    ULONG memType = R128Read32(Ext, R128_MEM_CNTL) & 0x03u;
    ULONG n = Ext->XClk10k * fifoWidth;
    ULONG d = PixelClock10k * Bpp;
    ULONG x, tmp, b, p, shift, ron, roff;

    if (d == 0) {
        return;
    }
    x = (n + d / 2u) / d;
    ron = 4u * kMemCfg[memType].mb +
          3u * ((kMemCfg[memType].trcd > 2u) ? (kMemCfg[memType].trcd - 2u) : 0u) +
          2u * kMemCfg[memType].trp +
          kMemCfg[memType].twr +
          kMemCfg[memType].cl +
          kMemCfg[memType].tr2w +
          x;

    b = 0;
    tmp = x;
    while (tmp != 0) {
        tmp >>= 1;
        b++;
    }
    p = b + 1u;
    if (p > 11u) p = 11u;
    shift = 11u - p;

    ron <<= shift;
    x = ((n << shift) + d / 2u) / d;
    if (x > 0x7FFu) x = 0x7FFu;
    roff = x * (fifoDepth - 4u);
    if (ron > 0xFFFFu) ron = 0xFFFFu;
    if (roff > 0xFFFFu) roff = 0xFFFFu;
    if (ron + kMemCfg[memType].rloop >= roff && roff > 32u) {
        ron = roff / 2u;
    }

    R128Write32(Ext, R128_DDA_CONFIG, (kMemCfg[memType].rloop << 20) | (p << 16) | (x & 0x7FFu));
    R128Write32(Ext, R128_DDA_ON_OFF, (ron << 16) | (roff & 0xFFFFu));
}

static VOID R128LoadGammaLut(PR128_DEVICE_EXT Ext, ULONG Bpp) {
    ULONG i;
    R128Write32(Ext, R128_PALETTE_INDEX, 0);
    for (i = 0; i < 256u; i++) {
        ULONG r = i, g = i, b = i;
        if (Bpp == 16u) {
            // Replicate top 5/6 bits into LSBs so RGB565 white (31,63,31) reaches 255,255,255.
            r = (i & 0xF8u) | (i >> 5);
            g = (i & 0xFCu) | (i >> 6);
            b = (i & 0xF8u) | (i >> 5);
        }
        R128Write32(Ext, R128_PALETTE_DATA, (r << 16) | (g << 8) | b);
    }
}

static VOID R128Init2DEngine(PR128_DEVICE_EXT Ext, ULONG PitchPixels) {
    ULONG i, clkIdx, mclkCntl, resetCntl;

    // Disable 3D scaler and flush pixel cache.
    R128Write32(Ext, R128_SCALE_3D_CNTL, 0);
    R128Write32(Ext, R128_PC_NGUI_CTLSTAT,
        R128Read32(Ext, R128_PC_NGUI_CTLSTAT) | R128_PC_FLUSH_ALL);
    for (i = 0; i < 10000u; i++) {
        if ((R128Read32(Ext, R128_PC_NGUI_CTLSTAT) & R128_PC_BUSY) == 0) {
            break;
        }
    }

    // Force GUI engine clocks on during soft-reset (required on real Rage 128 silicon).
    clkIdx = R128Read32(Ext, R128_CLOCK_CNTL_INDEX);
    mclkCntl = R128ReadPll(Ext, R128_PLL_MCLK_CNTL);
    R128WritePll(Ext, R128_PLL_MCLK_CNTL, mclkCntl | 0x00030000u);

    resetCntl = R128Read32(Ext, R128_GEN_RESET_CNTL);
    R128Write32(Ext, R128_GEN_RESET_CNTL, resetCntl | R128_SOFT_RESET_GUI);
    (VOID)R128Read32(Ext, R128_GEN_RESET_CNTL);
    R128Write32(Ext, R128_GEN_RESET_CNTL, resetCntl & ~R128_SOFT_RESET_GUI);
    (VOID)R128Read32(Ext, R128_GEN_RESET_CNTL);

    R128WritePll(Ext, R128_PLL_MCLK_CNTL, mclkCntl);
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, clkIdx);
    R128Write32(Ext, R128_GEN_RESET_CNTL, resetCntl);

    // Use PIO 2D mode (disable PM4 ring buffer if firmware left it enabled).
    R128Write32(Ext, R128_PM4_BUFFER_CNTL, 0);

    // Wait for FIFO slots.
    for (i = 0; i < 10000u; i++) {
        if ((R128Read32(Ext, R128_GUI_STAT) & R128_GUI_FIFOCNT_MASK) >= 16u) {
            break;
        }
    }

    R128Write32(Ext, R128_DEFAULT_OFFSET, 0);
    R128Write32(Ext, R128_DEFAULT_PITCH, PitchPixels >> 3);
    R128Write32(Ext, R128_AUX_SC_CNTL, 0);
    R128Write32(Ext, R128_DEFAULT_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
    R128Write32(Ext, R128_SC_TOP_LEFT, 0x00000000u);
    R128Write32(Ext, R128_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
    R128Write32(Ext, R128_DP_WRITE_MASK, 0xFFFFFFFFu);
    R128Write32(Ext, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
    // R128MmioWrite32 always delivers native LE 32-bit words, so disable hardware host-BE swapping.
    R128Write32(Ext, R128_DP_DATATYPE, R128Read32(Ext, R128_DP_DATATYPE) & ~R128_HOST_BIG_ENDIAN_EN);
}

static VOID R128SaveBootState(PR128_DEVICE_EXT Ext) {
    PR128_BOOT_STATE bs = &Ext->BootState;
    ULONG crtcGen;

    VideoPortZeroMemory(bs, sizeof(*bs));
    if (Ext->MmioBase == NULL) {
        return;
    }

    crtcGen = R128Read32(Ext, R128_CRTC_GEN_CNTL);
    if ((crtcGen & R128_CRTC_EN) == 0) {
        return;
    }

    bs->CrtcGenCntl = crtcGen;
    bs->CrtcExtCntl = R128Read32(Ext, R128_CRTC_EXT_CNTL);
    bs->DacCntl = R128Read32(Ext, R128_DAC_CNTL);
    bs->CrtcHTotalDisp = R128Read32(Ext, R128_CRTC_H_TOTAL_DISP);
    bs->CrtcHSyncStrtWid = R128Read32(Ext, R128_CRTC_H_SYNC_STRT_WID);
    bs->CrtcVTotalDisp = R128Read32(Ext, R128_CRTC_V_TOTAL_DISP);
    bs->CrtcVSyncStrtWid = R128Read32(Ext, R128_CRTC_V_SYNC_STRT_WID);
    bs->CrtcOffset = R128Read32(Ext, R128_CRTC_OFFSET);
    bs->CrtcOffsetCntl = R128Read32(Ext, R128_CRTC_OFFSET_CNTL);
    bs->CrtcPitch = R128Read32(Ext, R128_CRTC_PITCH);
    bs->DdaConfig = R128Read32(Ext, R128_DDA_CONFIG);
    bs->DdaOnOff = R128Read32(Ext, R128_DDA_ON_OFF);
    bs->ConfigCntl = R128Read32(Ext, R128_CONFIG_CNTL);
    bs->SurfaceCntl = R128Read32(Ext, R128_SURFACE_CNTL);

    bs->ClockCntlIndex = R128Read32(Ext, R128_CLOCK_CNTL_INDEX);
    bs->PpllCntl = R128ReadPll(Ext, R128_PLL_PPLL_CNTL);
    bs->PpllRefDiv = R128ReadPll(Ext, R128_PLL_PPLL_REF_DIV);
    bs->PpllDiv[0] = R128ReadPll(Ext, R128_PLL_PPLL_DIV_0);
    bs->PpllDiv[1] = R128ReadPll(Ext, R128_PLL_PPLL_DIV_1);
    bs->PpllDiv[2] = R128ReadPll(Ext, R128_PLL_PPLL_DIV_2);
    bs->PpllDiv[3] = R128ReadPll(Ext, R128_PLL_PPLL_DIV_3);
    bs->HTotalCntl = R128ReadPll(Ext, R128_PLL_HTOTAL_CNTL);
    bs->VclkEcpCntl = R128ReadPll(Ext, R128_PLL_VCLK_ECP_CNTL);
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, bs->ClockCntlIndex);

    bs->Valid = TRUE;
}

// Restore Open Firmware / arcunin boot display mode so HAL bugcheck screens render cleanly.
static VOID R128RestoreBootState(PR128_DEVICE_EXT Ext) {
    PR128_BOOT_STATE bs = &Ext->BootState;
    ULONG i, ppllCntl;

    if (Ext->MmioBase == NULL || !bs->Valid || !Ext->ModeWasSet) {
        return;
    }

    // Bounded wait for any in-flight 2D commands + pixel cache flush.
    for (i = 0; i < 4000u; i++) {
        if ((R128Read32(Ext, R128_GUI_STAT) & R128_GUI_ACTIVE) == 0) {
            break;
        }
    }
    R128Write32(Ext, R128_PC_NGUI_CTLSTAT,
        R128Read32(Ext, R128_PC_NGUI_CTLSTAT) | R128_PC_FLUSH_ALL);
    for (i = 0; i < 2000u; i++) {
        if ((R128Read32(Ext, R128_PC_NGUI_CTLSTAT) & R128_PC_BUSY) == 0) {
            break;
        }
    }

    // Blank CRTC and turn off hardware cursor while reprogramming timings and aperture swapping.
    R128Write32(Ext, R128_CRTC_EXT_CNTL, bs->CrtcExtCntl | R128_CRTC_DISPLAY_DIS);
    R128Write32(Ext, R128_CRTC_GEN_CNTL, bs->CrtcGenCntl & ~R128_CRTC_CUR_EN);
    R128Write32(Ext, R128_CRTC_H_TOTAL_DISP, bs->CrtcHTotalDisp);
    R128Write32(Ext, R128_CRTC_H_SYNC_STRT_WID, bs->CrtcHSyncStrtWid);
    R128Write32(Ext, R128_CRTC_V_TOTAL_DISP, bs->CrtcVTotalDisp);
    R128Write32(Ext, R128_CRTC_V_SYNC_STRT_WID, bs->CrtcVSyncStrtWid);
    R128Write32(Ext, R128_CRTC_PITCH, bs->CrtcPitch);
    R128Write32(Ext, R128_CRTC_OFFSET, bs->CrtcOffset);
    R128Write32(Ext, R128_CRTC_OFFSET_CNTL, bs->CrtcOffsetCntl);

    // Restore original PPLL state and divider selection.
    ppllCntl = bs->PpllCntl | R128_PPLL_RESET | R128_PPLL_ATOMIC_UPDATE_EN;
    ppllCntl &= ~R128_PPLL_SLEEP;
    R128WritePll(Ext, R128_PLL_PPLL_CNTL, ppllCntl);

    R128PllWaitUpdate(Ext);
    R128WritePll(Ext, R128_PLL_PPLL_REF_DIV, bs->PpllRefDiv & ~R128_PPLL_ATOMIC_UPDATE_R);
    R128PllLatchUpdate(Ext);

    for (i = 0; i < 4u; i++) {
        R128PllWaitUpdate(Ext);
        R128WritePll(Ext, (UCHAR)(R128_PLL_PPLL_DIV_0 + i), bs->PpllDiv[i]);
        R128PllLatchUpdate(Ext);
    }

    R128PllWaitUpdate(Ext);
    R128WritePll(Ext, R128_PLL_HTOTAL_CNTL, bs->HTotalCntl);
    R128PllLatchUpdate(Ext);

    R128PllWaitUpdate(Ext);
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, bs->ClockCntlIndex);
    R128WritePll(Ext, R128_PLL_PPLL_CNTL,
        bs->PpllCntl & ~(R128_PPLL_RESET | R128_PPLL_SLEEP |
                         R128_PPLL_ATOMIC_UPDATE_EN | R128_PPLL_VGA_ATOMIC_UPDATE_EN));
    R128WritePll(Ext, R128_PLL_VCLK_ECP_CNTL, bs->VclkEcpCntl);
    R128Write32(Ext, R128_CLOCK_CNTL_INDEX, bs->ClockCntlIndex);

    R128Write32(Ext, R128_DDA_CONFIG, bs->DdaConfig);
    R128Write32(Ext, R128_DDA_ON_OFF, bs->DdaOnOff);
    R128Write32(Ext, R128_CONFIG_CNTL, bs->ConfigCntl);
    R128Write32(Ext, R128_SURFACE_CNTL, bs->SurfaceCntl);
    R128Write32(Ext, R128_DAC_CNTL, bs->DacCntl);
    R128LoadGammaLut(Ext, 32u);
    R128Write32(Ext, R128_CRTC_EXT_CNTL, bs->CrtcExtCntl);

    Ext->ModeWasSet = FALSE;
}

static BOOLEAN R128ResetHw(
    PVOID HwDeviceExtension,
    ULONG Columns,
    ULONG Rows
    )
{
    (VOID)Columns;
    (VOID)Rows;
    R128RestoreBootState((PR128_DEVICE_EXT)HwDeviceExtension);
    return TRUE;
}

static VP_STATUS R128SetMode(PR128_DEVICE_EXT Ext, ULONG ModeIndex) {
    const R128_TIMING *tm;
    PVIDEO_MODE_INFORMATION mode;
    ULONG bpp, pixWidthBits;
    ULONG hTotalDisp, hSyncStrtWid, vTotalDisp, vSyncStrtWid;
    ULONG crtcGen, crtcExt, dacCntl;

    if (ModeIndex >= Ext->NumModes) {
        return ERROR_INVALID_PARAMETER;
    }

    mode = &Ext->Modes[ModeIndex];
    tm = &s_Timings[Ext->ModeTimingIdx[ModeIndex]];
    bpp = mode->BitsPerPlane;
    if (bpp == 32u) {
        pixWidthBits = R128_CRTC_PIX_WIDTH_32BPP;
    } else if (bpp == 16u) {
        pixWidthBits = R128_CRTC_PIX_WIDTH_16BPP;
    } else {
        pixWidthBits = R128_CRTC_PIX_WIDTH_8BPP;
    }

    // Clear overlay/overscan/interrupts that may interfere with mode setting.
    R128Write32(Ext, R128_OVR_CLR, 0);
    R128Write32(Ext, R128_OVR_WID_LEFT_RIGHT, 0);
    R128Write32(Ext, R128_OVR_WID_TOP_BOTTOM, 0);
    R128Write32(Ext, R128_OV0_SCALE_CNTL, 0);
    R128Write32(Ext, R128_GEN_INT_CNTL, 0);

    // Blank CRTC while preserving Open Firmware's board-specific CRTC_EXT_CNTL bits.
    crtcExt = R128Read32(Ext, R128_CRTC_EXT_CNTL);
    R128Write32(Ext, R128_CRTC_EXT_CNTL, crtcExt | R128_CRTC_DISPLAY_DIS);

    // Program CRTC horizontal and vertical timings (matching Linux aty128fb).
    hTotalDisp = (((tm->HTotal / 8u) - 1u) & 0x1FFu) |
                 ((((tm->Width / 8u) - 1u) & 0xFFu) << 16);
    hSyncStrtWid = ((tm->HSyncStart - 8u) & 0xFFFu) |
                   (((tm->HSyncWidth / 8u) & 0x3Fu) << 16) |
                   (tm->HSyncNeg ? R128_CRTC_H_SYNC_POL : 0u);
    vTotalDisp = ((tm->VTotal - 1u) & 0x7FFu) |
                 (((tm->Height - 1u) & 0x7FFu) << 16);
    vSyncStrtWid = ((tm->VSyncStart - 1u) & 0x7FFu) |
                   ((tm->VSyncWidth & 0x1Fu) << 16) |
                   (tm->VSyncNeg ? R128_CRTC_V_SYNC_POL : 0u);

    crtcGen = pixWidthBits | R128_CRTC_EXT_DISP_EN | R128_CRTC_EN;
    R128Write32(Ext, R128_CRTC_GEN_CNTL, crtcGen);
    R128Write32(Ext, R128_CRTC_H_TOTAL_DISP, hTotalDisp);
    R128Write32(Ext, R128_CRTC_H_SYNC_STRT_WID, hSyncStrtWid);
    R128Write32(Ext, R128_CRTC_V_TOTAL_DISP, vTotalDisp);
    R128Write32(Ext, R128_CRTC_V_SYNC_STRT_WID, vSyncStrtWid);
    R128Write32(Ext, R128_CRTC_PITCH, tm->Width >> 3);
    R128Write32(Ext, R128_CRTC_OFFSET, 0);
    R128Write32(Ext, R128_CRTC_OFFSET_CNTL, 0x00010000u);

    // Program pixel PLL and display FIFO watermarks.
    R128ProgramPll(Ext, tm->PixelClock10k);
    R128ProgramDda(Ext, tm->PixelClock10k, bpp);

    // Disable host-aperture byte swapping so VRAM always holds native LE pixels
    // matching both CRTC and the 2D GUI engine (display driver swaps on BE buses).
    R128Write32(Ext, R128_CONFIG_CNTL, R128Read32(Ext, R128_CONFIG_CNTL) & ~0x0Fu);
    R128Write32(Ext, R128_SURFACE_CNTL, 0);

    // Enable 8-bit RAMDAC (clear PDWN bit 15 and BLANKING bit 2) and load gamma LUT.
    dacCntl = R128Read32(Ext, R128_DAC_CNTL);
    dacCntl = (dacCntl & ~(R128_DAC_PDWN | R128_DAC_BLANKING)) |
              R128_DAC_8BIT_EN | R128_DAC_MASK_ALL | R128_DAC_PALETTE2_SNOOP_EN;
    R128Write32(Ext, R128_DAC_CNTL, dacCntl);
    R128LoadGammaLut(Ext, bpp);

    // Unblank CRTC and ensure linear extended CRT output is enabled.
    crtcExt = (crtcExt & ~(R128_CRTC_DISPLAY_DIS | R128_CRTC_HSYNC_DIS | R128_CRTC_VSYNC_DIS)) |
              R128_VGA_ATI_LINEAR | R128_XCRT_CNT_EN | R128_CRTC_CRT_ON;
    R128Write32(Ext, R128_CRTC_EXT_CNTL, crtcExt);

    // Initialize 2D acceleration engine for the new pitch.
    R128Init2DEngine(Ext, tm->Width);

    Ext->CurrentMode = ModeIndex;
    Ext->ModeWasSet = TRUE;
    return NO_ERROR;
}

static VP_STATUS R128FindAdapter(
    PVOID HwDeviceExtension,
    PVOID HwContext,
    PWSTR ArgumentString,
    PVIDEO_PORT_CONFIG_INFO ConfigInfo,
    PUCHAR Again
    )
{
    PR128_DEVICE_EXT ext = (PR128_DEVICE_EXT)HwDeviceExtension;
    ULONG dev, func;
    BOOLEAN found = FALSE;
    PCI_COMMON_CONFIG pciCfg;
    PCI_SLOT_NUMBER slot;
    ULONG bar0, bar2;
    VIDEO_ACCESS_RANGE accessRanges[2];
    ULONG vramSize;

    (VOID)HwContext;
    (VOID)ArgumentString;

    *Again = 0;
    if (s_FoundAdapter) {
        return ERROR_DEV_NOT_EXIST;
    }

    // Scan all devices/functions on this PCI bus for an ATI Rage 128 controller.
    for (dev = 0; dev < PCI_MAX_DEVICES && !found; dev++) {
        ULONG maxFunc = 1;
        for (func = 0; func < maxFunc && !found; func++) {
            ULONG ret;
            BOOLEAN isPro = FALSE;

            slot.u.AsULONG = 0;
            slot.u.bits.DeviceNumber = dev;
            slot.u.bits.FunctionNumber = func;

            VideoPortZeroMemory(&pciCfg, sizeof(pciCfg));
            ret = VideoPortGetBusData(
                ext,
                PCIConfiguration,
                slot.u.AsULONG,
                &pciCfg,
                0,
                PCI_COMMON_HDR_LENGTH
                );
            if (ret == 0) {
                return ERROR_DEV_NOT_EXIST;
            }
            if (ret < PCI_COMMON_HDR_LENGTH || pciCfg.VendorID == PCI_INVALID_VENDORID) {
                if (func == 0) break;
                continue;
            }
            if (func == 0 && (pciCfg.HeaderType & 0x80) != 0) {
                maxFunc = PCI_MAX_FUNCTION;
            }
            if (pciCfg.VendorID == R128_PCI_VENDOR_ATI &&
                R128IsSupportedDeviceId(pciCfg.DeviceID, &isPro)) {
                ext->VendorId = pciCfg.VendorID;
                ext->DeviceId = pciCfg.DeviceID;
                ext->IsPro = isPro;
                ext->BusNumber = ConfigInfo->SystemIoBusNumber;
                ext->SlotNumber = slot.u.AsULONG;
                found = TRUE;
            }
        }
    }

    if (!found) {
        return ERROR_DEV_NOT_EXIST;
    }

    bar0 = pciCfg.u.type0.BaseAddresses[0] & ~0xFu;
    bar2 = pciCfg.u.type0.BaseAddresses[2] & ~0xFu;
    if (bar0 == 0 || bar2 == 0) {
        return ERROR_DEV_NOT_EXIST;
    }

    // Ensure PCI Memory Space + Bus Master are enabled.
    if ((pciCfg.Command & (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER)) !=
        (PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER)) {
        USHORT cmd = pciCfg.Command | PCI_ENABLE_MEMORY_SPACE | PCI_ENABLE_BUS_MASTER;
        VideoPortSetBusData(
            ext,
            PCIConfiguration,
            ext->SlotNumber,
            &cmd,
            FIELD_OFFSET(PCI_COMMON_CONFIG, Command),
            sizeof(cmd)
            );
    }

    ext->BusIsLittleEndian = R128DetectBusLittleEndian();
    ext->VramPhys.QuadPart = (ULONGLONG)bar0;
    ext->MmioPhys.QuadPart = (ULONGLONG)bar2;

    VideoPortZeroMemory(accessRanges, sizeof(accessRanges));
    accessRanges[0].RangeStart = ext->MmioPhys;
    accessRanges[0].RangeLength = R128_MMIO_SIZE;
    accessRanges[0].RangeInIoSpace = FALSE;
    accessRanges[0].RangeVisible = FALSE;
    accessRanges[0].RangeShareable = FALSE;

    accessRanges[1].RangeStart = ext->VramPhys;
    accessRanges[1].RangeLength = R128_MAX_VRAM_MAP;
    accessRanges[1].RangeInIoSpace = FALSE;
    accessRanges[1].RangeVisible = TRUE;
    accessRanges[1].RangeShareable = FALSE;

    // Map BAR2 MMIO register space (halunin's HalTranslateBusAddress(PCIBus) fails, so use MmMapIoSpace).
    ext->MmioBase = (PUCHAR)R128MapPhysical(ext, bar2, R128_MMIO_SIZE);
    if (ext->MmioBase == NULL) {
        return ERROR_NOT_ENOUGH_MEMORY;
    }

    // Snapshot Open Firmware / arcunin display state before any mode switch so BSODs remain readable.
    R128SaveBootState(ext);

    vramSize = R128Read32(ext, R128_CONFIG_MEMSIZE) & 0x1FFFFFFFu;
    if (vramSize < 0x00400000u || vramSize > 0x04000000u) {
        vramSize = 0x01000000u; // Default 16 MB
    }
    ext->VramSize = vramSize;
    ext->VramApertureSize = (vramSize > R128_MAX_VRAM_MAP) ? R128_MAX_VRAM_MAP : vramSize;
    accessRanges[1].RangeLength = ext->VramApertureSize;

    VideoPortVerifyAccessRanges(ext, 2, accessRanges);

    R128ProbeClocks(ext);
    R128BuildModeTable(ext);

    if (ConfigInfo->Length >= sizeof(VIDEO_PORT_CONFIG_INFO)) {
        ConfigInfo->NumEmulatorAccessEntries = 0;
        ConfigInfo->EmulatorAccessEntries = NULL;
        ConfigInfo->EmulatorAccessEntriesContext = 0;
        ConfigInfo->VdmPhysicalVideoMemoryAddress.QuadPart = 0;
        ConfigInfo->VdmPhysicalVideoMemoryLength = 0;
        ConfigInfo->HardwareStateSize = 0;
    }

    // Register adapter description strings in registry for NT Display Properties.
    {
        static WCHAR kChip[] = L"ATI Rage 128 Pro";
        static WCHAR kChipVr[] = L"ATI Rage 128";
        static WCHAR kDac[] = L"Internal DAC (250MHz)";
        static WCHAR kAdapter[] = L"ATI Rage 128 (Mac99)";
        PWSTR chipStr = ext->IsPro ? kChip : kChipVr;
        ULONG chipLen = ext->IsPro ? sizeof(kChip) : sizeof(kChipVr);

        VideoPortSetRegistryParameters(ext, L"HardwareInformation.ChipType", chipStr, chipLen);
        VideoPortSetRegistryParameters(ext, L"HardwareInformation.DacType", kDac, sizeof(kDac));
        VideoPortSetRegistryParameters(ext, L"HardwareInformation.AdapterString", kAdapter, sizeof(kAdapter));
        VideoPortSetRegistryParameters(ext, L"HardwareInformation.MemorySize", &ext->VramSize, sizeof(ext->VramSize));
    }

    s_FoundAdapter = TRUE;
    return NO_ERROR;
}

static BOOLEAN R128Initialize(PVOID HwDeviceExtension) {
    (VOID)HwDeviceExtension;
    return TRUE;
}

static BOOLEAN R128StartIO(
    PVOID HwDeviceExtension,
    PVIDEO_REQUEST_PACKET RequestPacket
    )
{
    PR128_DEVICE_EXT ext = (PR128_DEVICE_EXT)HwDeviceExtension;
    VP_STATUS status = ERROR_INVALID_FUNCTION;

    RequestPacket->StatusBlock->Information = 0;

    switch (RequestPacket->IoControlCode) {
    case IOCTL_VIDEO_QUERY_NUM_AVAIL_MODES:
        if (RequestPacket->OutputBufferLength < sizeof(VIDEO_NUM_MODES)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            PVIDEO_NUM_MODES nm = (PVIDEO_NUM_MODES)RequestPacket->OutputBuffer;
            nm->NumModes = ext->NumModes;
            nm->ModeInformationLength = sizeof(VIDEO_MODE_INFORMATION);
            RequestPacket->StatusBlock->Information = sizeof(VIDEO_NUM_MODES);
            status = NO_ERROR;
        }
        break;

    case IOCTL_VIDEO_QUERY_AVAIL_MODES:
        if (RequestPacket->OutputBufferLength < ext->NumModes * sizeof(VIDEO_MODE_INFORMATION)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            ULONG bytes = ext->NumModes * sizeof(VIDEO_MODE_INFORMATION);
            VideoPortMoveMemory(RequestPacket->OutputBuffer, ext->Modes, bytes);
            RequestPacket->StatusBlock->Information = bytes;
            status = NO_ERROR;
        }
        break;

    case IOCTL_VIDEO_QUERY_CURRENT_MODE:
        if (RequestPacket->OutputBufferLength < sizeof(VIDEO_MODE_INFORMATION)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            VideoPortMoveMemory(
                RequestPacket->OutputBuffer,
                &ext->Modes[ext->CurrentMode],
                sizeof(VIDEO_MODE_INFORMATION)
                );
            RequestPacket->StatusBlock->Information = sizeof(VIDEO_MODE_INFORMATION);
            status = NO_ERROR;
        }
        break;

    case IOCTL_VIDEO_SET_CURRENT_MODE:
        if (RequestPacket->InputBufferLength < sizeof(VIDEO_MODE)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            ULONG modeIdx = ((PVIDEO_MODE)RequestPacket->InputBuffer)->RequestedMode & 0x0FFFFFFFu;
            status = R128SetMode(ext, modeIdx);
        }
        break;

    case IOCTL_VIDEO_RESET_DEVICE:
        // Keep mode switches flicker-free (R128ResetHw handles full boot-mode restore on BSOD/HAL takeover).
        if (ext->MmioBase != NULL) {
            R128Write32(ext, R128_CRTC_GEN_CNTL,
                R128Read32(ext, R128_CRTC_GEN_CNTL) & ~R128_CRTC_CUR_EN);
        }
        status = NO_ERROR;
        break;

    case IOCTL_VIDEO_MAP_VIDEO_MEMORY:
        if (RequestPacket->InputBufferLength < sizeof(VIDEO_MEMORY) ||
            RequestPacket->OutputBufferLength < sizeof(VIDEO_MEMORY_INFORMATION)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            PVIDEO_MEMORY_INFORMATION outMem = (PVIDEO_MEMORY_INFORMATION)RequestPacket->OutputBuffer;
            if (ext->VramBase == NULL) {
                ULONG mapLen = ext->VramApertureSize;
                ext->VramBase = R128MapPhysical(ext, ext->VramPhys.LowPart, mapLen);
                if (ext->VramBase == NULL && mapLen > 0x00800000u) {
                    mapLen = 0x00800000u;
                    ext->VramBase = R128MapPhysical(ext, ext->VramPhys.LowPart, mapLen);
                }
                if (ext->VramBase != NULL) {
                    ext->VramMappedLength = mapLen;
                    ext->VramMapCount = 0;
                }
            }
            if (ext->VramBase != NULL) {
                ext->VramMapCount++;
                outMem->VideoRamBase = ext->VramBase;
                outMem->VideoRamLength = ext->VramMappedLength;
                outMem->FrameBufferBase = ext->VramBase;
                outMem->FrameBufferLength = ext->VramMappedLength;
                RequestPacket->StatusBlock->Information = sizeof(VIDEO_MEMORY_INFORMATION);
                status = NO_ERROR;
            } else {
                status = ERROR_NOT_ENOUGH_MEMORY;
            }
        }
        break;

    case IOCTL_VIDEO_UNMAP_VIDEO_MEMORY:
        if (RequestPacket->InputBufferLength < sizeof(VIDEO_MEMORY)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            PVIDEO_MEMORY inMem = (PVIDEO_MEMORY)RequestPacket->InputBuffer;
            if (ext->VramBase != NULL &&
                (inMem->RequestedVirtualAddress == ext->VramBase || inMem->RequestedVirtualAddress == NULL)) {
                if (ext->VramMapCount > 0) {
                    ext->VramMapCount--;
                }
                if (ext->VramMapCount == 0) {
                    MmUnmapIoSpace(ext->VramBase, ext->VramMappedLength);
                    ext->VramBase = NULL;
                    ext->VramMappedLength = 0;
                }
            }
            status = NO_ERROR;
        }
        break;

    case IOCTL_VIDEO_SET_COLOR_REGISTERS:
        if (RequestPacket->InputBufferLength < sizeof(VIDEO_CLUT)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            PVIDEO_CLUT clut = (PVIDEO_CLUT)RequestPacket->InputBuffer;
            ULONG count = clut->NumEntries;
            ULONG first = clut->FirstEntry;
            ULONG needed = FIELD_OFFSET(VIDEO_CLUT, LookupTable) + count * sizeof(ULONG);
            if (count == 0) {
                status = NO_ERROR;
            } else if (RequestPacket->InputBufferLength < needed || first + count > 256u) {
                status = ERROR_INVALID_PARAMETER;
            } else {
                const VIDEO_CLUTDATA *entries = (const VIDEO_CLUTDATA *)(
                    (const UCHAR *)clut + FIELD_OFFSET(VIDEO_CLUT, LookupTable));
                ULONG i;
                R128Write32(ext, R128_PALETTE_INDEX, first);
                for (i = 0; i < count; i++) {
                    ULONG r = entries[i].Red;
                    ULONG g = entries[i].Green;
                    ULONG b = entries[i].Blue;
                    R128Write32(ext, R128_PALETTE_DATA, (r << 16) | (g << 8) | b);
                }
                status = NO_ERROR;
            }
        }
        break;

    case IOCTL_R128_GET_HW_INFO:
        if (RequestPacket->OutputBufferLength < sizeof(R128_HW_INFO)) {
            status = ERROR_INSUFFICIENT_BUFFER;
        } else {
            PR128_HW_INFO info = (PR128_HW_INFO)RequestPacket->OutputBuffer;
            info->MmioBase = ext->MmioBase;
            info->VramSize = ext->VramApertureSize;
            info->DeviceId = ext->DeviceId;
            info->BusIsLittleEndian = ext->BusIsLittleEndian ? 1u : 0u;
            info->AccelEnabled = 1u;
            RequestPacket->StatusBlock->Information = sizeof(R128_HW_INFO);
            status = NO_ERROR;
        }
        break;

    default:
        status = ERROR_INVALID_FUNCTION;
        break;
    }

    RequestPacket->StatusBlock->Status = status;
    return TRUE;
}

ULONG DriverEntry(PVOID Context1, PVOID Context2) {
    VIDEO_HW_INITIALIZATION_DATA initData;
    ULONG status;

    VideoPortZeroMemory(&initData, sizeof(initData));
    initData.HwInitDataSize = sizeof(VIDEO_HW_INITIALIZATION_DATA);
    initData.HwFindAdapter = R128FindAdapter;
    initData.HwInitialize = R128Initialize;
    initData.HwStartIO = R128StartIO;
    initData.HwResetHw = R128ResetHw;
    initData.HwDeviceExtensionSize = sizeof(R128_DEVICE_EXT);
    initData.AdapterInterfaceType = PCIBus;

    status = VideoPortInitialize(Context1, Context2, &initData, NULL);
    return status;
}

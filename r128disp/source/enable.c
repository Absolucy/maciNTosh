// ATI Rage 128 NT4 GDI display driver lifecycle, mode enumeration, and surface setup.
#include "r128disp.h"
#include "../../inc/macinfo.h"
#include "../build/gamma.h"

// ExtEscape returns the current correction factor in tenths. Only allow
// predefined curves, with no access to arbitrary DAC or MMIO registers.
ULONG APIENTRY DrvEscape(SURFOBJ *pso, ULONG code, ULONG inBytes, PVOID input,
                         ULONG outBytes, PVOID output) {
    PR128_PDEV dev;
    ULONG i, factor, returned;
    BYTE data[FIELD_OFFSET(VIDEO_CLUT, LookupTable) + 256 * sizeof(VIDEO_CLUTDATA)];
    PVIDEO_CLUT clut = (PVIDEO_CLUT)data;
    PVIDEO_CLUTDATA colors = (PVIDEO_CLUTDATA)clut->LookupTable;
    const BYTE *curve;
    if (!pso || code != MAC_GAMMA || !pso->dhpdev) return 0;
    dev = (PR128_PDEV)pso->dhpdev;
    if (dev->ulBitCount != 16 && dev->ulBitCount != 32) return 0;
    if (!inBytes) return dev->GammaTenths ? dev->GammaTenths : 10;
    if (inBytes != 1 || !input) return 0;
    factor = *(BYTE *)input;
    if (factor < 7 || factor > 15) return 0;
    curve = ramp[factor - 7];
    clut->NumEntries = 256;
    clut->FirstEntry = 0;
    for (i = 0; i < 256; i++) {
        BOOL rgb565 = dev->ulBitCount == 16;
        colors[i].Red = colors[i].Blue = curve[rgb565 ? ((i & 248) | (i >> 5)) : i];
        colors[i].Green = curve[rgb565 ? ((i & 252) | (i >> 6)) : i];
        colors[i].Unused = 0;
    }
    if (EngDeviceIoControl(dev->hDriver, IOCTL_VIDEO_SET_COLOR_REGISTERS,
                           data, sizeof(data), NULL, 0, &returned)) return 0;
    return dev->GammaTenths = factor;
}

static DRVFN s_DrvFns[] = {
    { INDEX_DrvEscape,              (PFN)DrvEscape              },
    { INDEX_DrvEnablePDEV,          (PFN)DrvEnablePDEV          },
    { INDEX_DrvCompletePDEV,        (PFN)DrvCompletePDEV        },
    { INDEX_DrvDisablePDEV,         (PFN)DrvDisablePDEV         },
    { INDEX_DrvEnableSurface,       (PFN)DrvEnableSurface       },
    { INDEX_DrvDisableSurface,      (PFN)DrvDisableSurface      },
    { INDEX_DrvAssertMode,          (PFN)DrvAssertMode          },
    { INDEX_DrvSetPalette,          (PFN)DrvSetPalette          },
    { INDEX_DrvMovePointer,         (PFN)DrvMovePointer         },
    { INDEX_DrvSetPointerShape,     (PFN)DrvSetPointerShape     },
    { INDEX_DrvDitherColor,         (PFN)DrvDitherColor         },
    { INDEX_DrvRealizeBrush,        (PFN)DrvRealizeBrush        },
    { INDEX_DrvGetModes,            (PFN)DrvGetModes            },
    { INDEX_DrvCopyBits,            (PFN)DrvCopyBits            },
    { INDEX_DrvBitBlt,              (PFN)DrvBitBlt              },
    { INDEX_DrvPaint,               (PFN)DrvPaint               },
    { INDEX_DrvTextOut,             (PFN)DrvTextOut             },
    { INDEX_DrvStrokePath,          (PFN)DrvStrokePath          },
    { INDEX_DrvFillPath,            (PFN)DrvFillPath            },
    { INDEX_DrvStrokeAndFillPath,   (PFN)DrvStrokeAndFillPath   },
    { INDEX_DrvLineTo,              (PFN)DrvLineTo              },
    { INDEX_DrvStretchBlt,          (PFN)DrvStretchBlt          },
};

// Standard 20 Windows system colors (placed at indices 0..9 and 246..255 for 8bpp modes).
static const ULONG s_SysColors20[20] = {
    0x000000u, 0x000080u, 0x008000u, 0x008080u, 0x800000u,
    0x800080u, 0x808000u, 0xC0C0C0u, 0xC0DCC0u, 0xF0CAA6u,
    0xF0FBFFu, 0xA4A0A0u, 0x808080u, 0x0000FFu, 0x00FF00u,
    0x00FFFFu, 0xFF0000u, 0xFF00FFu, 0xFFFF00u, 0xFFFFFFu,
};

static VOID R128BuildDefault8bppPalette(ULONG *pal256) {
    ULONG i;
    BYTE r = 0, g = 0, b = 0;

    for (i = 0; i < 256u; i++) {
        pal256[i] = (ULONG)r | ((ULONG)g << 8) | ((ULONG)b << 16);
        r = (BYTE)(r + 32u);
        if (r == 0) {
            g = (BYTE)(g + 32u);
            if (g == 0) {
                b = (BYTE)(b + 64u);
            }
        }
    }
    for (i = 0; i < 10u; i++) {
        pal256[i] = s_SysColors20[i];
        pal256[246u + i] = s_SysColors20[10u + i];
    }
}

static VOID R128LoadDefault8bppDac(PR128_PDEV ppdev) {
    BYTE clutBuf[FIELD_OFFSET(VIDEO_CLUT, LookupTable) + 256u * sizeof(VIDEO_CLUTDATA)];
    PVIDEO_CLUT clut = (PVIDEO_CLUT)clutBuf;
    PVIDEO_CLUTDATA entries = (PVIDEO_CLUTDATA)(clutBuf + FIELD_OFFSET(VIDEO_CLUT, LookupTable));
    ULONG pal[256];
    ULONG i;
    DWORD returned = 0;

    R128BuildDefault8bppPalette(pal);
    clut->NumEntries = 256;
    clut->FirstEntry = 0;
    for (i = 0; i < 256u; i++) {
        entries[i].Red = (UCHAR)(pal[i] & 0xFFu);
        entries[i].Green = (UCHAR)((pal[i] >> 8) & 0xFFu);
        entries[i].Blue = (UCHAR)((pal[i] >> 16) & 0xFFu);
        entries[i].Unused = 0;
    }
    EngDeviceIoControl(
        ppdev->hDriver,
        IOCTL_VIDEO_SET_COLOR_REGISTERS,
        clutBuf, sizeof(clutBuf),
        NULL, 0,
        &returned
        );
}

static const DEVINFO s_DefaultDevInfo = {
    GCAPS_OPAQUERECT,
    { 16, 7, 0, 0, 700, 0, 0, 0, ANSI_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY, VARIABLE_PITCH | FF_DONTCARE, L"System" },
    { 12, 9, 0, 0, 400, 0, 0, 0, ANSI_CHARSET, OUT_DEFAULT_PRECIS, CLIP_STROKE_PRECIS, PROOF_QUALITY, VARIABLE_PITCH | FF_DONTCARE, L"MS Sans Serif" },
    { 12, 9, 0, 0, 400, 0, 0, 0, ANSI_CHARSET, OUT_DEFAULT_PRECIS, CLIP_STROKE_PRECIS, PROOF_QUALITY, FIXED_PITCH | FF_DONTCARE, L"Courier" },
    0,
    0,
    8,
    8,
    0
};

BOOL APIENTRY DrvEnableDriver(
    ULONG          iEngineVersion,
    ULONG          cj,
    DRVENABLEDATA *pded
    )
{
    if (iEngineVersion < DDI_DRIVER_VERSION) {
        return FALSE;
    }
    if (cj < sizeof(DRVENABLEDATA)) {
        return FALSE;
    }
    pded->iDriverVersion = DDI_DRIVER_VERSION;
    pded->c = sizeof(s_DrvFns) / sizeof(s_DrvFns[0]);
    pded->pdrvfn = s_DrvFns;
    return TRUE;
}

DWORD R128GetAvailableModes(
    HANDLE                   hDriver,
    PVIDEO_MODE_INFORMATION *ModeTable,
    DWORD                   *ModeSize
    )
{
    VIDEO_NUM_MODES numModes;
    DWORD returned = 0;
    PVIDEO_MODE_INFORMATION buf, cur;
    ULONG totalBytes, i;

    if (EngDeviceIoControl(
            hDriver,
            IOCTL_VIDEO_QUERY_NUM_AVAIL_MODES,
            NULL, 0,
            &numModes, sizeof(numModes),
            &returned)) {
        return 0;
    }
    if (numModes.NumModes == 0 || numModes.ModeInformationLength < sizeof(VIDEO_MODE_INFORMATION)) {
        return 0;
    }

    totalBytes = numModes.NumModes * numModes.ModeInformationLength;
    buf = (PVIDEO_MODE_INFORMATION)EngAllocMem(FL_ZERO_MEMORY, totalBytes, R128_ALLOC_TAG);
    if (buf == NULL) {
        return 0;
    }

    if (EngDeviceIoControl(
            hDriver,
            IOCTL_VIDEO_QUERY_AVAIL_MODES,
            NULL, 0,
            buf, totalBytes,
            &returned)) {
        EngFreeMem(buf);
        return 0;
    }

    // Filter to linear 8bpp, 16bpp, and 32bpp graphics modes.
    cur = buf;
    for (i = 0; i < numModes.NumModes; i++) {
        ULONG bpp = cur->BitsPerPlane * cur->NumberOfPlanes;
        if (cur->NumberOfPlanes != 1 || (bpp != 8u && bpp != 16u && bpp != 32u) ||
            (cur->AttributeFlags & VIDEO_MODE_GRAPHICS) == 0) {
            cur->Length = 0;
        }
        cur = (PVIDEO_MODE_INFORMATION)((PUCHAR)cur + numModes.ModeInformationLength);
    }

    *ModeTable = buf;
    *ModeSize = numModes.ModeInformationLength;
    return numModes.NumModes;
}

ULONG APIENTRY DrvGetModes(
    HANDLE    hDriver,
    ULONG     cjSize,
    DEVMODEW *pdm
    )
{
    PVIDEO_MODE_INFORMATION modeTable = NULL, cur;
    DWORD cModes, cbModeSize;
    ULONG totalBytes = 0, i;

    cModes = R128GetAvailableModes(hDriver, &modeTable, &cbModeSize);
    if (cModes == 0 || modeTable == NULL) {
        return 0;
    }

    if (pdm == NULL) {
        cur = modeTable;
        for (i = 0; i < cModes; i++) {
            if (cur->Length != 0) {
                totalBytes += sizeof(DEVMODEW);
            }
            cur = (PVIDEO_MODE_INFORMATION)((PUCHAR)cur + cbModeSize);
        }
        EngFreeMem(modeTable);
        return totalBytes;
    }

    cur = modeTable;
    for (i = 0; i < cModes; i++) {
        if (cur->Length != 0) {
            if (totalBytes + sizeof(DEVMODEW) > cjSize) {
                break;
            }
            memset(pdm, 0, sizeof(DEVMODEW));
            memcpy(pdm->dmDeviceName, R128_DLL_NAME, sizeof(R128_DLL_NAME));
            pdm->dmSpecVersion = DM_SPECVERSION;
            pdm->dmDriverVersion = DM_SPECVERSION;
            pdm->dmSize = sizeof(DEVMODEW);
            pdm->dmDriverExtra = 0;
            pdm->dmBitsPerPel = cur->BitsPerPlane * cur->NumberOfPlanes;
            pdm->dmPelsWidth = cur->VisScreenWidth;
            pdm->dmPelsHeight = cur->VisScreenHeight;
            pdm->dmDisplayFrequency = cur->Frequency;
            pdm->dmDisplayFlags = 0;
            pdm->dmFields = DM_BITSPERPEL | DM_PELSWIDTH | DM_PELSHEIGHT |
                            DM_DISPLAYFREQUENCY | DM_DISPLAYFLAGS;
            pdm++;
            totalBytes += sizeof(DEVMODEW);
        }
        cur = (PVIDEO_MODE_INFORMATION)((PUCHAR)cur + cbModeSize);
    }

    EngFreeMem(modeTable);
    return totalBytes;
}

DHPDEV APIENTRY DrvEnablePDEV(
    DEVMODEW *pDevMode,
    PWSTR     pwszLogAddress,
    ULONG     cPatterns,
    HSURF    *ahsurfPatterns,
    ULONG     cjGdiInfo,
    ULONG    *pGdiInfoBuf,
    ULONG     cjDevInfo,
    DEVINFO  *pDevInfo,
    HDEV      hdev,
    PWSTR     pwszDeviceName,
    HANDLE    hDriver
    )
{
    PR128_PDEV ppdev;
    PVIDEO_MODE_INFORMATION modeTable = NULL, cur, selected = NULL;
    DWORD cModes, cbModeSize, i;
    BOOL selectDefault;
    GDIINFO gdiInfo;
    DEVINFO devInfo;

    (VOID)pwszLogAddress;
    (VOID)cPatterns;
    (VOID)ahsurfPatterns;
    (VOID)hdev;
    (VOID)pwszDeviceName;

    ppdev = (PR128_PDEV)EngAllocMem(FL_ZERO_MEMORY, sizeof(R128_PDEV), R128_ALLOC_TAG);
    if (ppdev == NULL) {
        return NULL;
    }
    ppdev->hDriver = hDriver;

    cModes = R128GetAvailableModes(hDriver, &modeTable, &cbModeSize);
    if (cModes == 0 || modeTable == NULL) {
        EngFreeMem(ppdev);
        return NULL;
    }

    selectDefault = (pDevMode->dmPelsWidth == 0 && pDevMode->dmPelsHeight == 0 && pDevMode->dmBitsPerPel == 0);
    cur = modeTable;
    for (i = 0; i < cModes; i++) {
        if (cur->Length != 0) {
            ULONG bpp = cur->BitsPerPlane * cur->NumberOfPlanes;
            if (selectDefault) {
                // Prefer 1024x768x32 if available, else first valid mode.
                if (selected == NULL) {
                    selected = cur;
                }
                if (cur->VisScreenWidth == 1024u && cur->VisScreenHeight == 768u && bpp == 32u) {
                    selected = cur;
                    break;
                }
            } else if (cur->VisScreenWidth == pDevMode->dmPelsWidth &&
                       cur->VisScreenHeight == pDevMode->dmPelsHeight &&
                       bpp == pDevMode->dmBitsPerPel &&
                       (pDevMode->dmDisplayFrequency == 0 || cur->Frequency == pDevMode->dmDisplayFrequency)) {
                selected = cur;
                break;
            }
        }
        cur = (PVIDEO_MODE_INFORMATION)((PUCHAR)cur + cbModeSize);
    }

    if (selected == NULL) {
        EngFreeMem(modeTable);
        EngFreeMem(ppdev);
        return NULL;
    }

    ppdev->ulMode = selected->ModeIndex;
    ppdev->cxScreen = selected->VisScreenWidth;
    ppdev->cyScreen = selected->VisScreenHeight;
    ppdev->ulBitCount = selected->BitsPerPlane * selected->NumberOfPlanes;
    ppdev->lDelta = (LONG)selected->ScreenStride;
    ppdev->flRed = selected->RedMask;
    ppdev->flGreen = selected->GreenMask;
    ppdev->flBlue = selected->BlueMask;
    if (ppdev->ulBitCount == 32u) {
        ppdev->ulDstDataType = R128_GMC_DST_32BPP;
    } else if (ppdev->ulBitCount == 16u) {
        ppdev->ulDstDataType = R128_GMC_DST_16BPP;
    } else {
        ppdev->ulDstDataType = R128_GMC_DST_8BPP_CI;
    }

    memset(&gdiInfo, 0, sizeof(gdiInfo));
    gdiInfo.ulVersion = GDI_DRIVER_VERSION;
    gdiInfo.ulTechnology = DT_RASDISPLAY;
    gdiInfo.ulHorzSize = selected->XMillimeter;
    gdiInfo.ulVertSize = selected->YMillimeter;
    gdiInfo.ulHorzRes = ppdev->cxScreen;
    gdiInfo.ulVertRes = ppdev->cyScreen;
    gdiInfo.ulPanningHorzRes = ppdev->cxScreen;
    gdiInfo.ulPanningVertRes = ppdev->cyScreen;
    gdiInfo.cBitsPixel = selected->BitsPerPlane;
    gdiInfo.cPlanes = selected->NumberOfPlanes;
    gdiInfo.ulVRefresh = selected->Frequency;
    gdiInfo.ulBltAlignment = 1;
    gdiInfo.ulLogPixelsX = (pDevMode->dmLogPixels != 0) ? pDevMode->dmLogPixels : 96u;
    gdiInfo.ulLogPixelsY = (pDevMode->dmLogPixels != 0) ? pDevMode->dmLogPixels : 96u;
    gdiInfo.flTextCaps = TC_RA_ABLE;
    gdiInfo.flRaster = (ppdev->ulBitCount == 8u) ? RC_PALETTE : 0u;
    gdiInfo.ulNumColors = (ppdev->ulBitCount == 8u) ? 20u : (ULONG)-1;
    gdiInfo.ulNumPalReg = (ppdev->ulBitCount == 8u) ? 256u : 0u;
    gdiInfo.ulDACRed = selected->NumberRedBits;
    gdiInfo.ulDACGreen = selected->NumberGreenBits;
    gdiInfo.ulDACBlue = selected->NumberBlueBits;
    gdiInfo.ulAspectX = 0x24;
    gdiInfo.ulAspectY = 0x24;
    gdiInfo.ulAspectXY = 0x33;
    gdiInfo.xStyleStep = 1;
    gdiInfo.yStyleStep = 1;
    gdiInfo.denStyleStep = 3;
    gdiInfo.ulPrimaryOrder = PRIMARY_ORDER_CBA;
    gdiInfo.ulHTPatternSize = HT_PATSIZE_4x4_M;
    gdiInfo.flHTFlags = HT_FLAG_ADDITIVE_PRIMS;
    if (ppdev->ulBitCount == 32u) {
        gdiInfo.ulHTOutputFormat = HT_FORMAT_32BPP;
    } else if (ppdev->ulBitCount == 16u) {
        gdiInfo.ulHTOutputFormat = HT_FORMAT_16BPP;
    } else {
        gdiInfo.ulHTOutputFormat = HT_FORMAT_8BPP;
    }

    gdiInfo.ciDevice.Red.x = 6700;
    gdiInfo.ciDevice.Red.y = 3300;
    gdiInfo.ciDevice.Green.x = 2100;
    gdiInfo.ciDevice.Green.y = 7100;
    gdiInfo.ciDevice.Blue.x = 1400;
    gdiInfo.ciDevice.Blue.y = 800;
    gdiInfo.ciDevice.AlignmentWhite.x = 3127;
    gdiInfo.ciDevice.AlignmentWhite.y = 3290;
    gdiInfo.ciDevice.RedGamma = 20000;
    gdiInfo.ciDevice.GreenGamma = 20000;
    gdiInfo.ciDevice.BlueGamma = 20000;

    EngFreeMem(modeTable);

    devInfo = s_DefaultDevInfo;
    if (ppdev->ulBitCount == 32u) {
        devInfo.iDitherFormat = BMF_32BPP;
    } else if (ppdev->ulBitCount == 16u) {
        devInfo.iDitherFormat = BMF_16BPP;
    } else {
        devInfo.iDitherFormat = BMF_8BPP;
        devInfo.flGraphicsCaps |= GCAPS_PALMANAGED;
    }

    if (ppdev->ulBitCount == 8u) {
        ULONG pal256[256];
        R128BuildDefault8bppPalette(pal256);
        ppdev->hpalDefault = EngCreatePalette(PAL_INDEXED, 256, pal256, 0, 0, 0);
    } else {
        ppdev->hpalDefault = EngCreatePalette(
            PAL_BITFIELDS,
            0,
            NULL,
            ppdev->flRed,
            ppdev->flGreen,
            ppdev->flBlue
            );
    }
    if (ppdev->hpalDefault == NULL) {
        EngFreeMem(ppdev);
        return NULL;
    }
    devInfo.hpalDefault = ppdev->hpalDefault;

    memcpy(pGdiInfoBuf, &gdiInfo, (cjGdiInfo < sizeof(gdiInfo)) ? cjGdiInfo : sizeof(gdiInfo));
    memcpy(pDevInfo, &devInfo, (cjDevInfo < sizeof(devInfo)) ? cjDevInfo : sizeof(devInfo));
    return (DHPDEV)ppdev;
}

VOID APIENTRY DrvCompletePDEV(DHPDEV dhpdev, HDEV hdev) {
    ((PR128_PDEV)dhpdev)->hdevEng = hdev;
}

VOID APIENTRY DrvDisablePDEV(DHPDEV dhpdev) {
    PR128_PDEV ppdev = (PR128_PDEV)dhpdev;
    if (ppdev->hpalDefault != NULL) {
        EngDeletePalette(ppdev->hpalDefault);
        ppdev->hpalDefault = NULL;
    }
    EngFreeMem(ppdev);
}

static BOOL R128EnableHardware(PR128_PDEV ppdev, BOOL mapMemory) {
    DWORD returned = 0;

    if (EngDeviceIoControl(
            ppdev->hDriver,
            IOCTL_VIDEO_SET_CURRENT_MODE,
            &ppdev->ulMode, sizeof(ppdev->ulMode),
            NULL, 0,
            &returned)) {
        return FALSE;
    }

    ppdev->GammaTenths = 10;
    if (mapMemory) {
        VIDEO_MEMORY vidMem;
        VIDEO_MEMORY_INFORMATION vidInfo;
        R128_HW_INFO hwInfo;

        vidMem.RequestedVirtualAddress = NULL;
        if (EngDeviceIoControl(
                ppdev->hDriver,
                IOCTL_VIDEO_MAP_VIDEO_MEMORY,
                &vidMem, sizeof(vidMem),
                &vidInfo, sizeof(vidInfo),
                &returned)) {
            return FALSE;
        }
        ppdev->pvVram = (PBYTE)vidInfo.FrameBufferBase;
        ppdev->cbVram = vidInfo.FrameBufferLength;

        memset(&hwInfo, 0, sizeof(hwInfo));
        if (!EngDeviceIoControl(
                ppdev->hDriver,
                IOCTL_R128_GET_HW_INFO,
                NULL, 0,
                &hwInfo, sizeof(hwInfo),
                &returned)) {
            ppdev->pvMmio = (PUCHAR)hwInfo.MmioBase;
            ppdev->ulDeviceId = hwInfo.DeviceId;
            ppdev->bBusLittleEndian = (hwInfo.BusIsLittleEndian != 0);
            ppdev->bAccelEnabled = (hwInfo.AccelEnabled != 0 && ppdev->pvMmio != NULL);
        } else {
            ULONG ibat3l;
            __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
            ppdev->bBusLittleEndian = ((ibat3l & 1u) == 0);
            ppdev->bAccelEnabled = FALSE;
        }
    }

    if (ppdev->ulBitCount == 8u) {
        R128LoadDefault8bppDac(ppdev);
    }

    R128HwInit(ppdev);
    R128InitPointer(ppdev);
    return TRUE;
}

HSURF APIENTRY DrvEnableSurface(DHPDEV dhpdev) {
    PR128_PDEV ppdev = (PR128_PDEV)dhpdev;
    SIZEL sizl;
    ULONG ulFormat;
    ULONG fbBytes;
    RECTL full;

    if (!R128EnableHardware(ppdev, TRUE)) {
        return NULL;
    }

    sizl.cx = (LONG)ppdev->cxScreen;
    sizl.cy = (LONG)ppdev->cyScreen;
    if (ppdev->ulBitCount == 32u) {
        ulFormat = BMF_32BPP;
    } else if (ppdev->ulBitCount == 16u) {
        ulFormat = BMF_16BPP;
    } else {
        ulFormat = BMF_8BPP;
    }
    fbBytes = (ULONG)ppdev->lDelta * ppdev->cyScreen;

    // Allocate cached shadow framebuffer so GDI renders in native LE RAM with exact lDelta,
    // and we flush dirty rects (or execute Rage 128 2D hardware fills/blits) into VRAM.
    ppdev->pvShadow = (PBYTE)EngAllocMem(FL_ZERO_MEMORY, fbBytes, R128_ALLOC_TAG);
    if (ppdev->pvShadow == NULL) {
        goto fail;
    }

    ppdev->hsurfShadow = (HSURF)EngCreateBitmap(
        sizl,
        ppdev->lDelta,
        ulFormat,
        BMF_TOPDOWN,
        ppdev->pvShadow
        );
    if (ppdev->hsurfShadow == NULL) {
        goto fail;
    }

    ppdev->psoShadow = EngLockSurface(ppdev->hsurfShadow);
    if (ppdev->psoShadow == NULL) {
        goto fail;
    }

    if (!EngAssociateSurface(ppdev->hsurfShadow, ppdev->hdevEng, 0)) {
        goto fail;
    }

    // Clang passes 4-byte-aligned 8-byte structs like SIZEL in r4:r5, whereas
    // MSVC/WIN32K.SYS aligns SIZEL to the r5:r6 pair and reads iFormatCompat
    // from r7. Pass an explicit r4 pad so the registers match WIN32K.SYS.
    {
        typedef HSURF (APIENTRY *PFN_ENG_CREATE_DEVICE_SURFACE_PPC)(
            DHSURF dhsurf,
            ULONG  ulPadR4,
            LONG   cx,
            LONG   cy,
            ULONG  iFormatCompat
            );
        PFN_ENG_CREATE_DEVICE_SURFACE_PPC pfnCreateDeviceSurface =
            (PFN_ENG_CREATE_DEVICE_SURFACE_PPC)(PVOID)EngCreateDeviceSurface;
        ppdev->hsurfEng = pfnCreateDeviceSurface(
            (DHSURF)ppdev, 0, sizl.cx, sizl.cy, ulFormat);
    }
    if (ppdev->hsurfEng == NULL) {
        goto fail;
    }

    if (!EngAssociateSurface(ppdev->hsurfEng, ppdev->hdevEng, R128_HOOKS)) {
        goto fail;
    }

    // Clear initial VRAM cleanly so no stale Open Firmware garbage shows.
    full.left = 0;
    full.top = 0;
    full.right = (LONG)ppdev->cxScreen;
    full.bottom = (LONG)ppdev->cyScreen;
    R128HwSolidFillRect(ppdev, &full, 0x00000000u);
    R128WaitIdle(ppdev);

    return ppdev->hsurfEng;

fail:
    DrvDisableSurface(dhpdev);
    return NULL;
}

VOID APIENTRY DrvDisableSurface(DHPDEV dhpdev) {
    PR128_PDEV ppdev = (PR128_PDEV)dhpdev;

    R128HidePointer(ppdev);
    R128WaitIdle(ppdev);

    if (ppdev->hsurfEng != NULL) {
        EngDeleteSurface(ppdev->hsurfEng);
        ppdev->hsurfEng = NULL;
    }
    if (ppdev->psoShadow != NULL) {
        EngUnlockSurface(ppdev->psoShadow);
        ppdev->psoShadow = NULL;
    }
    if (ppdev->hsurfShadow != NULL) {
        EngDeleteSurface(ppdev->hsurfShadow);
        ppdev->hsurfShadow = NULL;
    }
    if (ppdev->pvShadow != NULL) {
        EngFreeMem(ppdev->pvShadow);
        ppdev->pvShadow = NULL;
    }
    if (ppdev->pvVram != NULL) {
        VIDEO_MEMORY vidMem;
        DWORD returned = 0;
        vidMem.RequestedVirtualAddress = ppdev->pvVram;
        EngDeviceIoControl(
            ppdev->hDriver,
            IOCTL_VIDEO_UNMAP_VIDEO_MEMORY,
            &vidMem, sizeof(vidMem),
            NULL, 0,
            &returned
            );
        ppdev->pvVram = NULL;
    }
}

BOOL APIENTRY DrvAssertMode(DHPDEV dhpdev, BOOL bEnable) {
    PR128_PDEV ppdev = (PR128_PDEV)dhpdev;
    DWORD returned = 0;

    if (bEnable) {
        RECTL full;
        if (!R128EnableHardware(ppdev, FALSE)) {
            return FALSE;
        }
        full.left = 0;
        full.top = 0;
        full.right = (LONG)ppdev->cxScreen;
        full.bottom = (LONG)ppdev->cyScreen;
        R128FlushRect(ppdev, &full);
        return TRUE;
    } else {
        R128HidePointer(ppdev);
        R128WaitIdle(ppdev);
        EngDeviceIoControl(
            ppdev->hDriver,
            IOCTL_VIDEO_RESET_DEVICE,
            NULL, 0,
            NULL, 0,
            &returned
            );
        return TRUE;
    }
}

BOOL APIENTRY DrvSetPalette(
    DHPDEV  dhpdev,
    PALOBJ *ppalo,
    FLONG   fl,
    ULONG   iStart,
    ULONG   cColors
    )
{
    PR128_PDEV ppdev = (PR128_PDEV)dhpdev;
    BYTE clutBuf[FIELD_OFFSET(VIDEO_CLUT, LookupTable) + 256u * sizeof(VIDEO_CLUTDATA)];
    PVIDEO_CLUT clut = (PVIDEO_CLUT)clutBuf;
    PVIDEO_CLUTDATA entries = (PVIDEO_CLUTDATA)(clutBuf + FIELD_OFFSET(VIDEO_CLUT, LookupTable));
    DWORD returned = 0;
    ULONG i, cb;

    (VOID)fl;

    if (ppdev == NULL || ppdev->ulBitCount != 8u) {
        return TRUE;
    }
    if (cColors == 0) {
        return TRUE;
    }
    if (iStart + cColors > 256u) {
        return FALSE;
    }

    clut->NumEntries = (USHORT)cColors;
    clut->FirstEntry = (USHORT)iStart;
    if (PALOBJ_cGetColors(ppalo, iStart, cColors, (ULONG *)entries) != cColors) {
        return FALSE;
    }
    for (i = 0; i < cColors; i++) {
        entries[i].Unused = 0;
    }

    cb = FIELD_OFFSET(VIDEO_CLUT, LookupTable) + cColors * sizeof(VIDEO_CLUTDATA);
    if (EngDeviceIoControl(
            ppdev->hDriver,
            IOCTL_VIDEO_SET_COLOR_REGISTERS,
            clutBuf, cb,
            NULL, 0,
            &returned)) {
        return FALSE;
    }
    return TRUE;
}

ULONG APIENTRY DrvDitherColor(
    DHPDEV dhpdev,
    ULONG  iMode,
    ULONG  rgb,
    ULONG *pul
    )
{
    (VOID)dhpdev; (VOID)iMode; (VOID)rgb; (VOID)pul;
    return DCR_HALFTONE;
}

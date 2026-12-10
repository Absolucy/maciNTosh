// ATI Rage 128 / Rage 128 Pro NT4 GDI display driver definitions.
#pragma once

#include <stddef.h>
#include <stdarg.h>
#include <string.h>
#include <windef.h>
#include <wingdi.h>
typedef LONG HRESULT;
#include <winddi.h>
#include <devioctl.h>
#include <ntddvdeo.h>
#include "../../r128drv/source/r128_regs.h"

#define R128_ALLOC_TAG      '821R'
#define R128_DLL_NAME       L"r128disp"

#define R128_HOOKS ( \
    HOOK_BITBLT | \
    HOOK_COPYBITS | \
    HOOK_TEXTOUT | \
    HOOK_STROKEPATH | \
    HOOK_FILLPATH | \
    HOOK_STROKEANDFILLPATH | \
    HOOK_PAINT | \
    HOOK_LINETO | \
    HOOK_STRETCHBLT \
    )

typedef struct _R128_PDEV {
    HANDLE   hDriver;
    HDEV     hdevEng;
    HSURF    hsurfEng;
    HSURF    hsurfShadow;
    SURFOBJ *psoShadow;
    PBYTE    pvShadow;
    PBYTE    pvVram;
    ULONG    cbVram;
    PUCHAR   pvMmio;

    ULONG    ulMode;
    ULONG    cxScreen;
    ULONG    cyScreen;
    ULONG    ulBitCount;
    LONG     lDelta;
    FLONG    flRed;
    FLONG    flGreen;
    FLONG    flBlue;
    HPALETTE hpalDefault;

    ULONG    ulDeviceId;
    BOOL     bBusLittleEndian;
    BOOL     bAccelEnabled;
    BOOL     bHwBusy;
    ULONG    ulDstDataType; // R128_GMC_DST_32BPP or R128_GMC_DST_16BPP
} R128_PDEV, *PR128_PDEV;

// Surface & mode helpers (enable.c).
DWORD R128GetAvailableModes(HANDLE hDriver, PVIDEO_MODE_INFORMATION *ModeTable, DWORD *ModeSize);

// 2D hardware acceleration and shadow-to-VRAM flushing (accel.c).
VOID R128WaitIdle(PR128_PDEV ppdev);
VOID R128HwInit(PR128_PDEV ppdev);
VOID R128FlushRect(PR128_PDEV ppdev, const RECTL *prcl);
VOID R128FlushClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prcl);
VOID R128HwSolidFillRect(PR128_PDEV ppdev, const RECTL *prcl, ULONG color);
VOID R128HwSolidFillClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prcl, ULONG color);
VOID R128HwScreenBlitRect(PR128_PDEV ppdev, const RECTL *prclDst, LONG srcX, LONG srcY);
VOID R128HwScreenBlitClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prclDst, const POINTL *pptlSrc);

// GDI drawing hooks (draw.c).
BOOL APIENTRY DrvCopyBits(
    SURFOBJ *psoDst, SURFOBJ *psoSrc, CLIPOBJ *pco, XLATEOBJ *pxlo,
    RECTL *prclDst, POINTL *pptlSrc);
BOOL APIENTRY DrvBitBlt(
    SURFOBJ *psoDst, SURFOBJ *psoSrc, SURFOBJ *psoMask, CLIPOBJ *pco,
    XLATEOBJ *pxlo, RECTL *prclDst, POINTL *pptlSrc, POINTL *pptlMask,
    BRUSHOBJ *pbo, POINTL *pptlBrush, ROP4 rop4);
BOOL APIENTRY DrvTextOut(
    SURFOBJ *pso, STROBJ *pstro, FONTOBJ *pfo, CLIPOBJ *pco,
    RECTL *prclExtra, RECTL *prclOpaque, BRUSHOBJ *pboFore,
    BRUSHOBJ *pboOpaque, POINTL *pptlOrg, MIX mix);
BOOL APIENTRY DrvStrokePath(
    SURFOBJ *pso, PATHOBJ *ppo, CLIPOBJ *pco, XFORMOBJ *pxo,
    BRUSHOBJ *pbo, POINTL *pptlBrushOrg, LINEATTRS *plineattrs, MIX mix);
BOOL APIENTRY DrvFillPath(
    SURFOBJ *pso, PATHOBJ *ppo, CLIPOBJ *pco, BRUSHOBJ *pbo,
    POINTL *pptlBrushOrg, MIX mix, FLONG flOptions);
BOOL APIENTRY DrvStrokeAndFillPath(
    SURFOBJ *pso, PATHOBJ *ppo, CLIPOBJ *pco, XFORMOBJ *pxo,
    BRUSHOBJ *pboStroke, LINEATTRS *plineattrs, BRUSHOBJ *pboFill,
    POINTL *pptlBrushOrg, MIX mixFill, FLONG flOptions);
BOOL APIENTRY DrvPaint(
    SURFOBJ *pso, CLIPOBJ *pco, BRUSHOBJ *pbo, POINTL *pptlBrushOrg, MIX mix);
BOOL APIENTRY DrvLineTo(
    SURFOBJ *pso, CLIPOBJ *pco, BRUSHOBJ *pbo, LONG x1, LONG y1,
    LONG x2, LONG y2, RECTL *prclBounds, MIX mix);
BOOL APIENTRY DrvStretchBlt(
    SURFOBJ *psoDst, SURFOBJ *psoSrc, SURFOBJ *psoMask, CLIPOBJ *pco,
    XLATEOBJ *pxlo, COLORADJUSTMENT *pca, POINTL *pptlHTOrg,
    RECTL *prclDst, RECTL *prclSrc, POINTL *pptlMask, ULONG iMode);

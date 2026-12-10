// ATI Rage 128 64x64 monochrome hardware cursor (2-bit AND/XOR with invert support).
#include "r128disp.h"

#define R128_CURSOR_DIM     64u
#define R128_CURSOR_STRIDE  16u // 8 bytes AND mask + 8 bytes XOR mask per scanline
#define R128_CURSOR_BYTES   (R128_CURSOR_DIM * R128_CURSOR_STRIDE) // 1024 bytes

static VOID R128WriteCursorVram(PR128_PDEV ppdev, const BYTE *src) {
    const ULONG *src32 = (const ULONG *)src;
    ULONG dstBase = (ULONG)ppdev->pvVram + ppdev->ulCursorOffset;
    ULONG i;

    if (ppdev->bBusLittleEndian) {
        volatile ULONG *dst32 = (volatile ULONG *)dstBase;
        for (i = 0; i < R128_CURSOR_BYTES / 4u; i++) {
            dst32[i] = src32[i];
        }
    } else {
        for (i = 0; i < R128_CURSOR_BYTES / 4u; i++) {
            ULONG w = src32[i];
            ULONG a = (dstBase + i * 4u) ^ 4u;
            __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(w), "r"(a));
        }
    }
    __asm__ __volatile__("eieio" ::: "memory");
}

static VOID R128SetCursorEnable(PR128_PDEV ppdev, BOOL enable) {
    ULONG crtcGen;
    if (ppdev->pvMmio == NULL) {
        return;
    }
    crtcGen = R128MmioRead32(ppdev, R128_CRTC_GEN_CNTL);
    crtcGen &= ~R128_CRTC_CUR_MODE_MASK; // Mode 0 = 2-bit mono AND/XOR cursor
    if (enable) {
        crtcGen |= R128_CRTC_CUR_EN;
    } else {
        crtcGen &= ~R128_CRTC_CUR_EN;
    }
    R128MmioWrite32(ppdev, R128_CRTC_GEN_CNTL, crtcGen);
    ppdev->bCursorVisible = enable;
}

VOID R128InitPointer(PR128_PDEV ppdev) {
    ULONG fbBytes;

    ppdev->bCursorEnabled = FALSE;
    ppdev->bCursorVisible = FALSE;
    ppdev->ulCursorOffset = 0;
    ppdev->xCursorHot = 0;
    ppdev->yCursorHot = 0;

    if (ppdev->pvMmio == NULL || ppdev->pvVram == NULL) {
        return;
    }

    fbBytes = (ULONG)ppdev->lDelta * ppdev->cyScreen;
    if (ppdev->cbVram < fbBytes + 0x1000u) {
        return;
    }

    // Reserve the last 4 KB page of mapped VRAM for the 1 KB hardware cursor bitmap.
    ppdev->ulCursorOffset = (ppdev->cbVram - 0x1000u) & ~0xFFFu;

    R128SetCursorEnable(ppdev, FALSE);
    R128MmioWrite32(ppdev, R128_CUR_CLR0, 0x00000000u); // Black
    R128MmioWrite32(ppdev, R128_CUR_CLR1, 0x00FFFFFFu); // White
    ppdev->bCursorEnabled = TRUE;
}

VOID R128HidePointer(PR128_PDEV ppdev) {
    if (ppdev->bCursorVisible) {
        R128SetCursorEnable(ppdev, FALSE);
    }
}

static VOID R128SetCursorPos(PR128_PDEV ppdev, LONG x, LONG y) {
    ULONG xoff, yoff, xpos, ypos;

    if (x <= -(LONG)R128_CURSOR_DIM || y <= -(LONG)R128_CURSOR_DIM ||
        x >= (LONG)ppdev->cxScreen || y >= (LONG)ppdev->cyScreen) {
        R128HidePointer(ppdev);
        return;
    }

    if (x < 0) {
        xoff = (ULONG)(-x);
        xpos = 0;
    } else {
        xoff = 0;
        xpos = (ULONG)x;
    }
    if (y < 0) {
        yoff = (ULONG)(-y);
        ypos = 0;
    } else {
        yoff = 0;
        ypos = (ULONG)y;
    }
    if (xoff >= R128_CURSOR_DIM) xoff = R128_CURSOR_DIM - 1u;
    if (yoff >= R128_CURSOR_DIM) yoff = R128_CURSOR_DIM - 1u;

    // Hold R128_CUR_LOCK until R128_CUR_OFFSET is written so all three latch atomically.
    R128MmioWrite32(ppdev, R128_CUR_HORZ_VERT_OFF, R128_CUR_LOCK | (xoff << 16) | yoff);
    R128MmioWrite32(ppdev, R128_CUR_HORZ_VERT_POSN, R128_CUR_LOCK | (xpos << 16) | ypos);
    R128MmioWrite32(ppdev, R128_CUR_OFFSET, ppdev->ulCursorOffset + yoff * R128_CURSOR_STRIDE);

    if (!ppdev->bCursorVisible) {
        R128SetCursorEnable(ppdev, TRUE);
    }
}

VOID APIENTRY DrvMovePointer(
    SURFOBJ *pso,
    LONG     x,
    LONG     y,
    RECTL   *prcl
    )
{
    PR128_PDEV ppdev = (PR128_PDEV)pso->dhpdev;

    (VOID)prcl;
    if (ppdev == NULL || !ppdev->bCursorEnabled) {
        return;
    }

    if (x == -1) {
        R128HidePointer(ppdev);
        return;
    }

    R128SetCursorPos(ppdev, x - ppdev->xCursorHot, y - ppdev->yCursorHot);
}

ULONG APIENTRY DrvSetPointerShape(
    SURFOBJ  *pso,
    SURFOBJ  *psoMask,
    SURFOBJ  *psoColor,
    XLATEOBJ *pxlo,
    LONG      xHot,
    LONG      yHot,
    LONG      x,
    LONG      y,
    RECTL    *prcl,
    FLONG     fl
    )
{
    PR128_PDEV ppdev = (PR128_PDEV)pso->dhpdev;
    BYTE curBuf[R128_CURSOR_BYTES];
    LONG cx, cy, row, fullBytes, remBits;
    BYTE remMask;
    const BYTE *srcAnd, *srcXor;
    LONG srcDelta;

    (VOID)pxlo;
    (VOID)prcl;

    if (ppdev == NULL || !ppdev->bCursorEnabled) {
        return SPS_DECLINE;
    }

    if (psoColor != NULL || psoMask == NULL || (fl & SPS_CHANGE) == 0) {
        R128HidePointer(ppdev);
        return SPS_DECLINE;
    }

    cx = psoMask->sizlBitmap.cx;
    cy = psoMask->sizlBitmap.cy >> 1;
    if (cx <= 0 || cy <= 0 || cx > (LONG)R128_CURSOR_DIM || cy > (LONG)R128_CURSOR_DIM ||
        psoMask->iBitmapFormat != BMF_1BPP) {
        R128HidePointer(ppdev);
        return SPS_DECLINE;
    }

    // Initialize entire 64x64 cursor to transparent (AND=1, XOR=0).
    for (row = 0; row < (LONG)R128_CURSOR_DIM; row++) {
        BYTE *andRow = &curBuf[row * R128_CURSOR_STRIDE];
        BYTE *xorRow = andRow + 8;
        memset(andRow, 0xFF, 8);
        memset(xorRow, 0x00, 8);
    }

    srcDelta = psoMask->lDelta;
    srcAnd = (const BYTE *)psoMask->pvScan0;
    srcXor = srcAnd + cy * srcDelta;
    fullBytes = cx >> 3;
    remBits = cx & 7;
    remMask = (remBits != 0) ? (BYTE)(0xFFu << (8 - remBits)) : 0;

    for (row = 0; row < cy; row++) {
        BYTE *andRow = &curBuf[row * R128_CURSOR_STRIDE];
        BYTE *xorRow = andRow + 8;
        if (fullBytes > 0) {
            memcpy(andRow, srcAnd, (size_t)fullBytes);
            memcpy(xorRow, srcXor, (size_t)fullBytes);
        }
        if (remBits != 0) {
            andRow[fullBytes] = (BYTE)((srcAnd[fullBytes] & remMask) | (~remMask));
            xorRow[fullBytes] = (BYTE)(srcXor[fullBytes] & remMask);
        }
        srcAnd += srcDelta;
        srcXor += srcDelta;
    }

    // Hide while updating VRAM so no half-written bitmap flashes on screen.
    R128SetCursorEnable(ppdev, FALSE);
    R128WriteCursorVram(ppdev, curBuf);
    R128MmioWrite32(ppdev, R128_CUR_CLR0, 0x00000000u);
    R128MmioWrite32(ppdev, R128_CUR_CLR1, 0x00FFFFFFu);

    ppdev->xCursorHot = xHot;
    ppdev->yCursorHot = yHot;

    if (x != -1) {
        R128SetCursorPos(ppdev, x - xHot, y - yHot);
    }

    return SPS_ACCEPT_NOEXCLUDE;
}

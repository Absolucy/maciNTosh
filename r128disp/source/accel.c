// ATI Rage 128 2D hardware acceleration and endian-safe shadow-to-VRAM flushing.
#include "r128disp.h"

static ULONG R128MmioRead32(PR128_PDEV ppdev, ULONG Offset) {
    ULONG addr = (ULONG)ppdev->pvMmio + Offset;
    ULONG val;
    if (ppdev->bBusLittleEndian) {
        __asm__ __volatile__("lwz %0, 0(%1) ; sync" : "=r"(val) : "b"(addr) : "memory");
        return val;
    }
    addr ^= 4u;
    __asm__ __volatile__("lwbrx %0, 0, %1 ; sync" : "=r"(val) : "r"(addr) : "memory");
    return val;
}

static VOID R128MmioWrite32(PR128_PDEV ppdev, ULONG Offset, ULONG Value) {
    ULONG addr = (ULONG)ppdev->pvMmio + Offset;
    if (ppdev->bBusLittleEndian) {
        __asm__ __volatile__("stw %0, 0(%1) ; eieio" : : "r"(Value), "b"(addr) : "memory");
        return;
    }
    addr ^= 4u;
    __asm__ __volatile__("stwbrx %0, 0, %1 ; eieio" : : "r"(Value), "r"(addr) : "memory");
}

static VOID R128WaitFifo(PR128_PDEV ppdev, ULONG Entries) {
    ULONG i;
    if (ppdev->pvMmio == NULL) {
        return;
    }
    for (i = 0; i < 100000u; i++) {
        if ((R128MmioRead32(ppdev, R128_GUI_STAT) & R128_GUI_FIFOCNT_MASK) >= Entries) {
            return;
        }
    }
}

VOID R128WaitIdle(PR128_PDEV ppdev) {
    ULONG i;
    if (ppdev->pvMmio == NULL || !ppdev->bHwBusy) {
        return;
    }

    R128WaitFifo(ppdev, 64u);
    for (i = 0; i < 200000u; i++) {
        if ((R128MmioRead32(ppdev, R128_GUI_STAT) & R128_GUI_ACTIVE) == 0) {
            break;
        }
    }

    // Flush the Rage 128 2D pixel cache so CPU VRAM accesses and CRTC see 2D results.
    R128MmioWrite32(ppdev, R128_PC_NGUI_CTLSTAT,
        R128MmioRead32(ppdev, R128_PC_NGUI_CTLSTAT) | R128_PC_FLUSH_ALL);
    for (i = 0; i < 10000u; i++) {
        if ((R128MmioRead32(ppdev, R128_PC_NGUI_CTLSTAT) & R128_PC_BUSY) == 0) {
            break;
        }
    }

    ppdev->bHwBusy = FALSE;
}

VOID R128HwInit(PR128_PDEV ppdev) {
    if (ppdev->pvMmio == NULL || !ppdev->bAccelEnabled) {
        return;
    }
    R128WaitFifo(ppdev, 8u);
    R128MmioWrite32(ppdev, R128_DEFAULT_OFFSET, 0);
    R128MmioWrite32(ppdev, R128_DEFAULT_PITCH, ppdev->cxScreen >> 3);
    R128MmioWrite32(ppdev, R128_DEFAULT_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
    R128MmioWrite32(ppdev, R128_SC_TOP_LEFT, 0x00000000u);
    R128MmioWrite32(ppdev, R128_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
    R128MmioWrite32(ppdev, R128_DP_WRITE_MASK, 0xFFFFFFFFu);
    R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
    ppdev->bHwBusy = FALSE;
}

static BOOL R128ClampRect(PR128_PDEV ppdev, const RECTL *in, RECTL *out) {
    LONG l = in->left;
    LONG t = in->top;
    LONG r = in->right;
    LONG b = in->bottom;
    if (l < 0) l = 0;
    if (t < 0) t = 0;
    if (r > (LONG)ppdev->cxScreen) r = (LONG)ppdev->cxScreen;
    if (b > (LONG)ppdev->cyScreen) b = (LONG)ppdev->cyScreen;
    if (l >= r || t >= b) {
        return FALSE;
    }
    out->left = l;
    out->top = t;
    out->right = r;
    out->bottom = b;
    return TRUE;
}

static BOOL R128IntersectRect(const RECTL *a, const RECTL *b, RECTL *out) {
    out->left = (a->left > b->left) ? a->left : b->left;
    out->top = (a->top > b->top) ? a->top : b->top;
    out->right = (a->right < b->right) ? a->right : b->right;
    out->bottom = (a->bottom < b->bottom) ? a->bottom : b->bottom;
    return (out->left < out->right && out->top < out->bottom);
}

// Copy a rectangular region from cached shadow RAM to linear VRAM, strictly honoring
// lDelta and handling Mac99 big-endian bus + MSR_LE address swizzling.
VOID R128FlushRect(PR128_PDEV ppdev, const RECTL *prcl) {
    RECTL rc;
    LONG y, h, w;
    LONG stride = ppdev->lDelta;

    if (ppdev->pvVram == NULL || ppdev->pvShadow == NULL || prcl == NULL) {
        return;
    }
    if (!R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }

    if (ppdev->bHwBusy) {
        R128WaitIdle(ppdev);
    }

    w = rc.right - rc.left;
    h = rc.bottom - rc.top;

    if (ppdev->ulBitCount == 32u) {
        ULONG rowOff = (ULONG)rc.top * (ULONG)stride + (ULONG)rc.left * 4u;
        if (ppdev->bBusLittleEndian) {
            for (y = 0; y < h; y++) {
                const ULONG *src = (const ULONG *)(ppdev->pvShadow + rowOff);
                volatile ULONG *dst = (volatile ULONG *)(ppdev->pvVram + rowOff);
                LONG x;
                for (x = 0; x < w; x++) {
                    dst[x] = src[x];
                }
                rowOff += (ULONG)stride;
            }
        } else {
            for (y = 0; y < h; y++) {
                const ULONG *src = (const ULONG *)(ppdev->pvShadow + rowOff);
                ULONG dstBase = (ULONG)ppdev->pvVram + rowOff;
                LONG x = 0;
                for (; x + 1 < w; x += 2) {
                    ULONG p0 = src[x];
                    ULONG p1 = src[x + 1];
                    ULONG a0 = (dstBase + (ULONG)x * 4u) ^ 4u;
                    ULONG a1 = (dstBase + (ULONG)(x + 1) * 4u) ^ 4u;
                    __asm__ __volatile__(
                        "stwbrx %0, 0, %1\n\t"
                        "stwbrx %2, 0, %3"
                        : : "r"(p0), "r"(a0), "r"(p1), "r"(a1));
                }
                if (x < w) {
                    ULONG p0 = src[x];
                    ULONG a0 = (dstBase + (ULONG)x * 4u) ^ 4u;
                    __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(p0), "r"(a0));
                }
                rowOff += (ULONG)stride;
            }
        }
    } else {
        // 16bpp RGB565
        ULONG rowOff = (ULONG)rc.top * (ULONG)stride + (ULONG)rc.left * 2u;
        if (ppdev->bBusLittleEndian) {
            for (y = 0; y < h; y++) {
                const USHORT *src = (const USHORT *)(ppdev->pvShadow + rowOff);
                volatile USHORT *dst = (volatile USHORT *)(ppdev->pvVram + rowOff);
                LONG x;
                for (x = 0; x < w; x++) {
                    dst[x] = src[x];
                }
                rowOff += (ULONG)stride;
            }
        } else {
            for (y = 0; y < h; y++) {
                const USHORT *src = (const USHORT *)(ppdev->pvShadow + rowOff);
                ULONG dstBase = (ULONG)ppdev->pvVram + rowOff;
                LONG x = 0;
                // Align to 4-byte boundary then write 2 pixels per stwbrx when aligned.
                if (x < w && ((dstBase & 2u) != 0)) {
                    USHORT p = src[x];
                    ULONG a = dstBase ^ 6u;
                    __asm__ __volatile__("sthbrx %0, 0, %1" : : "r"(p), "r"(a));
                    x++;
                }
                for (; x + 1 < w; x += 2) {
                    ULONG p0 = src[x];
                    ULONG p1 = src[x + 1];
                    // Native LE VRAM expects p0 at +0..+1, p1 at +2..+3.
                    // stwbrx writes bits 7:0 to +0, 15:8 to +1, 23:16 to +2, 31:24 to +3.
                    ULONG pair = p0 | (p1 << 16);
                    ULONG a = (dstBase + (ULONG)x * 2u) ^ 4u;
                    __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(pair), "r"(a));
                }
                if (x < w) {
                    USHORT p = src[x];
                    ULONG a = (dstBase + (ULONG)x * 2u) ^ 6u;
                    __asm__ __volatile__("sthbrx %0, 0, %1" : : "r"(p), "r"(a));
                }
                rowOff += (ULONG)stride;
            }
        }
    }

    __asm__ __volatile__("eieio" ::: "memory");
}

typedef struct _R128_CLIP_ENUM {
    ULONG c;
    RECTL arcl[16];
} R128_CLIP_ENUM;

VOID R128FlushClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prcl) {
    RECTL rc;
    if (prcl == NULL || !R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        R128FlushRect(ppdev, &rc);
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            R128FlushRect(ppdev, &clipped);
        }
        return;
    }
    {
        R128_CLIP_ENUM ce;
        BOOL more;
        CLIPOBJ_cEnumStart(pco, FALSE, CT_RECTANGLES, CD_ANY, 0);
        do {
            ULONG i;
            more = CLIPOBJ_bEnum(pco, sizeof(ce), (ULONG *)&ce);
            for (i = 0; i < ce.c; i++) {
                RECTL clipped;
                if (R128IntersectRect(&rc, &ce.arcl[i], &clipped)) {
                    R128FlushRect(ppdev, &clipped);
                }
            }
        } while (more);
    }
}

VOID R128HwSolidFillRect(PR128_PDEV ppdev, const RECTL *prcl, ULONG color) {
    RECTL rc;
    ULONG gmc, w, h;

    if (!R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (!ppdev->bAccelEnabled || ppdev->pvMmio == NULL) {
        R128FlushRect(ppdev, &rc);
        return;
    }

    w = (ULONG)(rc.right - rc.left);
    h = (ULONG)(rc.bottom - rc.top);

    gmc = R128_GMC_BRUSH_SOLID_COLOR |
          ppdev->ulDstDataType |
          R128_GMC_ROP3_PATCOPY |
          R128_GMC_CLR_CMP_CNTL_DIS |
          R128_GMC_AUX_CLIP_DIS;

    R128WaitFifo(ppdev, 5u);
    R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
    R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, color);
    R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
    R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)rc.top << 16) | ((ULONG)rc.left & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH, (h << 16) | (w & 0x3FFFu));
    ppdev->bHwBusy = TRUE;
}

VOID R128HwSolidFillClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prcl, ULONG color) {
    RECTL rc;
    if (prcl == NULL || !R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        R128HwSolidFillRect(ppdev, &rc, color);
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            R128HwSolidFillRect(ppdev, &clipped, color);
        }
        return;
    }
    {
        R128_CLIP_ENUM ce;
        BOOL more;
        CLIPOBJ_cEnumStart(pco, FALSE, CT_RECTANGLES, CD_ANY, 0);
        do {
            ULONG i;
            more = CLIPOBJ_bEnum(pco, sizeof(ce), (ULONG *)&ce);
            for (i = 0; i < ce.c; i++) {
                RECTL clipped;
                if (R128IntersectRect(&rc, &ce.arcl[i], &clipped)) {
                    R128HwSolidFillRect(ppdev, &clipped, color);
                }
            }
        } while (more);
    }
}

VOID R128HwScreenBlitRect(PR128_PDEV ppdev, const RECTL *prclDst, LONG srcX, LONG srcY) {
    RECTL rc;
    ULONG w, h, gmc, dpCntl = 0;
    LONG sx, sy, dx, dy;

    if (!R128ClampRect(ppdev, prclDst, &rc)) {
        return;
    }
    sx = srcX + (rc.left - prclDst->left);
    sy = srcY + (rc.top - prclDst->top);
    w = (ULONG)(rc.right - rc.left);
    h = (ULONG)(rc.bottom - rc.top);

    if (sx < 0 || sy < 0 ||
        sx + (LONG)w > (LONG)ppdev->cxScreen ||
        sy + (LONG)h > (LONG)ppdev->cyScreen ||
        !ppdev->bAccelEnabled || ppdev->pvMmio == NULL) {
        R128FlushRect(ppdev, &rc);
        return;
    }

    // Choose copy direction for overlapping screen-to-screen blits (scrolling / dragging).
    dx = rc.left;
    dy = rc.top;
    if (dx <= sx) {
        dpCntl |= R128_DST_X_LEFT_TO_RIGHT;
    } else {
        sx += (LONG)w - 1;
        dx += (LONG)w - 1;
    }
    if (dy <= sy) {
        dpCntl |= R128_DST_Y_TOP_TO_BOTTOM;
    } else {
        sy += (LONG)h - 1;
        dy += (LONG)h - 1;
    }

    gmc = R128_GMC_BRUSH_NONE |
          ppdev->ulDstDataType |
          R128_GMC_SRC_DATATYPE_COLOR |
          R128_GMC_ROP3_SRCCOPY |
          R128_GMC_DP_SRC_RECT |
          R128_GMC_CLR_CMP_CNTL_DIS |
          R128_GMC_AUX_CLIP_DIS;

    R128WaitFifo(ppdev, 5u);
    R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
    R128MmioWrite32(ppdev, R128_DP_CNTL, dpCntl);
    R128MmioWrite32(ppdev, R128_SRC_Y_X, ((ULONG)sy << 16) | ((ULONG)sx & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)dy << 16) | ((ULONG)dx & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH, (h << 16) | (w & 0x3FFFu));
    ppdev->bHwBusy = TRUE;
}

VOID R128HwScreenBlitClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prclDst, const POINTL *pptlSrc) {
    RECTL rc;
    LONG offX, offY;

    if (prclDst == NULL || pptlSrc == NULL || !R128ClampRect(ppdev, prclDst, &rc)) {
        return;
    }
    offX = pptlSrc->x - prclDst->left;
    offY = pptlSrc->y - prclDst->top;

    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        R128HwScreenBlitRect(ppdev, &rc, rc.left + offX, rc.top + offY);
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            R128HwScreenBlitRect(ppdev, &clipped, clipped.left + offX, clipped.top + offY);
        }
        return;
    }
    {
        R128_CLIP_ENUM ce;
        BOOL more;
        // Enumerate in overlap-safe order when copying within the same screen.
        ULONG dir = (offY < 0)
            ? ((offX < 0) ? CD_LEFTUP : CD_RIGHTUP)
            : ((offX < 0) ? CD_LEFTDOWN : CD_RIGHTDOWN);
        CLIPOBJ_cEnumStart(pco, FALSE, CT_RECTANGLES, dir, 0);
        do {
            ULONG i;
            more = CLIPOBJ_bEnum(pco, sizeof(ce), (ULONG *)&ce);
            for (i = 0; i < ce.c; i++) {
                RECTL clipped;
                if (R128IntersectRect(&rc, &ce.arcl[i], &clipped)) {
                    R128HwScreenBlitRect(ppdev, &clipped, clipped.left + offX, clipped.top + offY);
                }
            }
        } while (more);
    }
}

// ATI Rage 128 2D hardware acceleration and endian-safe shadow-to-VRAM flushing.
#include "r128disp.h"

ULONG R128MmioRead32(PR128_PDEV ppdev, ULONG Offset) {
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

VOID R128MmioWrite32(PR128_PDEV ppdev, ULONG Offset, ULONG Value) {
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
    if (ppdev->ulFifoSlots >= Entries) {
        ppdev->ulFifoSlots -= Entries;
        return;
    }
    for (i = 0; i < 100000u; i++) {
        ULONG avail = R128MmioRead32(ppdev, R128_GUI_STAT) & R128_GUI_FIFOCNT_MASK;
        if (avail >= Entries) {
            ppdev->ulFifoSlots = avail - Entries;
            return;
        }
    }
    ppdev->ulFifoSlots = 0;
}

VOID R128WaitIdle(PR128_PDEV ppdev) {
    ULONG i;
    if (ppdev->pvMmio == NULL || !ppdev->bHwBusy) {
        return;
    }

    ppdev->ulFifoSlots = 0;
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
    ppdev->ulFifoSlots = 64u;
}

VOID R128HwInit(PR128_PDEV ppdev) {
    if (ppdev->pvMmio == NULL || !ppdev->bAccelEnabled) {
        return;
    }
    ppdev->ulFifoSlots = 0;
    R128WaitFifo(ppdev, 9u);
    R128MmioWrite32(ppdev, R128_DEFAULT_OFFSET, 0);
    R128MmioWrite32(ppdev, R128_DEFAULT_PITCH, ppdev->cxScreen >> 3);
    R128MmioWrite32(ppdev, R128_AUX_SC_CNTL, 0);
    R128MmioWrite32(ppdev, R128_DEFAULT_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
    R128MmioWrite32(ppdev, R128_SC_TOP_LEFT, 0x00000000u);
    R128MmioWrite32(ppdev, R128_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
    R128MmioWrite32(ppdev, R128_DP_WRITE_MASK, 0xFFFFFFFFu);
    R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
    R128MmioWrite32(ppdev, R128_DP_DATATYPE,
        R128MmioRead32(ppdev, R128_DP_DATATYPE) & ~R128_HOST_BIG_ENDIAN_EN);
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

// Copy a clamped rectangle from cached shadow RAM to linear VRAM without waiting/eieio.
static VOID R128FlushRectNoSync(PR128_PDEV ppdev, const RECTL *rc) {
    LONG y, h, w;
    LONG stride = ppdev->lDelta;

    w = rc->right - rc->left;
    h = rc->bottom - rc->top;

    if (ppdev->ulBitCount == 32u) {
        ULONG rowOff = (ULONG)rc->top * (ULONG)stride + (ULONG)rc->left * 4u;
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
                for (; x + 3 < w; x += 4) {
                    ULONG p0 = src[x];
                    ULONG p1 = src[x + 1];
                    ULONG p2 = src[x + 2];
                    ULONG p3 = src[x + 3];
                    ULONG base = dstBase + (ULONG)x * 4u;
                    ULONG a0 = base ^ 4u;
                    ULONG a1 = (base + 4u) ^ 4u;
                    ULONG a2 = (base + 8u) ^ 4u;
                    ULONG a3 = (base + 12u) ^ 4u;
                    __asm__ __volatile__(
                        "stwbrx %0, 0, %1\n\t"
                        "stwbrx %2, 0, %3"
                        : : "r"(p0), "r"(a0), "r"(p1), "r"(a1));
                    __asm__ __volatile__(
                        "stwbrx %0, 0, %1\n\t"
                        "stwbrx %2, 0, %3"
                        : : "r"(p2), "r"(a2), "r"(p3), "r"(a3));
                }
                for (; x < w; x++) {
                    ULONG p0 = src[x];
                    ULONG a0 = (dstBase + (ULONG)x * 4u) ^ 4u;
                    __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(p0), "r"(a0));
                }
                rowOff += (ULONG)stride;
            }
        }
    } else if (ppdev->ulBitCount == 16u) {
        ULONG rowOff = (ULONG)rc->top * (ULONG)stride + (ULONG)rc->left * 2u;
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
                if (x < w && ((dstBase & 2u) != 0)) {
                    USHORT p = src[x];
                    ULONG a = dstBase ^ 6u;
                    __asm__ __volatile__("sthbrx %0, 0, %1" : : "r"(p), "r"(a));
                    x++;
                }
                for (; x + 1 < w; x += 2) {
                    ULONG p0 = src[x];
                    ULONG p1 = src[x + 1];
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
    } else {
        // 8bpp palettized.
        ULONG rowOff = (ULONG)rc->top * (ULONG)stride + (ULONG)rc->left;
        if (ppdev->bBusLittleEndian) {
            for (y = 0; y < h; y++) {
                const BYTE *src = ppdev->pvShadow + rowOff;
                volatile BYTE *dst = ppdev->pvVram + rowOff;
                LONG x;
                for (x = 0; x < w; x++) {
                    dst[x] = src[x];
                }
                rowOff += (ULONG)stride;
            }
        } else {
            for (y = 0; y < h; y++) {
                const BYTE *src = ppdev->pvShadow + rowOff;
                ULONG dstBase = (ULONG)ppdev->pvVram + rowOff;
                LONG x = 0;
                while (x < w && (((dstBase + (ULONG)x) & 3u) != 0)) {
                    BYTE p = src[x];
                    ULONG a = (dstBase + (ULONG)x) ^ 7u;
                    __asm__ __volatile__("stb %0, 0(%1)" : : "r"(p), "b"(a));
                    x++;
                }
                for (; x + 3 < w; x += 4) {
                    ULONG quad = (ULONG)src[x] |
                                 ((ULONG)src[x + 1] << 8) |
                                 ((ULONG)src[x + 2] << 16) |
                                 ((ULONG)src[x + 3] << 24);
                    ULONG a = (dstBase + (ULONG)x) ^ 4u;
                    __asm__ __volatile__("stwbrx %0, 0, %1" : : "r"(quad), "r"(a));
                }
                for (; x < w; x++) {
                    BYTE p = src[x];
                    ULONG a = (dstBase + (ULONG)x) ^ 7u;
                    __asm__ __volatile__("stb %0, 0(%1)" : : "r"(p), "b"(a));
                }
                rowOff += (ULONG)stride;
            }
        }
    }
}

VOID R128FlushRect(PR128_PDEV ppdev, const RECTL *prcl) {
    RECTL rc;

    if (ppdev->pvVram == NULL || ppdev->pvShadow == NULL || prcl == NULL) {
        return;
    }
    if (!R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (ppdev->bHwBusy) {
        R128WaitIdle(ppdev);
    }
    R128FlushRectNoSync(ppdev, &rc);
    __asm__ __volatile__("eieio" ::: "memory");
}

typedef struct _R128_CLIP_ENUM {
    ULONG c;
    RECTL arcl[16];
} R128_CLIP_ENUM;

VOID R128FlushClipped(PR128_PDEV ppdev, CLIPOBJ *pco, const RECTL *prcl) {
    RECTL rc;
    if (ppdev->pvVram == NULL || ppdev->pvShadow == NULL ||
        prcl == NULL || !R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (ppdev->bHwBusy) {
        R128WaitIdle(ppdev);
    }
    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        R128FlushRectNoSync(ppdev, &rc);
        __asm__ __volatile__("eieio" ::: "memory");
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            R128FlushRectNoSync(ppdev, &clipped);
            __asm__ __volatile__("eieio" ::: "memory");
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
                    R128FlushRectNoSync(ppdev, &clipped);
                }
            }
        } while (more);
        __asm__ __volatile__("eieio" ::: "memory");
    }
}

static VOID R128FlushPixelCache(PR128_PDEV ppdev) {
    // Queue a FIFO-ordered pixel cache flush/invalidate so CRTC scanout sees
    // 2D writes in VRAM instead of leaving them trapped in the 2D pixel cache.
    R128WaitFifo(ppdev, 1u);
    R128MmioWrite32(ppdev, R128_PC_GUI_CTLSTAT, R128_PC_FLUSH_ALL);
}

static VOID R128EmitRect(PR128_PDEV ppdev, const RECTL *rc) {
    ULONG w = (ULONG)(rc->right - rc->left);
    ULONG h = (ULONG)(rc->bottom - rc->top);

    R128WaitFifo(ppdev, 2u);
    R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)rc->top << 16) | ((ULONG)rc->left & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH, (h << 16) | (w & 0x3FFFu));
    ppdev->bHwBusy = TRUE;
}

VOID R128HwSolidFillRopClipped(
    PR128_PDEV   ppdev,
    CLIPOBJ     *pco,
    const RECTL *prcl,
    ULONG        color,
    ULONG        rop3
    )
{
    RECTL rc;
    ULONG gmc;

    if (prcl == NULL || !R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (!ppdev->bAccelEnabled || ppdev->pvMmio == NULL) {
        R128FlushClipped(ppdev, pco, &rc);
        return;
    }

    gmc = R128_GMC_BRUSH_SOLID_COLOR |
          ppdev->ulDstDataType |
          ((rop3 & 0xFFu) << 16) |
          R128_GMC_CLR_CMP_CNTL_DIS |
          R128_GMC_AUX_CLIP_DIS;

    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        R128WaitFifo(ppdev, 5u);
        R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
        R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, color);
        R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
        R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)rc.top << 16) | ((ULONG)rc.left & 0x3FFFu));
        R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH,
            ((ULONG)(rc.bottom - rc.top) << 16) | ((ULONG)(rc.right - rc.left) & 0x3FFFu));
        ppdev->bHwBusy = TRUE;
        R128FlushPixelCache(ppdev);
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            R128WaitFifo(ppdev, 5u);
            R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
            R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, color);
            R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
            R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)clipped.top << 16) | ((ULONG)clipped.left & 0x3FFFu));
            R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH,
                ((ULONG)(clipped.bottom - clipped.top) << 16) | ((ULONG)(clipped.right - clipped.left) & 0x3FFFu));
            ppdev->bHwBusy = TRUE;
            R128FlushPixelCache(ppdev);
        }
        return;
    }
    {
        R128_CLIP_ENUM ce;
        BOOL more, setupDone = FALSE;
        CLIPOBJ_cEnumStart(pco, FALSE, CT_RECTANGLES, CD_ANY, 0);
        do {
            ULONG i;
            more = CLIPOBJ_bEnum(pco, sizeof(ce), (ULONG *)&ce);
            for (i = 0; i < ce.c; i++) {
                RECTL clipped;
                if (R128IntersectRect(&rc, &ce.arcl[i], &clipped)) {
                    if (!setupDone) {
                        R128WaitFifo(ppdev, 3u);
                        R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
                        R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, color);
                        R128MmioWrite32(ppdev, R128_DP_CNTL,
                            R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
                        setupDone = TRUE;
                    }
                    R128EmitRect(ppdev, &clipped);
                }
            }
        } while (more);
        if (setupDone) {
            R128FlushPixelCache(ppdev);
        }
    }
}

VOID R128HwSolidFillRect(PR128_PDEV ppdev, const RECTL *prcl, ULONG color) {
    R128HwSolidFillRopClipped(ppdev, NULL, prcl, color, 0xF0u);
}

static BYTE R128RotRight8(BYTE v, ULONG shift) {
    shift &= 7u;
    if (shift == 0) {
        return v;
    }
    return (BYTE)((v >> shift) | (v << (8u - shift)));
}

VOID R128HwMonoPatternFillClipped(
    PR128_PDEV         ppdev,
    CLIPOBJ           *pco,
    const RECTL       *prcl,
    const R128_RBRUSH *prb,
    const POINTL      *pptlBrush,
    ULONG              rop3
    )
{
    RECTL rc;
    ULONG origX, origY, r, pat0, pat1, gmc;
    BYTE rows[8];

    if (prcl == NULL || prb == NULL || !R128ClampRect(ppdev, prcl, &rc)) {
        return;
    }
    if (!ppdev->bAccelEnabled || ppdev->pvMmio == NULL) {
        R128FlushClipped(ppdev, pco, &rc);
        return;
    }

    origX = (pptlBrush != NULL) ? ((ULONG)pptlBrush->x & 7u) : 0u;
    origY = (pptlBrush != NULL) ? ((ULONG)pptlBrush->y & 7u) : 0u;
    for (r = 0; r < 8u; r++) {
        rows[r] = R128RotRight8(prb->ajPattern[(r - origY) & 7u], origX);
    }
    pat0 = (ULONG)rows[0] | ((ULONG)rows[1] << 8) | ((ULONG)rows[2] << 16) | ((ULONG)rows[3] << 24);
    pat1 = (ULONG)rows[4] | ((ULONG)rows[5] << 8) | ((ULONG)rows[6] << 16) | ((ULONG)rows[7] << 24);

    gmc = R128_GMC_BRUSH_8X8_MONO_FG_BG |
          ppdev->ulDstDataType |
          R128_GMC_BYTE_MSB_TO_LSB |
          ((rop3 & 0xFFu) << 16) |
          R128_GMC_CLR_CMP_CNTL_DIS |
          R128_GMC_AUX_CLIP_DIS;

    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        R128WaitFifo(ppdev, 9u);
        R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
        R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, prb->ulForeColor);
        R128MmioWrite32(ppdev, R128_DP_BRUSH_BKGD_CLR, prb->ulBackColor);
        R128MmioWrite32(ppdev, R128_BRUSH_DATA0, pat0);
        R128MmioWrite32(ppdev, R128_BRUSH_DATA1, pat1);
        R128MmioWrite32(ppdev, R128_BRUSH_Y_X, 0);
        R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
        R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)rc.top << 16) | ((ULONG)rc.left & 0x3FFFu));
        R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH,
            ((ULONG)(rc.bottom - rc.top) << 16) | ((ULONG)(rc.right - rc.left) & 0x3FFFu));
        ppdev->bHwBusy = TRUE;
        R128FlushPixelCache(ppdev);
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            R128WaitFifo(ppdev, 9u);
            R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
            R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, prb->ulForeColor);
            R128MmioWrite32(ppdev, R128_DP_BRUSH_BKGD_CLR, prb->ulBackColor);
            R128MmioWrite32(ppdev, R128_BRUSH_DATA0, pat0);
            R128MmioWrite32(ppdev, R128_BRUSH_DATA1, pat1);
            R128MmioWrite32(ppdev, R128_BRUSH_Y_X, 0);
            R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
            R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)clipped.top << 16) | ((ULONG)clipped.left & 0x3FFFu));
            R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH,
                ((ULONG)(clipped.bottom - clipped.top) << 16) | ((ULONG)(clipped.right - clipped.left) & 0x3FFFu));
            ppdev->bHwBusy = TRUE;
            R128FlushPixelCache(ppdev);
        }
        return;
    }
    {
        R128_CLIP_ENUM ce;
        BOOL more, setupDone = FALSE;
        CLIPOBJ_cEnumStart(pco, FALSE, CT_RECTANGLES, CD_ANY, 0);
        do {
            ULONG i;
            more = CLIPOBJ_bEnum(pco, sizeof(ce), (ULONG *)&ce);
            for (i = 0; i < ce.c; i++) {
                RECTL clipped;
                if (R128IntersectRect(&rc, &ce.arcl[i], &clipped)) {
                    if (!setupDone) {
                        R128WaitFifo(ppdev, 7u);
                        R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
                        R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, prb->ulForeColor);
                        R128MmioWrite32(ppdev, R128_DP_BRUSH_BKGD_CLR, prb->ulBackColor);
                        R128MmioWrite32(ppdev, R128_BRUSH_DATA0, pat0);
                        R128MmioWrite32(ppdev, R128_BRUSH_DATA1, pat1);
                        R128MmioWrite32(ppdev, R128_BRUSH_Y_X, 0);
                        R128MmioWrite32(ppdev, R128_DP_CNTL,
                            R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
                        setupDone = TRUE;
                    }
                    R128EmitRect(ppdev, &clipped);
                }
            }
        } while (more);
        if (setupDone) {
            R128FlushPixelCache(ppdev);
        }
    }
}

static VOID R128SetupScreenBlit(
    PR128_PDEV ppdev,
    ULONG      gmc,
    ULONG      dpCntl,
    ULONG      solidColor,
    BOOL       useSolidBrush
    )
{
    if (useSolidBrush) {
        R128WaitFifo(ppdev, 3u);
        R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
        R128MmioWrite32(ppdev, R128_DP_BRUSH_FRGD_CLR, solidColor);
        R128MmioWrite32(ppdev, R128_DP_CNTL, dpCntl);
    } else {
        R128WaitFifo(ppdev, 2u);
        R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
        R128MmioWrite32(ppdev, R128_DP_CNTL, dpCntl);
    }
}

static VOID R128EmitScreenBlitRect(
    PR128_PDEV   ppdev,
    const RECTL *rc,
    LONG         offX,
    LONG         offY,
    ULONG        dpCntl
    )
{
    LONG sx = rc->left + offX;
    LONG sy = rc->top + offY;
    LONG dx = rc->left;
    LONG dy = rc->top;
    ULONG w = (ULONG)(rc->right - rc->left);
    ULONG h = (ULONG)(rc->bottom - rc->top);

    if ((dpCntl & R128_DST_X_LEFT_TO_RIGHT) == 0) {
        sx += (LONG)w - 1;
        dx += (LONG)w - 1;
    }
    if ((dpCntl & R128_DST_Y_TOP_TO_BOTTOM) == 0) {
        sy += (LONG)h - 1;
        dy += (LONG)h - 1;
    }

    R128WaitFifo(ppdev, 3u);
    R128MmioWrite32(ppdev, R128_SRC_Y_X, ((ULONG)sy << 16) | ((ULONG)sx & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_Y_X, ((ULONG)dy << 16) | ((ULONG)dx & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH, (h << 16) | (w & 0x3FFFu));
    ppdev->bHwBusy = TRUE;
}

VOID R128HwScreenBlitRopClipped(
    PR128_PDEV    ppdev,
    CLIPOBJ      *pco,
    const RECTL  *prclDst,
    const POINTL *pptlSrc,
    ULONG         rop3,
    ULONG         solidColor,
    BOOL          useSolidBrush
    )
{
    RECTL rc;
    LONG offX, offY;
    ULONG dpCntl = 0, gmc;

    if (prclDst == NULL || pptlSrc == NULL || !R128ClampRect(ppdev, prclDst, &rc)) {
        return;
    }
    if (!ppdev->bAccelEnabled || ppdev->pvMmio == NULL) {
        R128FlushClipped(ppdev, pco, &rc);
        return;
    }

    offX = pptlSrc->x - prclDst->left;
    offY = pptlSrc->y - prclDst->top;

    // Copy direction depends only on sign of (dst - src) == (-offX, -offY), constant across clip rects.
    if (offX >= 0) {
        dpCntl |= R128_DST_X_LEFT_TO_RIGHT;
    }
    if (offY >= 0) {
        dpCntl |= R128_DST_Y_TOP_TO_BOTTOM;
    }

    gmc = (useSolidBrush ? R128_GMC_BRUSH_SOLID_COLOR : R128_GMC_BRUSH_NONE) |
          ppdev->ulDstDataType |
          R128_GMC_SRC_DATATYPE_COLOR |
          ((rop3 & 0xFFu) << 16) |
          R128_GMC_DP_SRC_RECT |
          R128_GMC_CLR_CMP_CNTL_DIS |
          R128_GMC_AUX_CLIP_DIS;

    if (pco == NULL || pco->iDComplexity == DC_TRIVIAL) {
        LONG sx = rc.left + offX;
        LONG sy = rc.top + offY;
        if (sx < 0 || sy < 0 ||
            sx + (rc.right - rc.left) > (LONG)ppdev->cxScreen ||
            sy + (rc.bottom - rc.top) > (LONG)ppdev->cyScreen) {
            R128FlushRect(ppdev, &rc);
            return;
        }
        R128SetupScreenBlit(ppdev, gmc, dpCntl, solidColor, useSolidBrush);
        R128EmitScreenBlitRect(ppdev, &rc, offX, offY, dpCntl);
        R128FlushPixelCache(ppdev);
        return;
    }
    if (pco->iDComplexity == DC_RECT) {
        RECTL clipped;
        if (R128IntersectRect(&rc, &pco->rclBounds, &clipped)) {
            LONG sx = clipped.left + offX;
            LONG sy = clipped.top + offY;
            if (sx < 0 || sy < 0 ||
                sx + (clipped.right - clipped.left) > (LONG)ppdev->cxScreen ||
                sy + (clipped.bottom - clipped.top) > (LONG)ppdev->cyScreen) {
                R128FlushRect(ppdev, &clipped);
                return;
            }
            R128SetupScreenBlit(ppdev, gmc, dpCntl, solidColor, useSolidBrush);
            R128EmitScreenBlitRect(ppdev, &clipped, offX, offY, dpCntl);
            R128FlushPixelCache(ppdev);
        }
        return;
    }
    {
        R128_CLIP_ENUM ce;
        BOOL more, setupDone = FALSE;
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
                    LONG sx = clipped.left + offX;
                    LONG sy = clipped.top + offY;
                    if (sx < 0 || sy < 0 ||
                        sx + (clipped.right - clipped.left) > (LONG)ppdev->cxScreen ||
                        sy + (clipped.bottom - clipped.top) > (LONG)ppdev->cyScreen) {
                        R128FlushRect(ppdev, &clipped);
                        setupDone = FALSE;
                        continue;
                    }
                    if (!setupDone) {
                        R128SetupScreenBlit(ppdev, gmc, dpCntl, solidColor, useSolidBrush);
                        setupDone = TRUE;
                    }
                    R128EmitScreenBlitRect(ppdev, &clipped, offX, offY, dpCntl);
                }
            }
        } while (more);
        if (ppdev->bHwBusy) {
            R128FlushPixelCache(ppdev);
        }
    }
}

static VOID R128SetupHostDataMono(PR128_PDEV ppdev, ULONG foreColor) {
    ULONG gmc = R128_GMC_DST_CLIPPING |
                R128_GMC_BRUSH_NONE |
                ppdev->ulDstDataType |
                R128_GMC_SRC_DATATYPE_MONO_FG_LA |
                R128_GMC_BYTE_MSB_TO_LSB |
                R128_GMC_ROP3_SRCCOPY |
                R128_GMC_DP_SRC_HOST_DATA |
                R128_GMC_CLR_CMP_CNTL_DIS |
                R128_GMC_AUX_CLIP_DIS;

    R128WaitFifo(ppdev, 3u);
    R128MmioWrite32(ppdev, R128_DP_GUI_MASTER_CNTL, gmc);
    R128MmioWrite32(ppdev, R128_DP_SRC_FRGD_CLR, foreColor);
    R128MmioWrite32(ppdev, R128_DP_CNTL, R128_DST_X_LEFT_TO_RIGHT | R128_DST_Y_TOP_TO_BOTTOM);
}

static VOID R128BlitGlyphHostData(
    PR128_PDEV   ppdev,
    const BYTE  *bits,
    LONG         gx,
    LONG         gy,
    LONG         gw,
    LONG         gh,
    const RECTL *sc
    )
{
    ULONG rowBytes = (ULONG)((gw + 7) >> 3);
    ULONG dwordsPerRow = (ULONG)((gw + 31) >> 5);
    ULONG paddedW = dwordsPerRow * 32u;
    LONG skipTop = (sc->top > gy) ? (sc->top - gy) : 0;
    LONG visH = sc->bottom - sc->top;
    ULONG totalDwords = (ULONG)visH * dwordsPerRow;
    ULONG sent = 0, bufCount = 0;
    ULONG buf[8];
    LONG row;
    const BYTE *srcRow = bits + skipTop * (LONG)rowBytes;

    R128WaitFifo(ppdev, 4u);
    R128MmioWrite32(ppdev, R128_SC_TOP_LEFT,
        ((ULONG)sc->top << 16) | ((ULONG)sc->left & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_SC_BOTTOM_RIGHT,
        ((ULONG)(sc->bottom - 1) << 16) | ((ULONG)(sc->right - 1) & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_Y_X,
        ((ULONG)sc->top << 16) | ((ULONG)gx & 0x3FFFu));
    R128MmioWrite32(ppdev, R128_DST_HEIGHT_WIDTH,
        ((ULONG)visH << 16) | (paddedW & 0x3FFFu));

    for (row = 0; row < visH; row++) {
        ULONG d;
        for (d = 0; d < dwordsPerRow; d++) {
            ULONG byteOff = d * 4u;
            ULONG rem = rowBytes - byteOff;
            ULONG word;

            if (rem >= 4u) {
                word = (ULONG)srcRow[byteOff] |
                       ((ULONG)srcRow[byteOff + 1u] << 8) |
                       ((ULONG)srcRow[byteOff + 2u] << 16) |
                       ((ULONG)srcRow[byteOff + 3u] << 24);
            } else {
                word = (ULONG)srcRow[byteOff];
                if (rem > 1u) word |= (ULONG)srcRow[byteOff + 1u] << 8;
                if (rem > 2u) word |= (ULONG)srcRow[byteOff + 2u] << 16;
            }

            buf[bufCount++] = word;
            if (sent + bufCount == totalDwords) {
                ULONG k;
                ULONG reg = R128_HOST_DATA_LAST - (bufCount - 1u) * 4u;
                R128WaitFifo(ppdev, bufCount);
                for (k = 0; k < bufCount; k++) {
                    R128MmioWrite32(ppdev, reg + k * 4u, buf[k]);
                }
                sent += bufCount;
                bufCount = 0;
            } else if (bufCount == 8u) {
                ULONG k;
                R128WaitFifo(ppdev, 8u);
                for (k = 0; k < 8u; k++) {
                    R128MmioWrite32(ppdev, R128_HOST_DATA0 + k * 4u, buf[k]);
                }
                sent += 8u;
                bufCount = 0;
            }
        }
        srcRow += rowBytes;
    }

    ppdev->bHwBusy = TRUE;
}

BOOL R128HwTextOut(
    PR128_PDEV   ppdev,
    STROBJ      *pstro,
    CLIPOBJ     *pco,
    const RECTL *prclOpaque,
    const RECTL *prclExtra,
    ULONG        foreColor,
    ULONG        opaqueColor
    )
{
    RECTL clipRc;

    if (!ppdev->bAccelEnabled || ppdev->pvMmio == NULL) {
        return FALSE;
    }
    if (pco != NULL && pco->iDComplexity == DC_COMPLEX) {
        return FALSE;
    }

    clipRc.left = 0;
    clipRc.top = 0;
    clipRc.right = (LONG)ppdev->cxScreen;
    clipRc.bottom = (LONG)ppdev->cyScreen;
    if (pco != NULL && pco->iDComplexity == DC_RECT) {
        if (!R128IntersectRect(&clipRc, &pco->rclBounds, &clipRc)) {
            return TRUE;
        }
    }

    if (prclOpaque != NULL) {
        R128HwSolidFillRopClipped(ppdev, pco, prclOpaque, opaqueColor, 0xF0u);
    }

    if (pstro != NULL) {
        BOOL more, setupDone = FALSE, scissorChanged = FALSE;
        ULONG ulCharInc = pstro->ulCharInc;

        STROBJ_vEnumStart(pstro);
        do {
            ULONG cGlyphs = 0, i;
            GLYPHPOS *pgp = NULL;
            LONG anchorX = 0, anchorY = 0;

            more = STROBJ_bEnum(pstro, &cGlyphs, &pgp);
            if (cGlyphs == 0 || pgp == NULL) {
                continue;
            }

            anchorX = pgp[0].ptl.x;
            anchorY = pgp[0].ptl.y;

            for (i = 0; i < cGlyphs; i++) {
                GLYPHBITS *pgb;
                LONG gx, gy, gw, gh;
                RECTL glyphRc, sc;

                if (i > 0) {
                    if (ulCharInc != 0) {
                        anchorX += (LONG)ulCharInc;
                    } else {
                        anchorX = pgp[i].ptl.x;
                        anchorY = pgp[i].ptl.y;
                    }
                }

                if (pgp[i].pgdf == NULL || pgp[i].pgdf->pgb == NULL) {
                    continue;
                }
                pgb = pgp[i].pgdf->pgb;
                gw = pgb->sizlBitmap.cx;
                gh = pgb->sizlBitmap.cy;
                if (gw <= 0 || gh <= 0) {
                    continue;
                }

                gx = anchorX + pgb->ptlOrigin.x;
                gy = anchorY + pgb->ptlOrigin.y;
                glyphRc.left = gx;
                glyphRc.top = gy;
                glyphRc.right = gx + gw;
                glyphRc.bottom = gy + gh;

                if (!R128IntersectRect(&glyphRc, &clipRc, &sc)) {
                    continue;
                }

                // Avoid passing negative DST_X or oversized widths to HOST_DATA.
                if (gx < 0 || gw > 512) {
                    R128FlushRect(ppdev, &sc);
                    setupDone = FALSE;
                    continue;
                }

                if (!setupDone) {
                    R128SetupHostDataMono(ppdev, foreColor);
                    setupDone = TRUE;
                }
                R128BlitGlyphHostData(ppdev, pgb->aj, gx, gy, gw, gh, &sc);
                scissorChanged = TRUE;
            }
        } while (more);

        if (scissorChanged) {
            R128WaitFifo(ppdev, 2u);
            R128MmioWrite32(ppdev, R128_SC_TOP_LEFT, 0x00000000u);
            R128MmioWrite32(ppdev, R128_SC_BOTTOM_RIGHT, 0x1FFF1FFFu);
            R128FlushPixelCache(ppdev);
        }
    }

    if (prclExtra != NULL) {
        const RECTL *rc = prclExtra;
        while (rc->left != rc->right || rc->top != rc->bottom) {
            R128HwSolidFillRopClipped(ppdev, pco, rc, foreColor, 0xF0u);
            rc++;
        }
    }

    return TRUE;
}

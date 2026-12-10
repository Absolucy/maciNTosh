// ATI Rage 128 NT4 GDI drawing hooks (2D hardware acceleration + shadow-RAM fallback).
#include "r128disp.h"

// Map Windows GDI binary raster op (R2_BLACK=1 .. R2_WHITE=16) to 8-bit ROP3 (P/D).
static const BYTE s_MixToRop3[16] = {
    0x00u, // R2_BLACK        (0)
    0x05u, // R2_NOTMERGEPEN  (DPon)
    0x0Au, // R2_MASKNOTPEN   (DPna)
    0x0Fu, // R2_NOTCOPYPEN   (Pn)
    0x50u, // R2_MASKPENNOT   (PDna)
    0x55u, // R2_NOT          (Dn)
    0x5Au, // R2_XORPEN       (DPx)
    0x5Fu, // R2_NOTMASKPEN   (DPan)
    0xA0u, // R2_MASKPEN      (DPa)
    0xA5u, // R2_NOTXORPEN    (PDxn)
    0xAAu, // R2_NOP          (D)
    0xAFu, // R2_MERGENOTPEN  (DPno)
    0xF0u, // R2_COPYPEN      (P)
    0xF5u, // R2_MERGEPENNOT  (PDno)
    0xFAu, // R2_MERGEPEN     (DPo)
    0xFFu  // R2_WHITE        (1)
};

static ULONG R128MixToRop3(MIX mix) {
    ULONG fg = (mix & 0xFFu);
    if (fg < 1u || fg > 16u) {
        return 0xF0u;
    }
    return (ULONG)s_MixToRop3[fg - 1u];
}

static BOOL R128IsDeviceSurf(SURFOBJ *pso) {
    return (pso != NULL && pso->iType == STYPE_DEVICE && pso->dhsurf != NULL);
}

static SURFOBJ *R128ShadowOf(SURFOBJ *pso, PR128_PDEV *ppdevOut) {
    if (R128IsDeviceSurf(pso)) {
        PR128_PDEV ppdev = (PR128_PDEV)pso->dhsurf;
        if (ppdevOut != NULL) {
            *ppdevOut = ppdev;
        }
        return ppdev->psoShadow;
    }
    return pso;
}

static PR128_RBRUSH R128GetRealizedBrush(BRUSHOBJ *pbo) {
    if (pbo == NULL || pbo->iSolidColor != 0xFFFFFFFFu) {
        return NULL;
    }
    if (pbo->pvRbrush != NULL) {
        return (PR128_RBRUSH)pbo->pvRbrush;
    }
    return (PR128_RBRUSH)BRUSHOBJ_pvGetRbrush(pbo);
}

BOOL APIENTRY DrvRealizeBrush(
    BRUSHOBJ *pbo,
    SURFOBJ  *psoTarget,
    SURFOBJ  *psoPattern,
    SURFOBJ  *psoMask,
    XLATEOBJ *pxlo,
    ULONG     iHatch
    )
{
    PR128_RBRUSH prb;
    BYTE pat[8];
    ULONG foreColor = 0, backColor = 0;
    const BYTE *src;
    LONG delta, row;

    (VOID)psoTarget;
    (VOID)psoMask;
    (VOID)iHatch;

    if (pbo == NULL || psoPattern == NULL ||
        psoPattern->sizlBitmap.cx != 8 || psoPattern->sizlBitmap.cy != 8 ||
        psoPattern->pvScan0 == NULL) {
        return FALSE;
    }

    src = (const BYTE *)psoPattern->pvScan0;
    delta = psoPattern->lDelta;

    if (psoPattern->iBitmapFormat == BMF_1BPP) {
        if (pxlo != NULL) {
            backColor = XLATEOBJ_iXlate(pxlo, 0u);
            foreColor = XLATEOBJ_iXlate(pxlo, 1u);
        } else {
            backColor = 0x00000000u;
            foreColor = 0xFFFFFFFFu;
        }
        for (row = 0; row < 8; row++) {
            pat[row] = *src;
            src += delta;
        }
    } else if (psoPattern->iBitmapFormat == BMF_8BPP ||
               psoPattern->iBitmapFormat == BMF_16BPP ||
               psoPattern->iBitmapFormat == BMF_32BPP) {
        // Realize 8x8 color patterns that use at most 2 distinct colors (e.g. UI dithers/stipples).
        BOOL haveC0 = FALSE, haveC1 = FALSE;
        BOOL needXlate = (pxlo != NULL && (pxlo->flXlate & XO_TRIVIAL) == 0);
        ULONG c0 = 0, c1 = 0;

        for (row = 0; row < 8; row++) {
            BYTE bits = 0;
            LONG col;
            for (col = 0; col < 8; col++) {
                ULONG pix;
                if (psoPattern->iBitmapFormat == BMF_32BPP) {
                    pix = ((const ULONG *)src)[col];
                } else if (psoPattern->iBitmapFormat == BMF_16BPP) {
                    pix = ((const USHORT *)src)[col];
                } else {
                    pix = src[col];
                }
                if (needXlate) {
                    pix = XLATEOBJ_iXlate(pxlo, pix);
                }
                if (!haveC0) {
                    c0 = pix;
                    haveC0 = TRUE;
                } else if (pix != c0) {
                    if (!haveC1) {
                        c1 = pix;
                        haveC1 = TRUE;
                    } else if (pix != c1) {
                        return FALSE;
                    }
                    bits |= (BYTE)(0x80u >> col);
                }
            }
            pat[row] = bits;
            src += delta;
        }
        backColor = c0;
        foreColor = haveC1 ? c1 : c0;
    } else {
        return FALSE;
    }

    prb = (PR128_RBRUSH)BRUSHOBJ_pvAllocRbrush(pbo, sizeof(R128_RBRUSH));
    if (prb == NULL) {
        return FALSE;
    }

    prb->ulForeColor = foreColor;
    prb->ulBackColor = backColor;
    memcpy(prb->ajPattern, pat, 8);
    return TRUE;
}

static VOID R128PathDirtyRect(PR128_PDEV ppdev, PATHOBJ *ppo, CLIPOBJ *pco, LINEATTRS *pla, RECTL *out) {
    RECTFX rcfx;
    LONG pad = 2;

    if (pla != NULL) {
        if ((pla->fl & LA_GEOMETRIC) != 0) {
            // Avoid FPU instructions in kernel GDI driver; flush the clip bounds for wide geometric lines.
            if (pco != NULL) {
                *out = pco->rclBounds;
                return;
            }
            pad = 64;
        } else if (pla->elWidth.l > 1) {
            pad += (pla->elWidth.l / 2) + 2;
        }
    }

    PATHOBJ_vGetBounds(ppo, &rcfx);
    out->left = (rcfx.xLeft >> 4) - pad;
    out->top = (rcfx.yTop >> 4) - pad;
    out->right = ((rcfx.xRight + 15) >> 4) + pad;
    out->bottom = ((rcfx.yBottom + 15) >> 4) + pad;

    if (pco != NULL) {
        if (out->left < pco->rclBounds.left) out->left = pco->rclBounds.left;
        if (out->top < pco->rclBounds.top) out->top = pco->rclBounds.top;
        if (out->right > pco->rclBounds.right) out->right = pco->rclBounds.right;
        if (out->bottom > pco->rclBounds.bottom) out->bottom = pco->rclBounds.bottom;
    }
    (VOID)ppdev;
}

BOOL APIENTRY DrvCopyBits(
    SURFOBJ  *psoDst,
    SURFOBJ  *psoSrc,
    CLIPOBJ  *pco,
    XLATEOBJ *pxlo,
    RECTL    *prclDst,
    POINTL   *pptlSrc
    )
{
    PR128_PDEV ppdevDst = NULL;
    PR128_PDEV ppdevSrc = NULL;
    SURFOBJ *dst = R128ShadowOf(psoDst, &ppdevDst);
    SURFOBJ *src = R128ShadowOf(psoSrc, &ppdevSrc);
    BOOL ok;

    ok = EngCopyBits(dst, src, pco, pxlo, prclDst, pptlSrc);
    if (!ok || ppdevDst == NULL) {
        return ok;
    }

    // Screen-to-screen copy without palette translation: execute on Rage 128 2D engine.
    if (ppdevSrc == ppdevDst && (pxlo == NULL || (pxlo->flXlate & XO_TRIVIAL) != 0)) {
        R128HwScreenBlitRopClipped(ppdevDst, pco, prclDst, pptlSrc, 0xCCu, 0u, FALSE);
    } else {
        R128FlushClipped(ppdevDst, pco, prclDst);
    }
    return TRUE;
}

BOOL APIENTRY DrvBitBlt(
    SURFOBJ  *psoDst,
    SURFOBJ  *psoSrc,
    SURFOBJ  *psoMask,
    CLIPOBJ  *pco,
    XLATEOBJ *pxlo,
    RECTL    *prclDst,
    POINTL   *pptlSrc,
    POINTL   *pptlMask,
    BRUSHOBJ *pbo,
    POINTL   *pptlBrush,
    ROP4      rop4
    )
{
    PR128_PDEV ppdevDst = NULL;
    PR128_PDEV ppdevSrc = NULL;
    SURFOBJ *dst = R128ShadowOf(psoDst, &ppdevDst);
    SURFOBJ *src = R128ShadowOf(psoSrc, &ppdevSrc);
    BOOL ok;

    ok = EngBitBlt(dst, src, psoMask, pco, pxlo, prclDst, pptlSrc, pptlMask, pbo, pptlBrush, rop4);
    if (!ok || ppdevDst == NULL) {
        return ok;
    }

    if (psoMask == NULL && (rop4 & 0xFFu) == ((rop4 >> 8) & 0xFFu)) {
        ULONG rop3 = rop4 & 0xFFu;
        BOOL usesSrc = (((rop3 >> 2) & 0x33u) != (rop3 & 0x33u));
        BOOL usesPat = (((rop3 >> 4) & 0x0Fu) != (rop3 & 0x0Fu));

        if (rop3 == 0xAAu) {
            return TRUE; // NOP
        }

        if (!usesSrc) {
            if (!usesPat) {
                // BLACKNESS (0x00), DSTINVERT (0x55), WHITENESS (0xFF).
                R128HwSolidFillRopClipped(ppdevDst, pco, prclDst, 0u, rop3);
                return TRUE;
            }
            if (pbo != NULL && pbo->iSolidColor != 0xFFFFFFFFu) {
                R128HwSolidFillRopClipped(ppdevDst, pco, prclDst, pbo->iSolidColor, rop3);
                return TRUE;
            }
            if (pbo != NULL) {
                PR128_RBRUSH prb = R128GetRealizedBrush(pbo);
                if (prb != NULL) {
                    R128HwMonoPatternFillClipped(ppdevDst, pco, prclDst, prb, pptlBrush, rop3);
                    return TRUE;
                }
            }
        } else if (ppdevSrc == ppdevDst && pptlSrc != NULL &&
                   (pxlo == NULL || (pxlo->flXlate & XO_TRIVIAL) != 0)) {
            if (!usesPat) {
                // SRCCOPY (0xCC), SRCINVERT (0x66), SRCPAINT (0xEE), SRCAND (0x88), NOTSRCCOPY (0x33), etc.
                R128HwScreenBlitRopClipped(ppdevDst, pco, prclDst, pptlSrc, rop3, 0u, FALSE);
                return TRUE;
            }
            if (pbo != NULL && pbo->iSolidColor != 0xFFFFFFFFu) {
                R128HwScreenBlitRopClipped(ppdevDst, pco, prclDst, pptlSrc, rop3, pbo->iSolidColor, TRUE);
                return TRUE;
            }
        }
    }

    R128FlushClipped(ppdevDst, pco, prclDst);
    return TRUE;
}

BOOL APIENTRY DrvPaint(
    SURFOBJ  *pso,
    CLIPOBJ  *pco,
    BRUSHOBJ *pbo,
    POINTL   *pptlBrushOrg,
    MIX       mix
    )
{
    PR128_PDEV ppdev = NULL;
    SURFOBJ *dst = R128ShadowOf(pso, &ppdev);
    BOOL ok;

    ok = EngPaint(dst, pco, pbo, pptlBrushOrg, mix);
    if (!ok || ppdev == NULL || pco == NULL) {
        return ok;
    }

    if ((mix & 0xFFu) == ((mix >> 8) & 0xFFu)) {
        ULONG rop3 = R128MixToRop3(mix);
        BOOL usesPat = (((rop3 >> 4) & 0x0Fu) != (rop3 & 0x0Fu));

        if (rop3 == 0xAAu) {
            return TRUE;
        }
        if (!usesPat) {
            R128HwSolidFillRopClipped(ppdev, pco, &pco->rclBounds, 0u, rop3);
            return TRUE;
        }
        if (pbo != NULL && pbo->iSolidColor != 0xFFFFFFFFu) {
            R128HwSolidFillRopClipped(ppdev, pco, &pco->rclBounds, pbo->iSolidColor, rop3);
            return TRUE;
        }
        if (pbo != NULL) {
            PR128_RBRUSH prb = R128GetRealizedBrush(pbo);
            if (prb != NULL) {
                R128HwMonoPatternFillClipped(ppdev, pco, &pco->rclBounds, prb, pptlBrushOrg, rop3);
                return TRUE;
            }
        }
    }

    R128FlushClipped(ppdev, pco, &pco->rclBounds);
    return TRUE;
}

BOOL APIENTRY DrvTextOut(
    SURFOBJ  *pso,
    STROBJ   *pstro,
    FONTOBJ  *pfo,
    CLIPOBJ  *pco,
    RECTL    *prclExtra,
    RECTL    *prclOpaque,
    BRUSHOBJ *pboFore,
    BRUSHOBJ *pboOpaque,
    POINTL   *pptlOrg,
    MIX       mix
    )
{
    PR128_PDEV ppdev = NULL;
    SURFOBJ *dst = R128ShadowOf(pso, &ppdev);
    BOOL ok;

    ok = EngTextOut(dst, pstro, pfo, pco, prclExtra, prclOpaque, pboFore, pboOpaque, pptlOrg, mix);
    if (!ok || ppdev == NULL) {
        return ok;
    }

    // Hardware monochrome glyph expansion via HOST_DATA when brushes/mix are standard solid COPYPEN.
    if ((mix & 0xFFFFu) == ((R2_COPYPEN << 8) | R2_COPYPEN) &&
        pboFore != NULL && pboFore->iSolidColor != 0xFFFFFFFFu &&
        (prclOpaque == NULL || (pboOpaque != NULL && pboOpaque->iSolidColor != 0xFFFFFFFFu))) {
        ULONG opaqueColor = (prclOpaque != NULL) ? pboOpaque->iSolidColor : 0u;
        if (R128HwTextOut(ppdev, pstro, pco, prclOpaque, prclExtra, pboFore->iSolidColor, opaqueColor)) {
            return TRUE;
        }
    }

    // Fallback: avoid double-flushing when rclBkGround lies inside prclOpaque.
    if (prclOpaque != NULL && pstro != NULL) {
        const RECTL *tb = &pstro->rclBkGround;
        R128FlushClipped(ppdev, pco, prclOpaque);
        if (tb->left < prclOpaque->left || tb->top < prclOpaque->top ||
            tb->right > prclOpaque->right || tb->bottom > prclOpaque->bottom) {
            R128FlushClipped(ppdev, pco, tb);
        }
    } else if (prclOpaque != NULL) {
        R128FlushClipped(ppdev, pco, prclOpaque);
    } else if (pstro != NULL) {
        R128FlushClipped(ppdev, pco, &pstro->rclBkGround);
    }

    if (prclExtra != NULL) {
        RECTL *rc = prclExtra;
        while (rc->left != rc->right || rc->top != rc->bottom) {
            R128FlushClipped(ppdev, pco, rc);
            rc++;
        }
    }
    return TRUE;
}

BOOL APIENTRY DrvStrokePath(
    SURFOBJ   *pso,
    PATHOBJ   *ppo,
    CLIPOBJ   *pco,
    XFORMOBJ  *pxo,
    BRUSHOBJ  *pbo,
    POINTL    *pptlBrushOrg,
    LINEATTRS *plineattrs,
    MIX        mix
    )
{
    PR128_PDEV ppdev = NULL;
    SURFOBJ *dst = R128ShadowOf(pso, &ppdev);
    RECTL dirty;
    BOOL ok;

    if (ppdev != NULL) {
        R128PathDirtyRect(ppdev, ppo, pco, plineattrs, &dirty);
    }
    ok = EngStrokePath(dst, ppo, pco, pxo, pbo, pptlBrushOrg, plineattrs, mix);
    if (ok && ppdev != NULL) {
        R128FlushClipped(ppdev, pco, &dirty);
    }
    return ok;
}

BOOL APIENTRY DrvFillPath(
    SURFOBJ  *pso,
    PATHOBJ  *ppo,
    CLIPOBJ  *pco,
    BRUSHOBJ *pbo,
    POINTL   *pptlBrushOrg,
    MIX       mix,
    FLONG     flOptions
    )
{
    PR128_PDEV ppdev = NULL;
    SURFOBJ *dst = R128ShadowOf(pso, &ppdev);
    RECTL dirty;
    BOOL ok;

    if (ppdev != NULL) {
        R128PathDirtyRect(ppdev, ppo, pco, NULL, &dirty);
    }
    ok = EngFillPath(dst, ppo, pco, pbo, pptlBrushOrg, mix, flOptions);
    if (ok && ppdev != NULL) {
        R128FlushClipped(ppdev, pco, &dirty);
    }
    return ok;
}

BOOL APIENTRY DrvStrokeAndFillPath(
    SURFOBJ   *pso,
    PATHOBJ   *ppo,
    CLIPOBJ   *pco,
    XFORMOBJ  *pxo,
    BRUSHOBJ  *pboStroke,
    LINEATTRS *plineattrs,
    BRUSHOBJ  *pboFill,
    POINTL    *pptlBrushOrg,
    MIX        mixFill,
    FLONG      flOptions
    )
{
    PR128_PDEV ppdev = NULL;
    SURFOBJ *dst = R128ShadowOf(pso, &ppdev);
    RECTL dirty;
    BOOL ok;

    if (ppdev != NULL) {
        R128PathDirtyRect(ppdev, ppo, pco, plineattrs, &dirty);
    }
    ok = EngStrokeAndFillPath(
        dst, ppo, pco, pxo, pboStroke, plineattrs, pboFill, pptlBrushOrg, mixFill, flOptions);
    if (ok && ppdev != NULL) {
        R128FlushClipped(ppdev, pco, &dirty);
    }
    return ok;
}

BOOL APIENTRY DrvLineTo(
    SURFOBJ  *pso,
    CLIPOBJ  *pco,
    BRUSHOBJ *pbo,
    LONG      x1,
    LONG      y1,
    LONG      x2,
    LONG      y2,
    RECTL    *prclBounds,
    MIX       mix
    )
{
    PR128_PDEV ppdev = NULL;
    SURFOBJ *dst = R128ShadowOf(pso, &ppdev);
    BOOL ok;

    ok = EngLineTo(dst, pco, pbo, x1, y1, x2, y2, prclBounds, mix);
    if (ok && ppdev != NULL) {
        // Accelerate axis-aligned solid lines directly as 1px hardware fills (last pixel excluded).
        if ((x1 == x2 || y1 == y2) &&
            (mix & 0xFFu) == ((mix >> 8) & 0xFFu)) {
            ULONG rop3 = R128MixToRop3(mix);
            BOOL usesPat = (((rop3 >> 4) & 0x0Fu) != (rop3 & 0x0Fu));
            if (rop3 == 0xAAu) {
                return TRUE;
            }
            if (!usesPat || (pbo != NULL && pbo->iSolidColor != 0xFFFFFFFFu)) {
                RECTL lineRc;
                if (y1 == y2) {
                    if (x1 < x2) { lineRc.left = x1; lineRc.right = x2; }
                    else         { lineRc.left = x2 + 1; lineRc.right = x1 + 1; }
                    lineRc.top = y1;
                    lineRc.bottom = y1 + 1;
                } else {
                    if (y1 < y2) { lineRc.top = y1; lineRc.bottom = y2; }
                    else         { lineRc.top = y2 + 1; lineRc.bottom = y1 + 1; }
                    lineRc.left = x1;
                    lineRc.right = x1 + 1;
                }
                if (lineRc.left < lineRc.right && lineRc.top < lineRc.bottom) {
                    R128HwSolidFillRopClipped(
                        ppdev, pco, &lineRc, usesPat ? pbo->iSolidColor : 0u, rop3);
                }
                return TRUE;
            }
        }

        if (prclBounds != NULL) {
            R128FlushClipped(ppdev, pco, prclBounds);
        } else {
            RECTL rc;
            rc.left = (x1 < x2 ? x1 : x2);
            rc.right = (x1 > x2 ? x1 : x2) + 1;
            rc.top = (y1 < y2 ? y1 : y2);
            rc.bottom = (y1 > y2 ? y1 : y2) + 1;
            R128FlushClipped(ppdev, pco, &rc);
        }
    }
    return ok;
}

BOOL APIENTRY DrvStretchBlt(
    SURFOBJ         *psoDst,
    SURFOBJ         *psoSrc,
    SURFOBJ         *psoMask,
    CLIPOBJ         *pco,
    XLATEOBJ        *pxlo,
    COLORADJUSTMENT *pca,
    POINTL          *pptlHTOrg,
    RECTL           *prclDst,
    RECTL           *prclSrc,
    POINTL          *pptlMask,
    ULONG            iMode
    )
{
    PR128_PDEV ppdevDst = NULL;
    SURFOBJ *dst = R128ShadowOf(psoDst, &ppdevDst);
    SURFOBJ *src = R128ShadowOf(psoSrc, NULL);
    BOOL ok;

    ok = EngStretchBlt(dst, src, psoMask, pco, pxlo, pca, pptlHTOrg, prclDst, prclSrc, pptlMask, iMode);
    if (ok && ppdevDst != NULL && prclDst != NULL) {
        RECTL rc = *prclDst;
        if (rc.left > rc.right) { LONG t = rc.left; rc.left = rc.right; rc.right = t; }
        if (rc.top > rc.bottom) { LONG t = rc.top; rc.top = rc.bottom; rc.bottom = t; }
        R128FlushClipped(ppdevDst, pco, &rc);
    }
    return ok;
}

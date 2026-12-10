// ATI Rage 128 NT4 GDI drawing hooks (2D hardware acceleration + shadow-RAM fallback).
#include "r128disp.h"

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
        R128HwScreenBlitClipped(ppdevDst, pco, prclDst, pptlSrc);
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

    if (psoMask == NULL) {
        // Solid fill fast paths: BLACKNESS (0x0000), WHITENESS (0xFFFF), PATCOPY (0xF0F0).
        if (rop4 == 0x0000u) {
            R128HwSolidFillClipped(ppdevDst, pco, prclDst, 0x00000000u);
            return TRUE;
        }
        if (rop4 == 0xFFFFu) {
            R128HwSolidFillClipped(ppdevDst, pco, prclDst, 0xFFFFFFFFu);
            return TRUE;
        }
        if (rop4 == 0xF0F0u && pbo != NULL && pbo->iSolidColor != 0xFFFFFFFFu) {
            R128HwSolidFillClipped(ppdevDst, pco, prclDst, pbo->iSolidColor);
            return TRUE;
        }
        // Screen-to-screen SRCCOPY (0xCCCC) fast path.
        if (rop4 == 0xCCCCu && ppdevSrc == ppdevDst && pptlSrc != NULL &&
            (pxlo == NULL || (pxlo->flXlate & XO_TRIVIAL) != 0)) {
            R128HwScreenBlitClipped(ppdevDst, pco, prclDst, pptlSrc);
            return TRUE;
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

    if ((mix & 0xFFFFu) == ((R2_COPYPEN << 8) | R2_COPYPEN) &&
        pbo != NULL && pbo->iSolidColor != 0xFFFFFFFFu) {
        R128HwSolidFillClipped(ppdev, pco, &pco->rclBounds, pbo->iSolidColor);
    } else {
        R128FlushClipped(ppdev, pco, &pco->rclBounds);
    }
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

    if (prclOpaque != NULL) {
        R128FlushClipped(ppdev, pco, prclOpaque);
    }
    if (pstro != NULL) {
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

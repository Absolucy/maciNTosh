// HAL boot framebuffer text console (32bpp Open Firmware linear framebuffer).
#include "halp.h"

KSPIN_LOCK HalpDisplayAdapterLock;

static PFRAME_BUFFER s_FbConfig = NULL;
static PVOID s_FrameBuffer = NULL;
static BOOLEAN s_FbReInitialised = FALSE;
static PHAL_RESET_DISPLAY_PARAMETERS s_ResetDisplayCallback = NULL;

static BOOLEAN s_DisplayOwnedByHal = FALSE;
static ULONG s_BytesPerRow = 0;
static ULONG s_CharHeight = 0;
static ULONG s_CharWidth = 0;
static ULONG s_Column = 0;
static ULONG s_Row = 0;
static ULONG s_DisplayRows = 0;
static ULONG s_DisplayCols = 0;
static ULONG s_ScrollLength = 0;
static ULONG s_ScrollLine = 0;
static ULONG s_Stride = 0;
static POEM_FONT_FILE_HEADER s_FontHeader = NULL;

// 32bpp XRGB8888 (blue background, white text) written in native bus order.
#define FB_COLOUR_BG    0x000000A8u
#define FB_COLOUR_FG    0x00FFFFFFu

static VOID FbWipeScreen(VOID) {
    ULONG row, col;
    if (s_FrameBuffer == NULL || s_FbConfig == NULL) {
        return;
    }
    for (row = 0; row < s_FbConfig->Height; row++) {
        PUCHAR line = (PUCHAR)s_FrameBuffer + (row * s_Stride);
        for (col = 0; col < s_FbConfig->Width; col++) {
            NativeWrite32(line + (col * 4u), FB_COLOUR_BG);
        }
    }
}

static VOID FbOutputCharacter(PUCHAR Glyph) {
    ULONG row, col, fontIdx, offset;

    if (s_Column >= s_DisplayCols) {
        s_Column = 0;
        if (s_Row + 1u < s_DisplayRows) {
            s_Row++;
        }
    }

    offset = (s_Row * s_ScrollLine) + (s_Column * s_CharWidth * 4u);
    for (row = 0; row < s_CharHeight; row++) {
        ULONG bits = 0;
        PUCHAR dst = (PUCHAR)s_FrameBuffer + offset;

        for (fontIdx = 0; fontIdx < s_BytesPerRow; fontIdx++) {
            bits |= ((ULONG)Glyph[fontIdx * s_CharHeight]) << (24u - (fontIdx * 8u));
        }
        Glyph++;

        for (col = 0; col < s_CharWidth; col++) {
            ULONG color = (bits & 0x80000000u) ? FB_COLOUR_FG : FB_COLOUR_BG;
            NativeWrite32(dst + (col * 4u), color);
            bits <<= 1;
        }
        offset += s_Stride;
    }

    s_Column++;
}

static VOID FbDisplayCharacter(UCHAR Character) {
    if (s_FrameBuffer == NULL || s_FontHeader == NULL) {
        return;
    }

    if (Character == '\n') {
        s_Column = 0;
        if (s_Row < (s_DisplayRows - 1u)) {
            s_Row++;
        } else {
            ULONG i;
            PUCHAR clearStart;
            RtlMoveMemory(
                s_FrameBuffer,
                (PUCHAR)s_FrameBuffer + s_ScrollLine,
                s_ScrollLength
                );
            clearStart = (PUCHAR)s_FrameBuffer + s_ScrollLength;
            for (i = 0; i < s_ScrollLine; i += 4u) {
                NativeWrite32(clearStart + i, FB_COLOUR_BG);
            }
        }
        return;
    }

    if (Character == '\r') {
        s_Column = 0;
        return;
    }

    if (Character < s_FontHeader->FirstCharacter || Character > s_FontHeader->LastCharacter) {
        Character = s_FontHeader->DefaultCharacter;
    }

    Character -= s_FontHeader->FirstCharacter;
    FbOutputCharacter((PUCHAR)s_FontHeader + s_FontHeader->Map[Character].Offset);
}

BOOLEAN HalpInitializeDisplay0(IN PLOADER_PARAMETER_BLOCK LoaderBlock) {
    s_FontHeader = (POEM_FONT_FILE_HEADER)LoaderBlock->OemFontFile;
    if (s_FontHeader == NULL) {
        return FALSE;
    }

    s_BytesPerRow = (s_FontHeader->PixelWidth + 7u) / 8u;
    s_CharHeight = s_FontHeader->PixelHeight;
    s_CharWidth = s_FontHeader->PixelWidth;

    s_FbConfig = (PFRAME_BUFFER)RUNTIME_BLOCK[RUNTIME_FRAME_BUFFER];
    if (s_FbConfig == NULL || s_FbConfig->PointerArc == 0u || s_FbConfig->Length == 0u) {
        return FALSE;
    }

    s_Stride = s_FbConfig->Stride;
    s_DisplayRows = s_FbConfig->Height / s_CharHeight;
    s_DisplayCols = s_FbConfig->Width / s_CharWidth;
    s_ScrollLine = s_Stride * s_CharHeight;
    s_ScrollLength = s_ScrollLine * (s_DisplayRows - 1u);

    if (s_FrameBuffer == NULL) {
        s_FrameBuffer = KePhase0MapIo(s_FbConfig->PointerArc, s_FbConfig->Length);
    }
    if (s_FrameBuffer == NULL) {
        return FALSE;
    }

    s_DisplayOwnedByHal = TRUE;
    FbWipeScreen();
    s_Column = 0;
    s_Row = 0;
    return TRUE;
}

BOOLEAN HalpInitializeDisplay1(VOID) {
    PHYSICAL_ADDRESS physAddr;
    PVOID fontCopy;

    if (HalpInitPhase == 0u) {
        return FALSE;
    }
    if (!s_FbReInitialised) {
        if (s_FrameBuffer != NULL) {
            KePhase0DeleteIoMap(s_FbConfig->PointerArc, s_FbConfig->Length);
        }
        physAddr.QuadPart = (ULONGLONG)s_FbConfig->PointerArc;
        s_FrameBuffer = MmMapIoSpace(physAddr, s_FbConfig->Length, MmNonCached);
        if (s_FrameBuffer == NULL) {
            return FALSE;
        }
        s_FbReInitialised = TRUE;
    }

    fontCopy = ExAllocatePool(NonPagedPool, s_FontHeader->FileSize);
    if (fontCopy == NULL) {
        return FALSE;
    }
    RtlMoveMemory(fontCopy, s_FontHeader, s_FontHeader->FileSize);
    HalSweepDcacheRange(fontCopy, s_FontHeader->FileSize);
    s_FontHeader = (POEM_FONT_FILE_HEADER)fontCopy;
    return TRUE;
}

NTHALAPI VOID HalAcquireDisplayOwnership(IN PHAL_RESET_DISPLAY_PARAMETERS ResetDisplayParameters) {
    s_DisplayOwnedByHal = FALSE;
    s_ResetDisplayCallback = ResetDisplayParameters;
}

NTHALAPI VOID HalDisplayString(IN PUCHAR String) {
    KiAcquireSpinLock(&HalpDisplayAdapterLock);

    if (!s_DisplayOwnedByHal) {
        if (s_ResetDisplayCallback != NULL) {
            s_ResetDisplayCallback(s_DisplayCols, s_DisplayRows);
        }
        s_DisplayOwnedByHal = TRUE;
        FbWipeScreen();
        s_Column = 0;
        s_Row = 0;
    }

#ifdef HAL_DIAG
    HalpLogAppend(String);
#endif
    while (*String != 0) {
        FbDisplayCharacter(*String++);
    }

    KiReleaseSpinLock(&HalpDisplayAdapterLock);
}

NTHALAPI VOID HalQueryDisplayParameters(
    OUT PULONG WidthInCharacters,
    OUT PULONG HeightInLines,
    OUT PULONG CursorColumn,
    OUT PULONG CursorRow
    )
{
    KiAcquireSpinLock(&HalpDisplayAdapterLock);
    *WidthInCharacters = s_DisplayCols;
    *HeightInLines = s_DisplayRows;
    *CursorColumn = s_Column;
    *CursorRow = s_Row;
    KiReleaseSpinLock(&HalpDisplayAdapterLock);
}

NTHALAPI VOID HalSetDisplayParameters(
    IN ULONG CursorColumn,
    IN ULONG CursorRow
    )
{
    KiAcquireSpinLock(&HalpDisplayAdapterLock);
    if (CursorColumn > s_DisplayCols) {
        CursorColumn = s_DisplayCols;
    }
    if (CursorRow > s_DisplayRows) {
        CursorRow = s_DisplayRows;
    }
    s_Column = CursorColumn;
    s_Row = CursorRow;
    KiReleaseSpinLock(&HalpDisplayAdapterLock);
}

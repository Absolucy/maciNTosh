// ATI Rage 128 / Rage 128 Pro register definitions and miniport/display IOCTL contract.
#pragma once

#define R128_PCI_VENDOR_ATI             0x1002u

// Register offsets in BAR2 (16 KB MMIO aperture).
#define R128_MM_INDEX                   0x0000u
#define R128_MM_DATA                    0x0004u
#define R128_CLOCK_CNTL_INDEX           0x0008u
#define R128_CLOCK_CNTL_DATA            0x000Cu
#define R128_BUS_CNTL                   0x0030u
#define R128_GEN_INT_CNTL               0x0040u
#define R128_CRTC_GEN_CNTL              0x0050u
#define R128_CRTC_EXT_CNTL              0x0054u
#define R128_DAC_CNTL                   0x0058u
#define R128_PALETTE_INDEX              0x00B0u
#define R128_PALETTE_DATA               0x00B4u
#define R128_CONFIG_CNTL                0x00E0u
#define R128_GEN_RESET_CNTL             0x00F0u
#define R128_CONFIG_MEMSIZE             0x00F8u
#define R128_CONFIG_APER_0_BASE         0x0100u
#define R128_CONFIG_APER_1_BASE         0x0104u
#define R128_CONFIG_APER_SIZE           0x0108u
#define R128_MEM_CNTL                   0x0140u
#define R128_PC_NGUI_CTLSTAT            0x0184u
#define R128_CRTC_H_TOTAL_DISP          0x0200u
#define R128_CRTC_H_SYNC_STRT_WID       0x0204u
#define R128_CRTC_V_TOTAL_DISP          0x0208u
#define R128_CRTC_V_SYNC_STRT_WID       0x020Cu
#define R128_CRTC_OFFSET                0x0224u
#define R128_CRTC_OFFSET_CNTL           0x0228u
#define R128_CRTC_PITCH                 0x022Cu
#define R128_OVR_CLR                    0x0230u
#define R128_OVR_WID_LEFT_RIGHT         0x0234u
#define R128_OVR_WID_TOP_BOTTOM         0x0238u
#define R128_CUR_OFFSET                 0x0260u
#define R128_CUR_HORZ_VERT_POSN         0x0264u
#define R128_CUR_HORZ_VERT_OFF          0x0268u
#define R128_CUR_CLR0                   0x026Cu
#define R128_CUR_CLR1                   0x0270u
#define R128_DDA_CONFIG                 0x02E0u
#define R128_DDA_ON_OFF                 0x02E4u
#define R128_OV0_SCALE_CNTL             0x0420u
#define R128_PM4_BUFFER_CNTL            0x0704u
#define R128_SURFACE_CNTL               0x0B00u

// 2D GUI engine registers.
#define R128_SRC_PITCH_OFFSET           0x1428u
#define R128_DST_PITCH_OFFSET           0x142Cu
#define R128_SRC_Y_X                    0x1434u
#define R128_DST_Y_X                    0x1438u
#define R128_DST_HEIGHT_WIDTH           0x143Cu
#define R128_DP_GUI_MASTER_CNTL         0x146Cu
#define R128_BRUSH_Y_X                  0x1474u
#define R128_DP_BRUSH_BKGD_CLR          0x1478u
#define R128_DP_BRUSH_FRGD_CLR          0x147Cu
#define R128_BRUSH_DATA0                0x1480u
#define R128_BRUSH_DATA1                0x1484u
#define R128_DP_SRC_FRGD_CLR            0x15D8u
#define R128_DP_SRC_BKGD_CLR            0x15DCu
#define R128_AUX_SC_CNTL                0x1660u
#define R128_DP_CNTL                    0x16C0u
#define R128_DP_DATATYPE                0x16C4u
#define R128_DP_MIX                     0x16C8u
#define R128_DP_WRITE_MASK              0x16CCu
#define R128_DEFAULT_OFFSET             0x16E0u
#define R128_DEFAULT_PITCH              0x16E4u
#define R128_DEFAULT_SC_BOTTOM_RIGHT    0x16E8u
#define R128_SC_TOP_LEFT                0x16ECu
#define R128_SC_BOTTOM_RIGHT            0x16F0u
#define R128_GUI_STAT                   0x1740u
#define R128_PC_GUI_CTLSTAT             0x1748u
#define R128_HOST_DATA0                 0x17C0u
#define R128_HOST_DATA1                 0x17C4u
#define R128_HOST_DATA2                 0x17C8u
#define R128_HOST_DATA3                 0x17CCu
#define R128_HOST_DATA4                 0x17D0u
#define R128_HOST_DATA5                 0x17D4u
#define R128_HOST_DATA6                 0x17D8u
#define R128_HOST_DATA7                 0x17DCu
#define R128_HOST_DATA_LAST             0x17E0u
#define R128_SCALE_3D_CNTL              0x1A00u

// CLOCK_CNTL_INDEX bits & indirect PLL register indices.
#define R128_PLL_WR_EN                  (1u << 7)
#define R128_PPLL_DIV_SEL_MASK          (3u << 8)
#define R128_PPLL_DIV_SEL_3             (3u << 8)

#define R128_PLL_PPLL_CNTL              0x02u
#define R128_PLL_PPLL_REF_DIV           0x03u
#define R128_PLL_PPLL_DIV_0             0x04u
#define R128_PLL_PPLL_DIV_1             0x05u
#define R128_PLL_PPLL_DIV_2             0x06u
#define R128_PLL_PPLL_DIV_3             0x07u
#define R128_PLL_VCLK_ECP_CNTL          0x08u
#define R128_PLL_HTOTAL_CNTL            0x09u
#define R128_PLL_X_MPLL_REF_FB_DIV      0x0Au
#define R128_PLL_XCLK_CNTL              0x0Du
#define R128_PLL_MCLK_CNTL              0x0Fu

#define R128_PPLL_RESET                 (1u << 0)
#define R128_PPLL_SLEEP                 (1u << 1)
#define R128_PPLL_ATOMIC_UPDATE_EN      (1u << 16)
#define R128_PPLL_VGA_ATOMIC_UPDATE_EN  (1u << 17)
#define R128_PPLL_REF_DIV_MASK          0x03FFu
#define R128_PPLL_ATOMIC_UPDATE_R       (1u << 15)
#define R128_PPLL_FB3_DIV_MASK          0x07FFu
#define R128_PPLL_POST3_DIV_SHIFT       16u
#define R128_PPLL_POST3_DIV_MASK        (7u << 16)
#define R128_VCLK_SRC_SEL_MASK          0x03u
#define R128_VCLK_SRC_SEL_PPLLCLK       0x03u

// CRTC_GEN_CNTL bits.
#define R128_CRTC_PIX_WIDTH_8BPP        (2u << 8)
#define R128_CRTC_PIX_WIDTH_16BPP       (4u << 8)
#define R128_CRTC_PIX_WIDTH_32BPP       (6u << 8)
#define R128_CRTC_CUR_EN                (1u << 16)
#define R128_CRTC_CUR_MODE_MASK         (7u << 17)
#define R128_CRTC_EXT_DISP_EN           (1u << 24)
#define R128_CRTC_EN                    (1u << 25)
#define R128_CRTC_DISP_REQ_EN_B         (1u << 26)

// CUR_OFFSET / CUR_HORZ_VERT_POSN / CUR_HORZ_VERT_OFF lock bit.
#define R128_CUR_LOCK                   (1u << 31)

// CRTC_EXT_CNTL bits.
#define R128_VGA_ATI_LINEAR             (1u << 6)
#define R128_XCRT_CNT_EN                (1u << 7)
#define R128_CRTC_HSYNC_DIS             (1u << 8)
#define R128_CRTC_VSYNC_DIS             (1u << 9)
#define R128_CRTC_DISPLAY_DIS           (1u << 10)
#define R128_CRTC_CRT_ON                (1u << 15)

// DAC_CNTL bits (exact Rage 128 layout).
#define R128_DAC_BLANKING               (1u << 2)
#define R128_DAC_PALETTE2_SNOOP_EN      (1u << 6)
#define R128_DAC_8BIT_EN                (1u << 8)
#define R128_DAC_PDWN                   (1u << 15)
#define R128_DAC_MASK_ALL               (0xFFu << 24)

// CRTC_H_SYNC_STRT_WID / CRTC_V_SYNC_STRT_WID polarity bits.
#define R128_CRTC_H_SYNC_POL            (1u << 23)
#define R128_CRTC_V_SYNC_POL            (1u << 23)

// GEN_RESET_CNTL / PC_NGUI_CTLSTAT bits.
#define R128_SOFT_RESET_GUI             (1u << 0)
#define R128_PC_FLUSH_ALL               0x00FFu
#define R128_PC_BUSY                    (1u << 31)

// GUI_STAT bits.
#define R128_GUI_FIFOCNT_MASK           0x0FFFu
#define R128_GUI_ACTIVE                 (1u << 31)

// DP_GUI_MASTER_CNTL bits.
#define R128_GMC_SRC_PITCH_OFFSET_CNTL  (1u << 0)
#define R128_GMC_DST_PITCH_OFFSET_CNTL  (1u << 1)
#define R128_GMC_SRC_CLIPPING           (1u << 2)
#define R128_GMC_DST_CLIPPING           (1u << 3)
#define R128_GMC_BRUSH_8X8_MONO_FG_BG   (0u << 4)
#define R128_GMC_BRUSH_8X8_MONO_FG_LA   (1u << 4)
#define R128_GMC_BRUSH_SOLID_COLOR      (13u << 4)
#define R128_GMC_BRUSH_NONE             (15u << 4)
#define R128_GMC_DST_8BPP_CI            (2u << 8)
#define R128_GMC_DST_16BPP              (4u << 8)
#define R128_GMC_DST_32BPP              (6u << 8)
#define R128_GMC_SRC_DATATYPE_MONO_FG_BG (0u << 12)
#define R128_GMC_SRC_DATATYPE_MONO_FG_LA (1u << 12)
#define R128_GMC_SRC_DATATYPE_COLOR     (3u << 12)
#define R128_GMC_BYTE_MSB_TO_LSB        (0u << 14)
#define R128_GMC_BYTE_PIX_ORDER_LSB     (1u << 14)
#define R128_GMC_ROP3_SRCCOPY           (0xCCu << 16)
#define R128_GMC_ROP3_PATCOPY           (0xF0u << 16)
#define R128_GMC_DP_SRC_RECT            (2u << 24)
#define R128_GMC_DP_SRC_HOST_DATA       (3u << 24)
#define R128_GMC_CLR_CMP_CNTL_DIS       (1u << 28)
#define R128_GMC_AUX_CLIP_DIS           (1u << 29)
#define R128_GMC_WR_MSK_DIS             (1u << 30)
#define R128_GMC_LD_BRUSH_Y_X           (1u << 31)

// DP_DATATYPE bits.
#define R128_HOST_BIG_ENDIAN_EN         (1u << 29)

// DP_CNTL bits.
#define R128_DST_X_LEFT_TO_RIGHT        (1u << 0)
#define R128_DST_Y_TOP_TO_BOTTOM        (1u << 1)

// Custom IOCTL shared between r128mp.sys and r128disp.dll.
#define IOCTL_R128_GET_HW_INFO \
    CTL_CODE(FILE_DEVICE_VIDEO, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS)

typedef struct _R128_HW_INFO {
    PVOID MmioBase;         // Kernel VA of BAR2 MMIO registers (16 KB)
    ULONG VramSize;         // Detected VRAM size in bytes
    ULONG DeviceId;         // PCI Device ID (e.g. 0x5046)
    ULONG BusIsLittleEndian;// 1 on LE host bridges (Grackle), 0 on BE bridges (Uni-North)
    ULONG AccelEnabled;     // 1 if 2D engine is initialized and ready
} R128_HW_INFO, *PR128_HW_INFO;

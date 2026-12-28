// Hardware register definitions for Apple KeyLargo/Heathrow DAVBus (AWACS/Screamer) and DBDMA.
#pragma once

// PCI IDs for Apple Mac-IO ASICs with DAVBus audio.
#define APPLE_PCI_VENDOR_ID         0x106Bu
#define MACIO_DEV_HEATHROW          0x0010u
#define MACIO_DEV_PADDINGTON        0x0017u
#define MACIO_DEV_KEYLARGO          0x0022u
#define MACIO_DEV_PANGEA            0x0025u

// Offsets from Mac-IO BAR0.
#define MACIO_FCR_OFFSET            0x00000u
#define MACIO_DBDMA_BASE_OFFSET     0x08000u
#define MACIO_DBDMA_TX_OFFSET       0x00800u // +0x8800 from Mac-IO BAR0 (channel 8)
#define MACIO_DBDMA_RX_OFFSET       0x00900u // +0x8900 from Mac-IO BAR0 (channel 9)
#define MACIO_AWACS_OFFSET          0x14000u

// KeyLargo Feature Control Register 1 (+0x3C from Mac-IO BAR0).
#define KEYLARGO_FCR1               0x3Cu
#define KL1_AUDIO_SEL_22MCLK        0x00000002u
#define KL1_AUDIO_CLK_ENABLE_BIT    0x00000008u
#define KL1_AUDIO_CLK_OUT_ENABLE    0x00000020u
#define KL1_AUDIO_CELL_ENABLE       0x00000040u
#define KL1_AUDIO_CHOOSE            0x00000080u

// KeyLargo MPIC interrupt numbers for DAVBus / Screamer.
#define KL_IRQ_DAVBUS_CTRL          24u      // Level-sensitive (port change / error)
#define KL_IRQ_DAVBUS_TX_DMA        1u       // Edge-triggered (DBDMA ch 8)
#define KL_IRQ_DAVBUS_RX_DMA        2u       // Edge-triggered (DBDMA ch 9)

// Heathrow / Paddington interrupt numbers (fallback for Gossamer systems).
#define HEATHROW_IRQ_DAVBUS_CTRL    17u
#define HEATHROW_IRQ_DAVBUS_TX_DMA  8u
#define HEATHROW_IRQ_DAVBUS_RX_DMA  9u

// DAVBus / AWACS / Screamer registers (little-endian 32-bit MMIO at MacIO + 0x14000).
#define AWACS_REG_CONTROL           0x00u
#define AWACS_REG_CODEC_CTRL        0x10u
#define AWACS_REG_CODEC_STAT        0x20u
#define AWACS_REG_CLIP_COUNT        0x30u
#define AWACS_REG_BYTESWAP          0x40u

// AWACS_REG_CONTROL bit masks.
#define AWACS_CTRL_ISFSEL_0         0x00000001u
#define AWACS_CTRL_OSFSEL_0         0x00000010u
#define AWACS_CTRL_RATE_SHIFT       8u
#define AWACS_CTRL_RATE_MASK        (0x7u << 8)
#define AWACS_CTRL_CNTLERR          (1u << 11)
#define AWACS_CTRL_PORTCHG          (1u << 12)
#define AWACS_CTRL_IEE              (1u << 13)
#define AWACS_CTRL_IEPC             (1u << 14)
#define AWACS_CTRL_SSFSEL_MASK      (0x3u << 15)

// AWACS_REG_CODEC_CTRL bit masks.
#define AWACS_CC_NEWECMD            (1u << 24)
#define AWACS_CC_EMODESEL_SHIFT     22u
#define AWACS_CC_ADDR_SHIFT         12u
#define AWACS_CC_DATA_MASK          0x00000FFFu

// Codec register 0 (Input mux & gain).
#define AWACS_R0_GAINLINE           (1u << 8)
#define AWACS_R0_MUX_CD             (1u << 9)
#define AWACS_R0_MUX_MIC            (1u << 10)
#define AWACS_R0_MUX_LINE           (1u << 11)

// Codec register 1 (Rate, mutes, recalibrate, parallel out).
#define AWACS_R1_RECALIBRATE        (1u << 2)
#define AWACS_R1_RATE_SHIFT         3u
#define AWACS_R1_RATE_MASK          (0x7u << 3)
#define AWACS_R1_LOOPTHRU           (1u << 6)
#define AWACS_R1_MUTE_SPEAKER       (1u << 7)  // Route C mute when 1
#define AWACS_R1_MUTE_HEADPHONE     (1u << 9)  // Route A mute when 1
#define AWACS_R1_PAROUT0            (1u << 10)
#define AWACS_R1_PAROUT1            (1u << 11)

// Codec registers 2 (Headphone/Line-Out) and 4 (Speaker) volume encoding.
// 0 = 0 dB (loudest), 15 = -22.5 dB (quietest).
#define AWACS_VOL_RIGHT_MASK        0x00Fu
#define AWACS_VOL_LEFT_SHIFT        6u
#define AWACS_VOL_LEFT_MASK         (0x00Fu << 6)
#define AWACS_VOL_ENCODE(l, r)      ((((l) & 0xFu) << 6) | ((r) & 0xFu))

// AWACS_REG_CODEC_STAT bit masks.
#define AWACS_STAT_EXTEND           (1u << 23)
#define AWACS_STAT_VALID            (1u << 22)
#define AWACS_STAT_ERRCODE_SHIFT    16u
#define AWACS_STAT_ERRCODE_MASK     (0xFu << 16)
#define AWACS_STAT_REV_SHIFT        12u
#define AWACS_STAT_REV_MASK         (0xFu << 12)
#define AWACS_STAT_MFG_SHIFT        8u
#define AWACS_STAT_MFG_MASK         (0xFu << 8)
#define AWACS_STAT_INSENSE_MASK     0x0Fu
#define AWACS_SENSE_HEADPHONE       0x08u
#define AWACS_SENSE_LINEOUT         0x04u
#define AWACS_SENSE_LINEIN          0x02u
#define AWACS_SENSE_MIC             0x01u

// Slot-loading iMac G3 (PowerMac2,1 / 2,2 / 4,1) jack sense bit layout.
#define AWACS_SENSE_IMAC_LINEIN     0x08u
#define AWACS_SENSE_IMAC_HP_R       0x04u
#define AWACS_SENSE_IMAC_HP_L       0x02u
#define AWACS_SENSE_IMAC_SIDE       0x01u
#define AWACS_SENSE_IMAC_ALL        (AWACS_SENSE_IMAC_SIDE | AWACS_SENSE_IMAC_HP_L | AWACS_SENSE_IMAC_HP_R)

// DBDMA channel register offsets (little-endian 32-bit MMIO).
#define DBDMA_REG_CONTROL           0x00u
#define DBDMA_REG_STATUS            0x04u
#define DBDMA_REG_CMDPTR_HI         0x08u
#define DBDMA_REG_CMDPTR            0x0Cu
#define DBDMA_REG_INTR_SEL          0x10u
#define DBDMA_REG_BR_SEL            0x14u
#define DBDMA_REG_WAIT_SEL          0x18u

// DBDMA control/status bits (upper 16 bits in CONTROL are write-mask).
#define DBDMA_RUN                   0x8000u
#define DBDMA_PAUSE                 0x4000u
#define DBDMA_FLUSH                 0x2000u
#define DBDMA_WAKE                  0x1000u
#define DBDMA_DEAD                  0x0800u
#define DBDMA_ACTIVE                0x0400u
#define DBDMA_BT                    0x0100u

// DBDMA descriptor command word values.
#define DBDMA_CMD_OUTPUT_MORE       0x0000u
#define DBDMA_CMD_OUTPUT_LAST       0x1000u
#define DBDMA_CMD_INPUT_MORE        0x2000u
#define DBDMA_CMD_INPUT_LAST        0x3000u
#define DBDMA_CMD_NOP               0x6000u
#define DBDMA_CMD_STOP              0x7000u

#define DBDMA_INTR_NEVER            0x0000u
#define DBDMA_INTR_ALWAYS           0x0030u
#define DBDMA_BR_NEVER              0x0000u
#define DBDMA_BR_ALWAYS             0x000Cu
#define DBDMA_WAIT_NEVER            0x0000u

// 16-byte DBDMA command descriptor (all fields little-endian in physical RAM).
#define DBDMA_DESC_SIZE             16u
#define DBDMA_OFF_REQ_COUNT         0u   // U16 LE
#define DBDMA_OFF_COMMAND           2u   // U16 LE
#define DBDMA_OFF_PHY_ADDR          4u   // U32 LE
#define DBDMA_OFF_CMD_DEP           8u   // U32 LE
#define DBDMA_OFF_RES_COUNT         12u  // U16 LE
#define DBDMA_OFF_XFER_STATUS       14u  // U16 LE

// OHCI USB Host Controller definitions and DMA structures for Mac99 NT4.
#pragma once

#define DEVL 1
#include <ntddk.h>
#include <stdio.h>

// Maximum OHCI controllers, root/hub ports, USB devices, and interrupt endpoints.
#define OHCI_MAX_CONTROLLERS    4
#define OHCI_MAX_ROOT_PORTS     15
#define OHCI_MAX_USB_DEVICES    32
#define OHCI_MAX_INTR_SLOTS     9

// OHCI operational register offsets (OHCI 1.0a spec section 7).
#define OHCI_REG_REVISION           0x00
#define OHCI_REG_CONTROL            0x04
#define OHCI_REG_CMD_STATUS         0x08
#define OHCI_REG_INTR_STATUS        0x0C
#define OHCI_REG_INTR_ENABLE        0x10
#define OHCI_REG_INTR_DISABLE       0x14
#define OHCI_REG_HCCA               0x18
#define OHCI_REG_PERIOD_CURRENT_ED  0x1C
#define OHCI_REG_CONTROL_HEAD_ED    0x20
#define OHCI_REG_CONTROL_CURRENT_ED 0x24
#define OHCI_REG_BULK_HEAD_ED       0x28
#define OHCI_REG_BULK_CURRENT_ED    0x2C
#define OHCI_REG_DONE_HEAD          0x30
#define OHCI_REG_FM_INTERVAL        0x34
#define OHCI_REG_FM_REMAINING       0x38
#define OHCI_REG_FM_NUMBER          0x3C
#define OHCI_REG_PERIODIC_START     0x40
#define OHCI_REG_LS_THRESHOLD       0x44
#define OHCI_REG_RH_DESC_A          0x48
#define OHCI_REG_RH_DESC_B          0x4C
#define OHCI_REG_RH_STATUS          0x50
#define OHCI_REG_RH_PORT_STATUS(n)  (0x54 + ((n) * 4))

// HcControl bits.
#define OHCI_CTRL_CBSR_MASK         0x00000003u
#define OHCI_CTRL_PLE               (1u << 2)
#define OHCI_CTRL_IE                (1u << 3)
#define OHCI_CTRL_CLE               (1u << 4)
#define OHCI_CTRL_BLE               (1u << 5)
#define OHCI_CTRL_HCFS_MASK         (3u << 6)
#define OHCI_CTRL_HCFS_RESET        (0u << 6)
#define OHCI_CTRL_HCFS_RESUME       (1u << 6)
#define OHCI_CTRL_HCFS_OPERATIONAL  (2u << 6)
#define OHCI_CTRL_HCFS_SUSPEND      (3u << 6)
#define OHCI_CTRL_IR                (1u << 8)
#define OHCI_CTRL_RWC               (1u << 9)
#define OHCI_CTRL_RWE               (1u << 10)

// HcCommandStatus bits.
#define OHCI_CMD_HCR                (1u << 0)
#define OHCI_CMD_CLF                (1u << 1)
#define OHCI_CMD_BLF                (1u << 2)
#define OHCI_CMD_OCR                (1u << 3)

// HcInterruptStatus / Enable / Disable bits.
#define OHCI_INTR_SO                (1u << 0)
#define OHCI_INTR_WDH               (1u << 1)
#define OHCI_INTR_SF                (1u << 2)
#define OHCI_INTR_RD                (1u << 3)
#define OHCI_INTR_UE                (1u << 4)
#define OHCI_INTR_FNO               (1u << 5)
#define OHCI_INTR_RHSC              (1u << 6)
#define OHCI_INTR_OC                (1u << 30)
#define OHCI_INTR_MIE               (1u << 31)

// HcFmInterval defaults (12 MHz / 12000 - 1 = 11999, FSMPS = (11999-210)*6/7).
#define OHCI_FI_MASK                0x00003FFFu
#define OHCI_FI_DEFAULT             11999u
#define OHCI_FSMPS_SHIFT            16u
#define OHCI_FIT_BIT                (1u << 31)

// HcRhDescriptorA fields.
#define OHCI_RHA_NDP_MASK           0x000000FFu
#define OHCI_RHA_NOCP               (1u << 12)
#define OHCI_RHA_POTPGT_SHIFT       24u

// Controller errata flags (KeyLargo/Pangea/Lucent hardware workarounds).
#define OHCI_ERRATA_NOCP            (1u << 0)
#define OHCI_ERRATA_LONG_RESUME     (1u << 1)
#define OHCI_ERRATA_HCCA_STALL      (1u << 2)

// HcRhStatus bits.
#define OHCI_RHS_LPSC               (1u << 16) // Write 1: SetGlobalPower

// HcRhPortStatus read/write bits.
#define OHCI_RHPS_CCS               (1u << 0)  // R: CurrentConnectStatus / W: ClearPortEnable
#define OHCI_RHPS_PES               (1u << 1)  // R: PortEnableStatus     / W: SetPortEnable
#define OHCI_RHPS_PSS               (1u << 2)  // R: PortSuspendStatus    / W: SetPortSuspend
#define OHCI_RHPS_POCI              (1u << 3)  // R: OverCurrent          / W: ClearSuspendStatus
#define OHCI_RHPS_PRS               (1u << 4)  // R: PortResetStatus      / W: SetPortReset
#define OHCI_RHPS_PPS               (1u << 8)  // R: PortPowerStatus      / W: SetPortPower
#define OHCI_RHPS_LSDA              (1u << 9)  // R: LowSpeedAttached     / W: ClearPortPower
#define OHCI_RHPS_CSC               (1u << 16) // R/WC: ConnectStatusChange
#define OHCI_RHPS_PESC              (1u << 17) // R/WC: PortEnableStatusChange
#define OHCI_RHPS_PSSC              (1u << 18) // R/WC: PortSuspendStatusChange
#define OHCI_RHPS_OCIC              (1u << 19) // R/WC: OverCurrentIndicatorChange
#define OHCI_RHPS_PRSC              (1u << 20) // R/WC: PortResetStatusChange

// HCCA offsets (256 bytes, 256-byte aligned).
#define OHCI_HCCA_INTR_TABLE(i)     ((i) * 4)
#define OHCI_HCCA_FRAME_NUMBER      0x80
#define OHCI_HCCA_DONE_HEAD         0x84

// Endpoint Descriptor (ED) offsets (16 bytes, 16-byte aligned).
#define OHCI_ED_FLAGS               0x00
#define OHCI_ED_TAILP               0x04
#define OHCI_ED_HEADP               0x08
#define OHCI_ED_NEXTED              0x0C

#define OHCI_ED_FA_SHIFT            0u
#define OHCI_ED_EN_SHIFT            7u
#define OHCI_ED_DIR_FROM_TD         (0u << 11)
#define OHCI_ED_DIR_OUT             (1u << 11)
#define OHCI_ED_DIR_IN              (2u << 11)
#define OHCI_ED_SPEED_LOW           (1u << 13)
#define OHCI_ED_SKIP                (1u << 14)
#define OHCI_ED_MPS_SHIFT           16u

#define OHCI_ED_HEADP_HALTED        (1u << 0)
#define OHCI_ED_HEADP_TOGGLE        (1u << 1)
#define OHCI_ED_PTR_MASK            0xFFFFFFF0u

// General Transfer Descriptor (TD) offsets (16 bytes, 16-byte aligned).
#define OHCI_TD_FLAGS               0x00
#define OHCI_TD_CBP                 0x04
#define OHCI_TD_NEXTTD              0x08
#define OHCI_TD_BE                  0x0C

#define OHCI_TD_ROUNDING            (1u << 18)
#define OHCI_TD_DP_SETUP            (0u << 19)
#define OHCI_TD_DP_OUT              (1u << 19)
#define OHCI_TD_DP_IN               (2u << 19)
#define OHCI_TD_DI_0                (0u << 21)
#define OHCI_TD_DI_NONE             (7u << 21)
#define OHCI_TD_TOGGLE_ED           (0u << 24)
#define OHCI_TD_TOGGLE_DATA0        (2u << 24)
#define OHCI_TD_TOGGLE_DATA1        (3u << 24)
#define OHCI_TD_CC_SHIFT            28u
#define OHCI_TD_CC_MASK             (0xFu << 28)
#define OHCI_TD_CC_NOERROR          0u
#define OHCI_TD_CC_STALL            4u
#define OHCI_TD_CC_DATA_UNDERRUN    9u
#define OHCI_TD_CC_NOT_ACCESSED     0xFu

// Single 4 KB non-cached DMA page layout per OHCI controller.
// Keeping everything inside one physical page guarantees O(1) virt<->phys
// translation and prevents any buffer from crossing a 4 KB page boundary.
#define DMA_OFF_HCCA                0x000u // 256 B
#define DMA_OFF_PERIODIC_DUMMY_ED   0x100u //  16 B
#define DMA_OFF_CTRL_ED             0x110u //  16 B
#define DMA_OFF_CTRL_TD(i)          (0x120u + ((i) * 16u)) // 6 TDs (96 B)
#define DMA_OFF_CTRL_SETUP          0x180u //  32 B (8-byte USB SETUP packet)
#define DMA_OFF_BULK_ED             0x1A0u //  16 B
#define DMA_OFF_CTRL_DATA           0x200u // 1024 B (control transfer payload)
#define DMA_CTRL_DATA_MAX           1024u

// Bulk TDs at 0x600..0x6FF: one per 4 KB page of the bulk buffer plus the
// dummy tail. They sit below DMA_OFF_INTR_BASE, so the done-queue drain
// skips them the same way it skips control TDs.
#define DMA_OFF_BULK_TD(i)          (0x600u + ((i) * 16u))
#define DMA_BULK_TD_MAX             8u
#define DMA_BULK_BUF_SIZE           (DMA_BULK_TD_MAX * PAGE_SIZE)

// 9 interrupt endpoint slots at 0x700..0xFFF (256 B each):
//   +0x00: ED (16 B)
//   +0x10..+0x8F: 8 TDs (128 B: 7 active + 1 dummy)
//   +0x90..+0xFF: 7 x 16 B data buffers (112 B)
#define DMA_OFF_INTR_BASE           0x700u
#define DMA_INTR_SLOT_STRIDE        0x100u
#define DMA_INTR_TD_COUNT           8u
#define DMA_INTR_BUF_COUNT          7u
#define DMA_INTR_BUF_SIZE           16u
#define DMA_INTR_OFF_ED             0x00u
#define DMA_INTR_OFF_TD(i)          (0x10u + ((i) * 16u))
#define DMA_INTR_OFF_BUF(i)         (0x90u + ((i) * 16u))

// Callback invoked when an interrupt IN transfer completes.
typedef VOID (*OHCI_INTR_CALLBACK)(
    PVOID Context,
    const UCHAR *Data,
    ULONG Length
    );

typedef struct _OHCI_INTR_SLOT {
    BOOLEAN InUse;
    UCHAR DevAddr;
    UCHAR Endpoint;
    UCHAR MaxPacketSize;
    BOOLEAN LowSpeed;
    ULONG RequestLen;
    ULONG TailTdIndex;
    UCHAR TdBufIndex[DMA_INTR_TD_COUNT]; // Which data buffer each TD currently owns
    BOOLEAN NeedsRecovery;
    UCHAR LastErrorCc;
    ULONG StallRetries;
    OHCI_INTR_CALLBACK Callback;
    PVOID CallbackContext;
} OHCI_INTR_SLOT, *POHCI_INTR_SLOT;

struct _USB_DEVICE;

typedef struct _USB_PORT {
    UCHAR Address; // Zero until configuration succeeds.
    UCHAR Attempts;
} USB_PORT, *PUSB_PORT;

typedef struct _OHCI_CONTROLLER {
    ULONG Index;
    ULONG PciBus;
    ULONG PciDevice;
    ULONG PciFunction;
    USHORT VendorId;
    USHORT DeviceId;
    UCHAR RevisionId;
    UCHAR InterruptLine;
    ULONG Errata;

    PHYSICAL_ADDRESS MmioPhys;
    PUCHAR MmioBase;

    PUCHAR DmaVirt;
    ULONG DmaPhys;
    PUCHAR BulkBufVirt;
    ULONG BulkPagePhys[DMA_BULK_TD_MAX];
    KMUTEX IoMutex;

    ULONG NumPorts;
    ULONG PowerOnDelayMs;
    USB_PORT Ports[OHCI_MAX_ROOT_PORTS];

    struct _USB_DEVICE *Devices[OHCI_MAX_USB_DEVICES];
    OHCI_INTR_SLOT IntrSlots[OHCI_MAX_INTR_SLOTS];
    ULONG ActiveIntrMask;
} OHCI_CONTROLLER, *POHCI_CONTROLLER;

// Endian-safe MMIO / DMA accessors (handles Mac99 big-endian bus + MSR_LE swizzling).
BOOLEAN OhciBusIsLittleEndian(VOID);
VOID OhciSetBootLog(BOOLEAN Enabled);
VOID OhciBootLogStr(const CHAR *Msg);

// Format via NT's MSVC-compiled _snprintf directly so we never hit the GCC vs MS PPC va_list mismatch.
#define OhciBootLog(fmt, ...) do { \
    CHAR _oblBuf[192]; \
    _snprintf(_oblBuf, sizeof(_oblBuf) - 1, fmt, ##__VA_ARGS__); \
    _oblBuf[sizeof(_oblBuf) - 1] = '\0'; \
    OhciBootLogStr(_oblBuf); \
} while (0)
ULONG OhciRead32(PVOID Base, ULONG Offset);
VOID OhciWrite32(PVOID Base, ULONG Offset, ULONG Value);
VOID OhciDmaWriteBytes(PVOID DmaBase, ULONG Offset, const VOID *Src, ULONG Length);
VOID OhciDmaReadBytes(PVOID Dst, PVOID DmaBase, ULONG Offset, ULONG Length);
VOID OhciDmaZero(PVOID DmaBase, ULONG Offset, ULONG Length);

// Timing helper (PASSIVE_LEVEL sleep in ms).
VOID OhciSleepMs(ULONG Milliseconds);

// Controller lifecycle & transfers.
ULONG OhciDiscoverControllers(POHCI_CONTROLLER Controllers, ULONG MaxControllers);
NTSTATUS OhciInitController(POHCI_CONTROLLER Hc);
VOID OhciShutdownController(POHCI_CONTROLLER Hc);

NTSTATUS OhciControlTransfer(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    BOOLEAN LowSpeed,
    USHORT MaxPacketSize0,
    const UCHAR SetupPacket[8],
    PVOID DataBuffer,
    ULONG DataLength,
    BOOLEAN DataIn,
    PULONG BytesTransferred
    );

NTSTATUS OhciBulkTransfer(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    UCHAR Endpoint,
    BOOLEAN DataIn,
    USHORT MaxPacketSize,
    PUCHAR DataToggle,
    PVOID DataBuffer,
    ULONG DataLength,
    PULONG BytesTransferred,
    BOOLEAN *StalledOut
    );

LONG OhciOpenIntrEndpoint(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    UCHAR Endpoint,
    BOOLEAN LowSpeed,
    USHORT MaxPacketSize,
    ULONG RequestLen,
    OHCI_INTR_CALLBACK Callback,
    PVOID CallbackContext
    );

VOID OhciCloseIntrEndpoint(POHCI_CONTROLLER Hc, LONG SlotIndex);
VOID OhciClearIntrHalt(POHCI_CONTROLLER Hc, LONG SlotIndex, BOOLEAN ResetToggle);
VOID OhciDrainDoneQueue(POHCI_CONTROLLER Hc);
VOID OhciCheckHealth(POHCI_CONTROLLER Hc);
VOID OhciScanRootHub(POHCI_CONTROLLER Hc);

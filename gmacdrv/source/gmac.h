// Apple GMAC (SunGEM) NDIS 4 miniport driver structures and prototypes.
#pragma once

#include <ndis.h>
#include "gmac_regs.h"

// Call the exported NDIS routine instead of an NT4/XP struct-offset macro.
#undef NdisMSendResourcesAvailable
NTSYSAPI VOID NTAPI NdisMSendResourcesAvailable(
    IN NDIS_HANDLE MiniportAdapterHandle
    );

// NT kernel APIs used directly for halunin-safe PCI scanning and non-cached DMA pages.
NTSYSAPI ULONG NTAPI HalGetBusDataByOffset(
    IN BUS_DATA_TYPE BusDataType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN PVOID Buffer,
    IN ULONG Offset,
    IN ULONG Length
    );

NTSYSAPI ULONG NTAPI HalSetBusDataByOffset(
    IN BUS_DATA_TYPE BusDataType,
    IN ULONG BusNumber,
    IN ULONG SlotNumber,
    IN PVOID Buffer,
    IN ULONG Offset,
    IN ULONG Length
    );

NTSYSAPI BOOLEAN NTAPI HalTranslateBusAddress(
    IN INTERFACE_TYPE InterfaceType,
    IN ULONG BusNumber,
    IN PHYSICAL_ADDRESS BusAddress,
    IN OUT PULONG AddressSpace,
    OUT PPHYSICAL_ADDRESS TranslatedAddress
    );

NTSYSAPI PVOID NTAPI MmMapIoSpace(
    IN PHYSICAL_ADDRESS PhysicalAddress,
    IN ULONG NumberOfBytes,
    IN MEMORY_CACHING_TYPE CacheEnable
    );

NTSYSAPI VOID NTAPI MmUnmapIoSpace(
    IN PVOID BaseAddress,
    IN ULONG NumberOfBytes
    );

NTSYSAPI PVOID NTAPI MmAllocateNonCachedMemory(
    IN ULONG NumberOfBytes
    );

NTSYSAPI VOID NTAPI MmFreeNonCachedMemory(
    IN PVOID BaseAddress,
    IN ULONG NumberOfBytes
    );

NTSYSAPI PHYSICAL_ADDRESS NTAPI MmGetPhysicalAddress(
    IN PVOID BaseAddress
    );

NTSYSAPI VOID NTAPI KeStallExecutionProcessor(
    IN ULONG MicroSeconds
    );

// Ring geometry:
// One 4 KB page holds both 2 KB-aligned descriptor rings:
//   TX ring (128 * 16 = 2048 bytes) at +0x000
//   RX ring (128 * 16 = 2048 bytes) at +0x800
// Packet DMA buffers are 2048 bytes each (2 per 4 KB non-cached page, never crossing a page boundary).
#define GMAC_TX_RING_SIZE               128u
#define GMAC_TX_RING_MASK               (GMAC_TX_RING_SIZE - 1u)
#define GMAC_RX_RING_SIZE               128u
#define GMAC_RX_RING_MASK               (GMAC_RX_RING_SIZE - 1u)

#define GMAC_TX_DESC_OFFSET             0x0000u
#define GMAC_RX_DESC_OFFSET             0x0800u
#define GMAC_DESC_SIZE                  16u

#define GMAC_BUF_STRIDE                 2048u
#define GMAC_TX_PAGES                   (GMAC_TX_RING_SIZE / 2u)
#define GMAC_RX_PAGES                   (GMAC_RX_RING_SIZE / 2u)

#define GMAC_ETH_HEADER_SIZE            14u
#define GMAC_ETH_MAX_DATA               1500u
#define GMAC_ETH_MAX_FRAME              1514u
#define GMAC_ETH_MIN_FRAME              60u
#define GMAC_RX_MAX_BUF_SIZE            1536u
#define GMAC_MAX_MCAST_LIST             64u

#define GMAC_ALLOC_TAG                  'CAMG'

typedef enum _GMAC_PHY_KIND {
    GmacPhyGeneric = 0,
    GmacPhyBcm5201,
    GmacPhyBcm5221,
    GmacPhyBcm5241,
    GmacPhyBcm5400,
    GmacPhyBcm5401,
    GmacPhyBcm5411,
    GmacPhyBcm5421,
    GmacPhyMarvell
} GMAC_PHY_KIND;

typedef struct _GMAC_ADAPTER {
    NDIS_HANDLE             MiniportHandle;
    NDIS_MINIPORT_INTERRUPT Interrupt;
    BOOLEAN                 InterruptRegistered;
    NDIS_MINIPORT_TIMER     LinkTimer;
    BOOLEAN                 TimerInitialized;
    BOOLEAN                 ShutdownRegistered;

    // PCI & bus state
    ULONG                   PciBus;
    ULONG                   PciDevice;
    ULONG                   PciFunction;
    USHORT                  VendorId;
    USHORT                  DeviceId;
    UCHAR                   RevisionId;
    UCHAR                   InterruptLine;
    BOOLEAN                 BusIsLittleEndian;
    BOOLEAN                 InEmulator;
    PHYSICAL_ADDRESS        MmioPhys;
    PUCHAR                  MmioBase;

    // KeyLargo MacIO mapping (for PHY reset GPIO on real Core99 hardware; mapped at PASSIVE_LEVEL)
    ULONG                   MacIoPhys;
    PUCHAR                  MacIoBase;

    // DMA memory: 1 ring page + 16 TX buffer pages + 32 RX buffer pages (all 4 KB non-cached)
    PUCHAR                  RingVirt;
    ULONG                   RingPhys;
    PUCHAR                  TxPages[GMAC_TX_PAGES];
    ULONG                   TxPagePhys[GMAC_TX_PAGES];
    PUCHAR                  RxPages[GMAC_RX_PAGES];
    ULONG                   RxPagePhys[GMAC_RX_PAGES];

    // Ring indices
    ULONG                   TxHead;     // Next descriptor to submit
    ULONG                   TxTail;     // Next descriptor awaiting completion
    ULONG                   RxNext;     // Next RX descriptor to inspect
    ULONG                   RxKick;     // Last value written to RXDMA_KICK

    // Staging buffers in normal cached kernel RAM for NDIS indicate/send copy
    UCHAR                   RxStaging[GMAC_BUF_STRIDE];
    UCHAR                   TxStaging[GMAC_BUF_STRIDE];

    // Hardware state & cached config
    ULONG                   TxFifoSize;
    ULONG                   RxFifoSize;
    ULONG                   RxPauseOff;
    ULONG                   RxPauseOn;
    ULONG                   IntMask;
    ULONG                   PendingStatus;
    ULONG                   PacketFilter;
    ULONG                   LookaheadSize;
    BOOLEAN                 MacRunning;
    BOOLEAN                 TxResourceStalled;
    BOOLEAN                 NeedsReset;
    ULONG                   WatchdogTxTail;
    ULONG                   WatchdogTxStallTicks;

    // MAC addresses & multicast filter
    UCHAR                   PermanentAddress[6];
    UCHAR                   CurrentAddress[6];
    ULONG                   McastCount;
    UCHAR                   McastList[GMAC_MAX_MCAST_LIST][6];

    // PHY / link state
    ULONG                   PhyAddr;
    ULONG                   PhyId;
    GMAC_PHY_KIND           PhyKind;
    BOOLEAN                 PhyIsGigabit;
    BOOLEAN                 LinkUp;
    ULONG                   LinkSpeedMbps; // 10, 100, or 1000
    BOOLEAN                 FullDuplex;
    BOOLEAN                 PauseEnabled;
    ULONG                   LinkDownTicks;

    // Statistics
    ULONG                   TxOk;
    ULONG                   RxOk;
    ULONG                   TxErrors;
    ULONG                   RxErrors;
    ULONG                   RxNoBuffer;
    ULONG                   RxAlignErrors;
    ULONG                   TxOneCollision;
    ULONG                   TxMoreCollisions;
    ULONG                   RxCrcErrors;
} GMAC_ADAPTER, *PGMAC_ADAPTER;

// Hardware / endianness helpers (gmac_hw.c).
BOOLEAN GmacDetectBusLittleEndian(VOID);
BOOLEAN GmacDetectInEmulator(VOID);
ULONG GmacRead32(PGMAC_ADAPTER Adapter, ULONG Offset);
VOID GmacWrite32(PGMAC_ADAPTER Adapter, ULONG Offset, ULONG Value);
VOID GmacDmaWrite64(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, ULONG Lo, ULONG Hi);
VOID GmacDmaRead64(PGMAC_ADAPTER Adapter, PVOID Base, ULONG Offset, PULONG Lo, PULONG Hi);
VOID GmacDmaWriteBytes(PGMAC_ADAPTER Adapter, PVOID DmaBase, ULONG Offset, const VOID *Src, ULONG Length);
VOID GmacDmaReadBytes(PGMAC_ADAPTER Adapter, VOID *Dst, PVOID DmaBase, ULONG Offset, ULONG Length);

BOOLEAN GmacFindPciAdapter(PGMAC_ADAPTER Adapter);
BOOLEAN GmacAllocateDma(PGMAC_ADAPTER Adapter);
VOID GmacFreeDma(PGMAC_ADAPTER Adapter);
VOID GmacReadInitialMacAddress(PGMAC_ADAPTER Adapter);
BOOLEAN GmacInitHardware(PGMAC_ADAPTER Adapter);
BOOLEAN GmacResetChip(PGMAC_ADAPTER Adapter, BOOLEAN ReprobePhy);
VOID GmacStopHardware(PGMAC_ADAPTER Adapter);
VOID GmacUpdateFilter(PGMAC_ADAPTER Adapter);
BOOLEAN GmacPollLink(PGMAC_ADAPTER Adapter);
VOID GmacReclaimTx(PGMAC_ADAPTER Adapter);
VOID GmacProcessRx(PGMAC_ADAPTER Adapter);
NDIS_STATUS GmacTransmitPacket(PGMAC_ADAPTER Adapter, PNDIS_PACKET Packet);
BOOLEAN GmacHandleAbnormal(PGMAC_ADAPTER Adapter, ULONG Status);
BOOLEAN GmacCheckHardwareHealth(PGMAC_ADAPTER Adapter);

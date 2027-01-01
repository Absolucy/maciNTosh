// Apple GMAC (SunGEM) NDIS 4 Miniport callbacks and OID handlers for Windows NT 4.0 PowerPC.
#include "gmac.h"

static const NDIS_OID s_SupportedOids[] = {
    OID_GEN_SUPPORTED_LIST,
    OID_GEN_HARDWARE_STATUS,
    OID_GEN_MEDIA_SUPPORTED,
    OID_GEN_MEDIA_IN_USE,
    OID_GEN_MAXIMUM_LOOKAHEAD,
    OID_GEN_MAXIMUM_FRAME_SIZE,
    OID_GEN_LINK_SPEED,
    OID_GEN_TRANSMIT_BUFFER_SPACE,
    OID_GEN_RECEIVE_BUFFER_SPACE,
    OID_GEN_TRANSMIT_BLOCK_SIZE,
    OID_GEN_RECEIVE_BLOCK_SIZE,
    OID_GEN_VENDOR_ID,
    OID_GEN_VENDOR_DESCRIPTION,
    OID_GEN_CURRENT_PACKET_FILTER,
    OID_GEN_CURRENT_LOOKAHEAD,
    OID_GEN_DRIVER_VERSION,
    OID_GEN_MAXIMUM_TOTAL_SIZE,
    OID_GEN_MAC_OPTIONS,
    OID_GEN_MEDIA_CONNECT_STATUS,
    OID_GEN_MAXIMUM_SEND_PACKETS,
    OID_GEN_VENDOR_DRIVER_VERSION,
    OID_GEN_XMIT_OK,
    OID_GEN_RCV_OK,
    OID_GEN_XMIT_ERROR,
    OID_GEN_RCV_ERROR,
    OID_GEN_RCV_NO_BUFFER,
    OID_802_3_PERMANENT_ADDRESS,
    OID_802_3_CURRENT_ADDRESS,
    OID_802_3_MULTICAST_LIST,
    OID_802_3_MAXIMUM_LIST_SIZE,
    OID_802_3_RCV_ERROR_ALIGNMENT,
    OID_802_3_XMIT_ONE_COLLISION,
    OID_802_3_XMIT_MORE_COLLISIONS,
};

static const CHAR s_VendorDesc[] = "Apple GMAC (SunGEM) Ethernet Adapter";

static VOID GmacDisableInterrupt(IN NDIS_HANDLE MiniportAdapterContext) {
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    if (adapter->MmioBase != NULL) {
        GmacWrite32(adapter, GREG_IMASK, 0xFFFFFFFFu);
    }
}

static VOID GmacEnableInterrupt(IN NDIS_HANDLE MiniportAdapterContext) {
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    if (adapter->MmioBase != NULL && adapter->MacRunning) {
        GmacWrite32(adapter, GREG_IMASK, adapter->IntMask);
    }
}

static VOID GmacISR(
    OUT PBOOLEAN    InterruptRecognized,
    OUT PBOOLEAN    QueueMiniportHandleInterrupt,
    IN  NDIS_HANDLE MiniportAdapterContext
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    ULONG stat, active;

    if (adapter->MmioBase == NULL) {
        *InterruptRecognized = FALSE;
        *QueueMiniportHandleInterrupt = FALSE;
        return;
    }

    // Reading GREG_STAT atomically latches & clears bits 0..6.
    stat = GmacRead32(adapter, GREG_STAT);
    active = (stat & ~GREG_STAT_TXNR_MASK) & ~adapter->IntMask;
    if (active == 0) {
        *InterruptRecognized = FALSE;
        *QueueMiniportHandleInterrupt = FALSE;
        return;
    }

    adapter->PendingStatus |= (stat & ~GREG_STAT_TXNR_MASK);
    GmacWrite32(adapter, GREG_IMASK, 0xFFFFFFFFu);
    *InterruptRecognized = TRUE;
    *QueueMiniportHandleInterrupt = TRUE;
}

typedef struct _GMAC_SYNC_STATUS {
    PGMAC_ADAPTER Adapter;
    ULONG         Status;
} GMAC_SYNC_STATUS;

static BOOLEAN GmacGrabPendingStatus(IN PVOID SyncContext) {
    GMAC_SYNC_STATUS *ctx = (GMAC_SYNC_STATUS *)SyncContext;
    PGMAC_ADAPTER adapter = ctx->Adapter;
    ULONG stat = GmacRead32(adapter, GREG_STAT) & ~GREG_STAT_TXNR_MASK;
    ctx->Status = adapter->PendingStatus | stat;
    adapter->PendingStatus = 0;
    return TRUE;
}

static VOID GmacHandleInterrupt(IN NDIS_HANDLE MiniportAdapterContext) {
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    GMAC_SYNC_STATUS syncCtx;
    ULONG status = 0;
    ULONG rounds;

    if (adapter->MmioBase == NULL || !adapter->MacRunning) {
        return;
    }

    for (rounds = 0; rounds < 4u; rounds++) {
        if (adapter->InterruptRegistered) {
            syncCtx.Adapter = adapter;
            syncCtx.Status = 0;
            NdisMSynchronizeWithInterrupt(&adapter->Interrupt, GmacGrabPendingStatus, &syncCtx);
            status = syncCtx.Status;
        } else {
            status = adapter->PendingStatus;
            adapter->PendingStatus = 0;
        }

        if (rounds > 0 && (status & GREG_STAT_EVENTS) == 0) {
            break;
        }

        if ((status & GREG_STAT_ABNORMAL) != 0) {
            if (GmacHandleAbnormal(adapter, status)) {
                break;
            }
        }

        GmacReclaimTx(adapter);
        GmacProcessRx(adapter);
    }

    // Re-enable hardware interrupts.
    GmacEnableInterrupt(MiniportAdapterContext);
}

static VOID GmacLinkTimerCallback(
    IN PVOID SystemSpecific1,
    IN PVOID FunctionContext,
    IN PVOID SystemSpecific2,
    IN PVOID SystemSpecific3
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)FunctionContext;
    (VOID)SystemSpecific1;
    (VOID)SystemSpecific2;
    (VOID)SystemSpecific3;

    if (adapter->MmioBase == NULL || !adapter->MacRunning) {
        return;
    }

    if (GmacPollLink(adapter)) {
        NdisMIndicateStatus(
            adapter->MiniportHandle,
            adapter->LinkUp ? NDIS_STATUS_MEDIA_CONNECT : NDIS_STATUS_MEDIA_DISCONNECT,
            NULL,
            0
            );
        NdisMIndicateStatusComplete(adapter->MiniportHandle);
    }

    // Backstop against any missed interrupt on shared MPIC lines.
    GmacReclaimTx(adapter);
    GmacProcessRx(adapter);
}

static NDIS_STATUS GmacSend(
    IN NDIS_HANDLE  MiniportAdapterContext,
    IN PNDIS_PACKET Packet,
    IN UINT         Flags
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    (VOID)Flags;

    if (adapter->MmioBase == NULL || !adapter->MacRunning) {
        return NDIS_STATUS_FAILURE;
    }
    return GmacTransmitPacket(adapter, Packet);
}

static NDIS_STATUS GmacTransferData(
    OUT PNDIS_PACKET Packet,
    OUT PUINT        BytesTransferred,
    IN  NDIS_HANDLE  MiniportAdapterContext,
    IN  NDIS_HANDLE  MiniportReceiveContext,
    IN  UINT         ByteOffset,
    IN  UINT         BytesToTransfer
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    PNDIS_BUFFER curBuf = NULL;
    UINT srcPos = GMAC_ETH_HEADER_SIZE + ByteOffset;
    UINT remaining = BytesToTransfer;
    UINT copied = 0;

    (VOID)MiniportReceiveContext;

    if (srcPos > GMAC_BUF_STRIDE) {
        *BytesTransferred = 0;
        return NDIS_STATUS_FAILURE;
    }
    if (srcPos + remaining > GMAC_BUF_STRIDE) {
        remaining = GMAC_BUF_STRIDE - srcPos;
    }

    NdisQueryPacket(Packet, NULL, NULL, &curBuf, NULL);
    while (curBuf != NULL && remaining > 0) {
        PVOID va = NULL;
        UINT len = 0;
        NdisQueryBuffer(curBuf, &va, &len);
        if (va != NULL && len > 0) {
            UINT chunk = (len < remaining) ? len : remaining;
            NdisMoveMemory(va, adapter->RxStaging + srcPos + copied, chunk);
            copied += chunk;
            remaining -= chunk;
        }
        NdisGetNextBuffer(curBuf, &curBuf);
    }

    *BytesTransferred = copied;
    return NDIS_STATUS_SUCCESS;
}

static NDIS_STATUS GmacQueryInformation(
    IN  NDIS_HANDLE MiniportAdapterContext,
    IN  NDIS_OID    Oid,
    IN  PVOID       InformationBuffer,
    IN  ULONG       InformationBufferLength,
    OUT PULONG      BytesWritten,
    OUT PULONG      BytesNeeded
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;
    ULONG genericUlong = 0;
    USHORT genericUshort = 0;
    const VOID *src = &genericUlong;
    ULONG srcLen = sizeof(ULONG);

    *BytesWritten = 0;
    *BytesNeeded = 0;

    switch (Oid) {
    case OID_GEN_SUPPORTED_LIST:
        src = s_SupportedOids;
        srcLen = sizeof(s_SupportedOids);
        break;

    case OID_GEN_HARDWARE_STATUS:
        genericUlong = (ULONG)NdisHardwareStatusReady;
        break;

    case OID_GEN_MEDIA_SUPPORTED:
    case OID_GEN_MEDIA_IN_USE:
        genericUlong = (ULONG)NdisMedium802_3;
        break;

    case OID_GEN_MAXIMUM_LOOKAHEAD:
    case OID_GEN_MAXIMUM_FRAME_SIZE:
        genericUlong = GMAC_ETH_MAX_DATA;
        break;

    case OID_GEN_CURRENT_LOOKAHEAD:
        genericUlong = adapter->LookaheadSize;
        break;

    case OID_GEN_MAXIMUM_TOTAL_SIZE:
    case OID_GEN_TRANSMIT_BLOCK_SIZE:
    case OID_GEN_RECEIVE_BLOCK_SIZE:
        genericUlong = GMAC_ETH_MAX_FRAME;
        break;

    case OID_GEN_TRANSMIT_BUFFER_SPACE:
        genericUlong = GMAC_TX_RING_SIZE * GMAC_ETH_MAX_FRAME;
        break;

    case OID_GEN_RECEIVE_BUFFER_SPACE:
        genericUlong = GMAC_RX_RING_SIZE * GMAC_ETH_MAX_FRAME;
        break;

    case OID_GEN_LINK_SPEED:
        // NDIS link speed is in units of 100 bps.
        genericUlong = adapter->LinkSpeedMbps * 10000u;
        break;

    case OID_GEN_VENDOR_ID:
        genericUlong = ((ULONG)adapter->PermanentAddress[0] << 16) |
                       ((ULONG)adapter->PermanentAddress[1] << 8) |
                       (ULONG)adapter->PermanentAddress[2];
        break;

    case OID_GEN_VENDOR_DESCRIPTION:
        src = s_VendorDesc;
        srcLen = sizeof(s_VendorDesc);
        break;

    case OID_GEN_VENDOR_DRIVER_VERSION:
        genericUlong = 0x00010000u;
        break;

    case OID_GEN_DRIVER_VERSION:
        genericUshort = 0x0400u;
        src = &genericUshort;
        srcLen = sizeof(USHORT);
        break;

    case OID_GEN_CURRENT_PACKET_FILTER:
        genericUlong = adapter->PacketFilter;
        break;

    case OID_GEN_MAC_OPTIONS:
        genericUlong = NDIS_MAC_OPTION_TRANSFERS_NOT_PEND |
                       NDIS_MAC_OPTION_RECEIVE_SERIALIZED |
                       NDIS_MAC_OPTION_COPY_LOOKAHEAD_DATA |
                       NDIS_MAC_OPTION_NO_LOOPBACK;
        break;

    case OID_GEN_MEDIA_CONNECT_STATUS:
        genericUlong = adapter->LinkUp ? (ULONG)NdisMediaStateConnected : (ULONG)NdisMediaStateDisconnected;
        break;

    case OID_GEN_MAXIMUM_SEND_PACKETS:
        genericUlong = 1u;
        break;

    case OID_GEN_XMIT_OK:
        genericUlong = adapter->TxOk;
        break;

    case OID_GEN_RCV_OK:
        genericUlong = adapter->RxOk;
        break;

    case OID_GEN_XMIT_ERROR:
        genericUlong = adapter->TxErrors;
        break;

    case OID_GEN_RCV_ERROR:
        genericUlong = adapter->RxErrors;
        break;

    case OID_GEN_RCV_NO_BUFFER:
        genericUlong = adapter->RxNoBuffer;
        break;

    case OID_802_3_PERMANENT_ADDRESS:
        src = adapter->PermanentAddress;
        srcLen = 6u;
        break;

    case OID_802_3_CURRENT_ADDRESS:
        src = adapter->CurrentAddress;
        srcLen = 6u;
        break;

    case OID_802_3_MULTICAST_LIST:
        src = adapter->McastList;
        srcLen = adapter->McastCount * 6u;
        break;

    case OID_802_3_MAXIMUM_LIST_SIZE:
        genericUlong = GMAC_MAX_MCAST_LIST;
        break;

    case OID_802_3_RCV_ERROR_ALIGNMENT:
        genericUlong = adapter->RxAlignErrors;
        break;

    case OID_802_3_XMIT_ONE_COLLISION:
        genericUlong = adapter->TxOneCollision;
        break;

    case OID_802_3_XMIT_MORE_COLLISIONS:
        genericUlong = adapter->TxMoreCollisions;
        break;

    default:
        return NDIS_STATUS_INVALID_OID;
    }

    if (srcLen > InformationBufferLength) {
        *BytesNeeded = srcLen;
        return NDIS_STATUS_BUFFER_TOO_SHORT;
    }
    if (srcLen > 0) {
        NdisMoveMemory(InformationBuffer, src, srcLen);
    }
    *BytesWritten = srcLen;
    return NDIS_STATUS_SUCCESS;
}

static NDIS_STATUS GmacSetInformation(
    IN  NDIS_HANDLE MiniportAdapterContext,
    IN  NDIS_OID    Oid,
    IN  PVOID       InformationBuffer,
    IN  ULONG       InformationBufferLength,
    OUT PULONG      BytesRead,
    OUT PULONG      BytesNeeded
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;

    *BytesRead = 0;
    *BytesNeeded = 0;

    switch (Oid) {
    case OID_GEN_CURRENT_PACKET_FILTER: {
        ULONG filter;
        if (InformationBufferLength < sizeof(ULONG)) {
            *BytesNeeded = sizeof(ULONG);
            return NDIS_STATUS_INVALID_LENGTH;
        }
        NdisMoveMemory(&filter, InformationBuffer, sizeof(ULONG));
        if ((filter & ~(NDIS_PACKET_TYPE_DIRECTED | NDIS_PACKET_TYPE_MULTICAST |
                        NDIS_PACKET_TYPE_ALL_MULTICAST | NDIS_PACKET_TYPE_BROADCAST |
                        NDIS_PACKET_TYPE_PROMISCUOUS)) != 0) {
            return NDIS_STATUS_NOT_SUPPORTED;
        }
        adapter->PacketFilter = filter;
        GmacUpdateFilter(adapter);
        *BytesRead = sizeof(ULONG);
        return NDIS_STATUS_SUCCESS;
    }

    case OID_GEN_CURRENT_LOOKAHEAD: {
        ULONG lookahead;
        if (InformationBufferLength < sizeof(ULONG)) {
            *BytesNeeded = sizeof(ULONG);
            return NDIS_STATUS_INVALID_LENGTH;
        }
        NdisMoveMemory(&lookahead, InformationBuffer, sizeof(ULONG));
        if (lookahead > GMAC_ETH_MAX_DATA) {
            return NDIS_STATUS_INVALID_LENGTH;
        }
        adapter->LookaheadSize = lookahead;
        *BytesRead = sizeof(ULONG);
        return NDIS_STATUS_SUCCESS;
    }

    case OID_802_3_MULTICAST_LIST: {
        ULONG count;
        if ((InformationBufferLength % 6u) != 0) {
            return NDIS_STATUS_INVALID_LENGTH;
        }
        count = InformationBufferLength / 6u;
        if (count > GMAC_MAX_MCAST_LIST) {
            return NDIS_STATUS_MULTICAST_FULL;
        }
        if (count > 0) {
            NdisMoveMemory(adapter->McastList, InformationBuffer, InformationBufferLength);
        }
        adapter->McastCount = count;
        GmacUpdateFilter(adapter);
        *BytesRead = InformationBufferLength;
        return NDIS_STATUS_SUCCESS;
    }

    default:
        return NDIS_STATUS_INVALID_OID;
    }
}

static BOOLEAN GmacCheckForHang(IN NDIS_HANDLE MiniportAdapterContext) {
    return GmacCheckHardwareHealth((PGMAC_ADAPTER)MiniportAdapterContext);
}

static NDIS_STATUS GmacReset(
    OUT PBOOLEAN    AddressingReset,
    IN  NDIS_HANDLE MiniportAdapterContext
    )
{
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)MiniportAdapterContext;

    *AddressingReset = FALSE;
    GmacStopHardware(adapter);
    if (!GmacResetChip(adapter, (BOOLEAN)!adapter->LinkUp)) {
        return NDIS_STATUS_FAILURE;
    }
    GmacEnableInterrupt(MiniportAdapterContext);
    return NDIS_STATUS_SUCCESS;
}

static VOID GmacShutdown(IN PVOID ShutdownContext) {
    PGMAC_ADAPTER adapter = (PGMAC_ADAPTER)ShutdownContext;
    GmacStopHardware(adapter);
}

static VOID GmacCleanupAdapter(PGMAC_ADAPTER Adapter) {
    if (Adapter->TimerInitialized) {
        BOOLEAN cancelled = FALSE;
        NdisMCancelTimer(&Adapter->LinkTimer, &cancelled);
        Adapter->TimerInitialized = FALSE;
    }
    if (Adapter->ShutdownRegistered) {
        NdisMDeregisterAdapterShutdownHandler(Adapter->MiniportHandle);
        Adapter->ShutdownRegistered = FALSE;
    }
    GmacStopHardware(Adapter);
    if (Adapter->InterruptRegistered) {
        NdisMDeregisterInterrupt(&Adapter->Interrupt);
        Adapter->InterruptRegistered = FALSE;
    }
    GmacFreeDma(Adapter);
    if (Adapter->MacIoBase != NULL) {
        MmUnmapIoSpace(Adapter->MacIoBase, PAGE_SIZE);
        Adapter->MacIoBase = NULL;
    }
    if (Adapter->MmioBase != NULL) {
        MmUnmapIoSpace(Adapter->MmioBase, GMAC_MMIO_MAP_SIZE);
        Adapter->MmioBase = NULL;
    }
    NdisFreeMemory(Adapter, sizeof(GMAC_ADAPTER), 0);
}

static VOID GmacHalt(IN NDIS_HANDLE MiniportAdapterContext) {
    GmacCleanupAdapter((PGMAC_ADAPTER)MiniportAdapterContext);
}

static NDIS_STATUS GmacInitialize(
    OUT PNDIS_STATUS OpenErrorStatus,
    OUT PUINT        SelectedMediumIndex,
    IN  PNDIS_MEDIUM MediumArray,
    IN  UINT         MediumArraySize,
    IN  NDIS_HANDLE  MiniportAdapterHandle,
    IN  NDIS_HANDLE  WrapperConfigurationContext
    )
{
    PGMAC_ADAPTER adapter = NULL;
    NDIS_STATUS status;
    NDIS_HANDLE cfgHandle = NULL;
    UINT i;
    BOOLEAN foundMedium = FALSE;

    *OpenErrorStatus = NDIS_STATUS_SUCCESS;

    for (i = 0; i < MediumArraySize; i++) {
        if (MediumArray[i] == NdisMedium802_3) {
            *SelectedMediumIndex = i;
            foundMedium = TRUE;
            break;
        }
    }
    if (!foundMedium) {
        return NDIS_STATUS_UNSUPPORTED_MEDIA;
    }

    status = NdisAllocateMemory((PVOID *)&adapter, sizeof(GMAC_ADAPTER), 0, (NDIS_PHYSICAL_ADDRESS){ .QuadPart = -1 });
    if (status != NDIS_STATUS_SUCCESS || adapter == NULL) {
        return NDIS_STATUS_RESOURCES;
    }
    NdisZeroMemory(adapter, sizeof(GMAC_ADAPTER));

    adapter->MiniportHandle = MiniportAdapterHandle;
    adapter->BusIsLittleEndian = GmacDetectBusLittleEndian();
    adapter->InEmulator = GmacDetectInEmulator();
    adapter->LookaheadSize = GMAC_ETH_MAX_DATA;
    adapter->PacketFilter = NDIS_PACKET_TYPE_DIRECTED | NDIS_PACKET_TYPE_BROADCAST;

    // Tell NDIS our adapter context and PCI bus type before registering interrupts.
    NdisMSetAttributes(
        MiniportAdapterHandle,
        (NDIS_HANDLE)adapter,
        TRUE,
        NdisInterfacePci
        );

    if (!GmacFindPciAdapter(adapter)) {
        DbgPrint("[gmac] no Apple GMAC / SunGEM controller found on PCI\n");
        GmacCleanupAdapter(adapter);
        return NDIS_STATUS_ADAPTER_NOT_FOUND;
    }

    if (!GmacAllocateDma(adapter)) {
        DbgPrint("[gmac] failed to allocate non-cached DMA rings/buffers\n");
        GmacCleanupAdapter(adapter);
        return NDIS_STATUS_RESOURCES;
    }

    // Read MAC address before soft-reset, then allow registry NetworkAddress override.
    GmacReadInitialMacAddress(adapter);

    NdisOpenConfiguration(&status, &cfgHandle, WrapperConfigurationContext);
    if (status == NDIS_STATUS_SUCCESS && cfgHandle != NULL) {
        PVOID netAddr = NULL;
        UINT netAddrLen = 0;
        NdisReadNetworkAddress(&status, &netAddr, &netAddrLen, cfgHandle);
        if (status == NDIS_STATUS_SUCCESS && netAddr != NULL && netAddrLen == 6u) {
            const UCHAR *a = (const UCHAR *)netAddr;
            if ((a[0] & 0x01u) == 0 && (a[0] | a[1] | a[2] | a[3] | a[4] | a[5]) != 0) {
                NdisMoveMemory(adapter->CurrentAddress, a, 6u);
                DbgPrint("[gmac] registry NetworkAddress override %02x:%02x:%02x:%02x:%02x:%02x\n",
                    a[0], a[1], a[2], a[3], a[4], a[5]);
            }
        }
        NdisCloseConfiguration(cfgHandle);
    }

    if (!GmacInitHardware(adapter)) {
        GmacCleanupAdapter(adapter);
        return NDIS_STATUS_HARD_ERRORS;
    }

    status = NdisMRegisterInterrupt(
        &adapter->Interrupt,
        MiniportAdapterHandle,
        adapter->InterruptLine,
        adapter->InterruptLine,
        TRUE,
        TRUE,
        NdisInterruptLevelSensitive
        );
    if (status != NDIS_STATUS_SUCCESS) {
        DbgPrint("[gmac] NdisMRegisterInterrupt(irq=%u) failed: %08x\n",
            adapter->InterruptLine, status);
        GmacCleanupAdapter(adapter);
        return NDIS_STATUS_ADAPTER_NOT_READY;
    }
    adapter->InterruptRegistered = TRUE;

    NdisMRegisterAdapterShutdownHandler(MiniportAdapterHandle, adapter, GmacShutdown);
    adapter->ShutdownRegistered = TRUE;

    NdisMInitializeTimer(&adapter->LinkTimer, MiniportAdapterHandle, GmacLinkTimerCallback, adapter);
    adapter->TimerInitialized = TRUE;
    NdisMSetPeriodicTimer(&adapter->LinkTimer, 1000u);

    GmacEnableInterrupt((NDIS_HANDLE)adapter);
    DbgPrint("[gmac] initialized successfully (irq=%u)\n", adapter->InterruptLine);
    return NDIS_STATUS_SUCCESS;
}

NTSTATUS DriverEntry(
    IN PDRIVER_OBJECT  DriverObject,
    IN PUNICODE_STRING RegistryPath
    )
{
    NDIS_HANDLE wrapperHandle = NULL;
    NDIS_MINIPORT_CHARACTERISTICS chars;
    NDIS_STATUS status;

    NdisMInitializeWrapper(&wrapperHandle, DriverObject, RegistryPath, NULL);

    NdisZeroMemory(&chars, sizeof(chars));
    chars.MajorNdisVersion = 4;
    chars.MinorNdisVersion = 0;
    chars.CheckForHangHandler = GmacCheckForHang;
    chars.DisableInterruptHandler = GmacDisableInterrupt;
    chars.EnableInterruptHandler = GmacEnableInterrupt;
    chars.HaltHandler = GmacHalt;
    chars.HandleInterruptHandler = GmacHandleInterrupt;
    chars.InitializeHandler = GmacInitialize;
    chars.ISRHandler = GmacISR;
    chars.QueryInformationHandler = GmacQueryInformation;
    chars.ReconfigureHandler = NULL;
    chars.ResetHandler = GmacReset;
    chars.SendHandler = GmacSend;
    chars.SetInformationHandler = GmacSetInformation;
    chars.TransferDataHandler = GmacTransferData;
    chars.ReturnPacketHandler = NULL;
    chars.SendPacketsHandler = NULL;
    chars.AllocateCompleteHandler = NULL;

    status = NdisMRegisterMiniport(wrapperHandle, &chars, sizeof(chars));
    if (status != NDIS_STATUS_SUCCESS) {
        NdisTerminateWrapper(wrapperHandle, NULL);
        return status;
    }

    return STATUS_SUCCESS;
}

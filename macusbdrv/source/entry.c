// Mac99 OHCI USB driver entry point, IRP dispatch, and polling thread.
#include "ohci.h"
#include "usb.h"
#include "keyboard.h"
#include "mouse.h"
#include "ramdisk.h"
#include "usbms.h"

#define RUNTIME_BLOCK (*(PULONG **)(0x8000403C))

static OHCI_CONTROLLER g_Controllers[OHCI_MAX_CONTROLLERS];
static ULONG g_ControllerCount = 0;
static volatile BOOLEAN g_StopPolling = FALSE;
static PVOID g_PollThreadObject = NULL;

static NTSTATUS MacUsbCreateClose(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    (VOID)DeviceObject;
    Irp->IoStatus.Status = STATUS_SUCCESS;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS MacUsbInternalDeviceControl(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    if (DeviceObject == KbdDeviceObject) {
        return KbdIoctl(DeviceObject, Irp);
    }
    if (DeviceObject == MouDeviceObject) {
        return MouIoctl(DeviceObject, Irp);
    }
    Irp->IoStatus.Status = STATUS_INVALID_DEVICE_REQUEST;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_INVALID_DEVICE_REQUEST;
}

static NTSTATUS MacUsbRead(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    if (DeviceObject == RamdiskDeviceObject) {
        return RamdiskRead(DeviceObject, Irp);
    }
    if (UsbMsIsDevice(DeviceObject)) {
        return UsbMsReadWrite(DeviceObject, Irp);
    }
    Irp->IoStatus.Status = STATUS_INVALID_DEVICE_REQUEST;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_INVALID_DEVICE_REQUEST;
}

static NTSTATUS MacUsbWrite(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    if (DeviceObject == RamdiskDeviceObject) {
        return RamdiskWrite(DeviceObject, Irp);
    }
    if (UsbMsIsDevice(DeviceObject)) {
        return UsbMsReadWrite(DeviceObject, Irp);
    }
    Irp->IoStatus.Status = STATUS_INVALID_DEVICE_REQUEST;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_INVALID_DEVICE_REQUEST;
}

static NTSTATUS MacUsbDeviceControl(PDEVICE_OBJECT DeviceObject, PIRP Irp) {
    if (UsbTreeQuery(DeviceObject, Irp)) return STATUS_SUCCESS;
    if (DeviceObject == RamdiskDeviceObject) {
        return RamdiskIoctl(DeviceObject, Irp);
    }
    if (UsbMsIsDevice(DeviceObject)) {
        return UsbMsDeviceControl(DeviceObject, Irp);
    }
    Irp->IoStatus.Status = STATUS_INVALID_DEVICE_REQUEST;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_INVALID_DEVICE_REQUEST;
}

#ifdef USB_DIAG
// [probe] lines for bring-up: the boot log stays on through DriverEntry, so a
// hang shows which step it stopped at
NTSYSAPI VOID NTAPI HalDisplayString(PUCHAR String);
#endif

NTSYSAPI NTSTATUS NTAPI ZwOpenSymbolicLinkObject(
    OUT PHANDLE LinkHandle,
    IN ACCESS_MASK DesiredAccess,
    IN POBJECT_ATTRIBUTES ObjectAttributes
    );

static BOOLEAN MacUsbDriveCExists(VOID) {
    UNICODE_STRING name;
    OBJECT_ATTRIBUTES oa;
    HANDLE hLink = NULL;
    NTSTATUS st;

    RtlInitUnicodeString(&name, L"\\DosDevices\\C:");
    InitializeObjectAttributes(&oa, &name, OBJ_CASE_INSENSITIVE, NULL, NULL);
    st = ZwOpenSymbolicLinkObject(&hLink, SYMBOLIC_LINK_QUERY, &oa);
    if (NT_SUCCESS(st)) {
        ZwClose(hLink);
        return TRUE;
    }
    return FALSE;
}

static VOID MacUsbPollThread(PVOID Context) {
    ULONG tick = 0;
    BOOLEAN flushedDeferredDisks = FALSE;
    (VOID)Context;

    // Beat 100% CPU foreground apps (e.g., Pinball) so HID input never starves.
    KeSetPriorityThread(KeGetCurrentThread(), LOW_REALTIME_PRIORITY + 1);

#ifdef USB_DIAG
    HalDisplayString((PUCHAR)"[probe] poll thread started\r\n");
#endif
    DbgPrint("[macusb] polling thread started (%u controller(s))\n", g_ControllerCount);

    while (!g_StopPolling) {
        ULONG i;
        UCHAR pendingLeds = 0;
        BOOLEAN updateLeds = KbdConsumePendingLeds(&pendingLeds);

        if (!flushedDeferredDisks && (MacUsbDriveCExists() || tick >= 200u)) {
            flushedDeferredDisks = TRUE;
            UsbMsFlushDeferredDisks();
        }

        for (i = 0; i < g_ControllerCount; i++) {
            POHCI_CONTROLLER hc = &g_Controllers[i];
            if (hc->MmioBase == NULL || hc->DmaVirt == NULL) {
                continue;
            }

            OhciDrainDoneQueue(hc);
            UsbRecoverStalledEndpoints(hc);

            if (updateLeds) {
                UsbSetAllKeyboardLeds(hc, pendingLeds);
            }

            if ((tick % 100u) == 0) {
                OhciCheckHealth(hc);
                OhciScanRootHub(hc);
            }
            if ((tick % 200u) == 100u) {
                UsbPollHubs(hc);
            }
        }
        if (tick % 100u == 0) UsbPublishTree(g_Controllers, g_ControllerCount);
#ifdef USB_DIAG
        if (tick == 0) HalDisplayString((PUCHAR)"[probe] first poll done\r\n");
#endif
        tick++;
        OhciSleepMs(5);
    }

    DbgPrint("[macusb] polling thread exiting\n");
    PsTerminateSystemThread(STATUS_SUCCESS);
}

static VOID MacUsbUnload(PDRIVER_OBJECT DriverObject) {
    ULONG i;
    (VOID)DriverObject;

    g_StopPolling = TRUE;
    if (g_PollThreadObject != NULL) {
        KeWaitForSingleObject(g_PollThreadObject, Executive, KernelMode, FALSE, NULL);
        ObDereferenceObject(g_PollThreadObject);
        g_PollThreadObject = NULL;
    }

    UsbTreeStop();
    UsbMsShutdown();
    for (i = 0; i < g_ControllerCount; i++) {
        OhciShutdownController(&g_Controllers[i]);
    }
    g_ControllerCount = 0;

    RamdiskShutdown();
    MouShutdown();
    KbdShutdown();
    DbgPrint("[macusb] unloaded\n");
}

NTSTATUS DriverEntry(PDRIVER_OBJECT DriverObject, PUNICODE_STRING RegistryPath) {
    ULONG ibat3l = 0;
    PULONG *rtBlock = RUNTIME_BLOCK;
    ULONG i;
    HANDLE threadHandle = NULL;
    NTSTATUS status;

    __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
    OhciSetBootLog(TRUE);
    OhciBootLog("\r\n[macusb] start IBAT3L=%08x\r\n", ibat3l);
    if (rtBlock != NULL) {
        DbgPrint(
            "[macusb] runtime: emu=%u decr=%08x cuda=%u no_adb=%u\n",
            (ULONG)rtBlock[1],
            (ULONG)rtBlock[2],
            (ULONG)rtBlock[4],
            (ULONG)rtBlock[6]
            );
    }

    DriverObject->DriverUnload = MacUsbUnload;
    DriverObject->MajorFunction[IRP_MJ_CREATE] = MacUsbCreateClose;
    DriverObject->MajorFunction[IRP_MJ_CLOSE] = MacUsbCreateClose;
    DriverObject->MajorFunction[IRP_MJ_INTERNAL_DEVICE_CONTROL] = MacUsbInternalDeviceControl;
    DriverObject->MajorFunction[IRP_MJ_READ] = MacUsbRead;
    DriverObject->MajorFunction[IRP_MJ_WRITE] = MacUsbWrite;
    DriverObject->MajorFunction[IRP_MJ_DEVICE_CONTROL] = MacUsbDeviceControl;

    // Expose ARC firmware's drivers.img ramdisk if no floppy device exists yet.
    RamdiskInit(DriverObject);

    g_ControllerCount = OhciDiscoverControllers(g_Controllers, OHCI_MAX_CONTROLLERS);
    OhciBootLog("[macusb] found %u OHCI\r\n", g_ControllerCount);

    if (g_ControllerCount == 0) {
        OhciSetBootLog(FALSE);
        return (RamdiskDeviceObject != NULL) ? STATUS_SUCCESS : STATUS_NO_SUCH_DEVICE;
    }

    // Create keyboard/mouse port devices and start mass-storage worker before scanning USB.
    KbdInit(DriverObject, RegistryPath);
    MouInit(DriverObject, RegistryPath);
    UsbMsInit(DriverObject);

    for (i = 0; i < g_ControllerCount; i++) {
        status = OhciInitController(&g_Controllers[i]);
        if (!NT_SUCCESS(status)) {
            OhciBootLog("[macusb] OHCI#%u init fail %08x\r\n", i, status);
            continue;
        }

        // Give failed ports a second reset before NT looks for its boot disk.
        OhciScanRootHub(&g_Controllers[i]);
        OhciScanRootHub(&g_Controllers[i]);
        UsbPollHubs(&g_Controllers[i]);
        UsbPollHubs(&g_Controllers[i]);
    }

    // Boot-time USB drives get drive letters from NT4's IoAssignDriveLetters;
    // drives hot-plugged after this point assign their own \DosDevices\X: links.
    UsbMsSetBootScanComplete();

#ifdef USB_DIAG
    OhciBootLog("[probe] scan done, creating USB tree\r\n");
#else
    OhciBootLog("[macusb] init done\r\n");
    OhciSetBootLog(FALSE);
#endif

    UsbTreeInit(DriverObject);
#ifdef USB_DIAG
    OhciBootLog("[probe] publishing USB tree\r\n");
#endif
    UsbPublishTree(g_Controllers, g_ControllerCount);

#ifdef USB_DIAG
    OhciBootLog("[probe] creating poll thread\r\n");
#endif
    status = PsCreateSystemThread(
        &threadHandle,
        THREAD_ALL_ACCESS,
        NULL,
        NULL,
        NULL,
        MacUsbPollThread,
        NULL
        );
#ifdef USB_DIAG
    OhciBootLog("[probe] thread status %08x\r\n", status);
#endif
    if (NT_SUCCESS(status)) {
        ObReferenceObjectByHandle(
            threadHandle,
            THREAD_ALL_ACCESS,
            NULL,
            KernelMode,
            &g_PollThreadObject,
            NULL
            );
        ZwClose(threadHandle);
    } else {
        DbgPrint("[macusb] PsCreateSystemThread failed (%08x)\n", status);
    }

#ifdef USB_DIAG
    OhciBootLog("[probe] leaving DriverEntry\r\n");
    OhciSetBootLog(FALSE);
#endif
    return STATUS_SUCCESS;
}

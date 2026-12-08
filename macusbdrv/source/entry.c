// Mac99 OHCI USB driver entry point and polling thread.
#include "ohci.h"
#include "usb.h"

#define RUNTIME_BLOCK (*(PULONG **)(0x8000403C))

static OHCI_CONTROLLER g_Controllers[OHCI_MAX_CONTROLLERS];
static ULONG g_ControllerCount = 0;
static volatile BOOLEAN g_StopPolling = FALSE;
static PVOID g_PollThreadObject = NULL;

static VOID MacUsbPollThread(PVOID Context) {
    ULONG tick = 0;
    (VOID)Context;

    DbgPrint("[macusb] polling thread started (%u controller(s))\n", g_ControllerCount);

    while (!g_StopPolling) {
        ULONG i;
        for (i = 0; i < g_ControllerCount; i++) {
            POHCI_CONTROLLER hc = &g_Controllers[i];
            if (hc->MmioBase == NULL || hc->DmaVirt == NULL) {
                continue;
            }

            // Drain completed interrupt IN transfers every 10 ms.
            OhciDrainDoneQueue(hc);

            // Check root hub & external hubs for hotplug every ~200 ms.
            if ((tick % 20u) == 0) {
                OhciScanRootHub(hc, FALSE);
                UsbPollHubs(hc);
            }
        }
        tick++;
        OhciSleepMs(10);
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

    for (i = 0; i < g_ControllerCount; i++) {
        OhciShutdownController(&g_Controllers[i]);
    }
    g_ControllerCount = 0;
    DbgPrint("[macusb] unloaded\n");
}

NTSTATUS DriverEntry(PDRIVER_OBJECT DriverObject, PUNICODE_STRING RegistryPath) {
    ULONG ibat3l = 0;
    PULONG *rtBlock = RUNTIME_BLOCK;
    ULONG i;
    HANDLE threadHandle = NULL;
    NTSTATUS status;

    (VOID)RegistryPath;

    __asm__ __volatile__("mfspr %0, 535" : "=r"(ibat3l));
    DbgPrint(
        "[macusb] DriverEntry: IBAT3L=%08x (bus=%s) rtBlock=%p\n",
        ibat3l,
        OhciBusIsLittleEndian() ? "LE" : "BE",
        rtBlock
        );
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

    g_ControllerCount = OhciDiscoverControllers(g_Controllers, OHCI_MAX_CONTROLLERS);
    DbgPrint("[macusb] discovered %u OHCI controller(s)\n", g_ControllerCount);

    if (g_ControllerCount == 0) {
        return STATUS_NO_SUCH_DEVICE;
    }

    for (i = 0; i < g_ControllerCount; i++) {
        status = OhciInitController(&g_Controllers[i]);
        if (!NT_SUCCESS(status)) {
            DbgPrint("[macusb] OHCI#%u init failed (%08x)\n", i, status);
            continue;
        }

        // Initial root-hub and external-hub scan right at boot.
        OhciScanRootHub(&g_Controllers[i], TRUE);
        UsbPollHubs(&g_Controllers[i]);
        // Second pass catches devices behind a newly enumerated external hub.
        UsbPollHubs(&g_Controllers[i]);
    }

    status = PsCreateSystemThread(
        &threadHandle,
        THREAD_ALL_ACCESS,
        NULL,
        NULL,
        NULL,
        MacUsbPollThread,
        NULL
        );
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

    return STATUS_SUCCESS;
}

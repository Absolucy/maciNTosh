// Only the enumeration thread walks Devices. Readers receive a pointer-free copy.
#include "ohci.h"
#include "usb.h"
#include "../../inc/macinfo.h"

static MAC_TREE tree;
static KSPIN_LOCK lock;
static PDEVICE_OBJECT control;
static UNICODE_STRING link;

VOID UsbPublishTree(POHCI_CONTROLLER controllers, ULONG count) {
    KIRQL irql;
    ULONG i, j, k;
    KeAcquireSpinLock(&lock, &irql);
    RtlZeroMemory(&tree, sizeof(tree));
    for (i = 0; i < count; i++) {
        POHCI_CONTROLLER hc = &controllers[i];
        if (!hc->MmioBase || !hc->DmaVirt) continue;
        tree.Active |= 1u << i;
        for (j = 1; j < OHCI_MAX_USB_DEVICES; j++) {
            PUSB_DEVICE d = hc->Devices[j];
            MAC_NODE *n;
            if (!d || tree.Count >= sizeof(tree.Nodes)/sizeof(tree.Nodes[0])) continue;
            n = &tree.Nodes[tree.Count++];
            n->Controller = (UCHAR)i;
            n->Address = d->Address;
            n->Parent = d->ParentHubAddr;
            n->Port = d->ParentPort;
            n->LowSpeed = d->LowSpeed;
            n->Hub = d->IsHub;
            n->Vendor = d->VendorId;
            n->Product = d->ProductId;
            for (k = 0; k < d->NumHidInterfaces; k++) {
                n->Keyboard |= d->HidInterfaces[k].Kind == UsbHidKeyboard;
                n->Mouse |= d->HidInterfaces[k].Kind == UsbHidMouse;
            }
            for (k = 0; k < sizeof(n->Name)-1 && d->Product[k]; k++)
                n->Name[k] = d->Product[k];
        }
    }
    KeReleaseSpinLock(&lock, irql);
}

VOID UsbTreeInit(PDRIVER_OBJECT driver) {
    UNICODE_STRING name;
    KeInitializeSpinLock(&lock);
    RtlInitUnicodeString(&name, L"\\Device\\MacUsbTree");
    RtlInitUnicodeString(&link, L"\\DosDevices\\MacUsbTree");
    if (!NT_SUCCESS(IoCreateDevice(driver, 0, &name, FILE_DEVICE_UNKNOWN, 0, FALSE, &control)))
        return;
    if (!NT_SUCCESS(IoCreateSymbolicLink(&link, &name))) {
        IoDeleteDevice(control);
        control = NULL;
    }
}

VOID UsbTreeStop(VOID) {
    if (control) {
        IoDeleteSymbolicLink(&link);
        IoDeleteDevice(control);
        control = NULL;
    }
}

BOOLEAN UsbTreeQuery(PDEVICE_OBJECT object, PIRP irp) {
    PIO_STACK_LOCATION sp = IoGetCurrentIrpStackLocation(irp);
    KIRQL irql;
    if (object != control || sp->Parameters.DeviceIoControl.IoControlCode != MAC_USB_QUERY ||
        sp->Parameters.DeviceIoControl.OutputBufferLength < sizeof(tree)) return FALSE;
    KeAcquireSpinLock(&lock, &irql);
    RtlCopyMemory(irp->AssociatedIrp.SystemBuffer, &tree, sizeof(tree));
    KeReleaseSpinLock(&lock, irql);
    irp->IoStatus.Status = STATUS_SUCCESS;
    irp->IoStatus.Information = sizeof(tree);
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return TRUE;
}

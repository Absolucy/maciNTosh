// USB 1.1 device enumeration, string decoding, hub port polling, and HID boot setup.
#include "usb.h"
#include "keyboard.h"
#include "mouse.h"
#include "usbms.h"

static VOID UsbBuildSetup(
    UCHAR Setup[8],
    UCHAR RequestType,
    UCHAR Request,
    USHORT Value,
    USHORT Index,
    USHORT Length
    )
{
    Setup[0] = RequestType;
    Setup[1] = Request;
    Setup[2] = (UCHAR)(Value & 0xFFu);
    Setup[3] = (UCHAR)((Value >> 8) & 0xFFu);
    Setup[4] = (UCHAR)(Index & 0xFFu);
    Setup[5] = (UCHAR)((Index >> 8) & 0xFFu);
    Setup[6] = (UCHAR)(Length & 0xFFu);
    Setup[7] = (UCHAR)((Length >> 8) & 0xFFu);
}

static USHORT UsbReadLe16(const UCHAR *p) {
    return (USHORT)((USHORT)p[0] | ((USHORT)p[1] << 8));
}

static NTSTATUS UsbGetDescriptor(
    POHCI_CONTROLLER Hc,
    UCHAR DevAddr,
    BOOLEAN LowSpeed,
    USHORT Mps0,
    UCHAR RequestType,
    UCHAR DescType,
    UCHAR DescIndex,
    USHORT LangId,
    PVOID Buffer,
    USHORT Length,
    PULONG BytesRead
    )
{
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        RequestType,
        USB_REQ_GET_DESCRIPTOR,
        (USHORT)(((USHORT)DescType << 8) | DescIndex),
        LangId,
        Length
        );
    return OhciControlTransfer(
        Hc, DevAddr, LowSpeed, Mps0,
        setup, Buffer, Length, TRUE, BytesRead
        );
}

static NTSTATUS UsbSetAddress(
    POHCI_CONTROLLER Hc,
    BOOLEAN LowSpeed,
    USHORT Mps0,
    UCHAR NewAddr
    )
{
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
        USB_REQ_SET_ADDRESS,
        NewAddr,
        0,
        0
        );
    return OhciControlTransfer(Hc, 0, LowSpeed, Mps0, setup, NULL, 0, FALSE, NULL);
}

static NTSTATUS UsbSetConfiguration(PUSB_DEVICE Dev, UCHAR ConfigValue) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
        USB_REQ_SET_CONFIGURATION,
        ConfigValue,
        0,
        0
        );
    return OhciControlTransfer(
        Dev->Controller, Dev->Address, Dev->LowSpeed, Dev->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static NTSTATUS UsbHidSetProtocol(PUSB_DEVICE Dev, UCHAR InterfaceNum, UCHAR Protocol) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        USB_HID_REQ_SET_PROTOCOL,
        Protocol,
        InterfaceNum,
        0
        );
    return OhciControlTransfer(
        Dev->Controller, Dev->Address, Dev->LowSpeed, Dev->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static NTSTATUS UsbHidSetIdle(PUSB_DEVICE Dev, UCHAR InterfaceNum, UCHAR Duration) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        USB_HID_REQ_SET_IDLE,
        (USHORT)((USHORT)Duration << 8),
        InterfaceNum,
        0
        );
    return OhciControlTransfer(
        Dev->Controller, Dev->Address, Dev->LowSpeed, Dev->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static NTSTATUS UsbHidSetReport(PUSB_DEVICE Dev, UCHAR InterfaceNum, UCHAR ReportType, UCHAR ReportId, const UCHAR *Data, USHORT Length) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        USB_HID_REQ_SET_REPORT,
        (USHORT)(((USHORT)ReportType << 8) | ReportId),
        InterfaceNum,
        Length
        );
    return OhciControlTransfer(
        Dev->Controller, Dev->Address, Dev->LowSpeed, Dev->MaxPacketSize0,
        setup, (PVOID)Data, Length, FALSE, NULL
        );
}

static NTSTATUS UsbClearEndpointHalt(PUSB_DEVICE Dev, UCHAR EndpointAddress) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_STANDARD | USB_RECIP_ENDPOINT,
        USB_REQ_CLEAR_FEATURE,
        USB_FEAT_ENDPOINT_HALT,
        EndpointAddress,
        0
        );
    return OhciControlTransfer(
        Dev->Controller, Dev->Address, Dev->LowSpeed, Dev->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static NTSTATUS UsbHubSetPortFeature(PUSB_DEVICE Hub, USHORT Port, USHORT Feature) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_OTHER,
        USB_REQ_SET_FEATURE,
        Feature,
        Port,
        0
        );
    return OhciControlTransfer(
        Hub->Controller, Hub->Address, Hub->LowSpeed, Hub->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static NTSTATUS UsbHubClearPortFeature(PUSB_DEVICE Hub, USHORT Port, USHORT Feature) {
    UCHAR setup[8];
    UsbBuildSetup(
        setup,
        USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_OTHER,
        USB_REQ_CLEAR_FEATURE,
        Feature,
        Port,
        0
        );
    return OhciControlTransfer(
        Hub->Controller, Hub->Address, Hub->LowSpeed, Hub->MaxPacketSize0,
        setup, NULL, 0, FALSE, NULL
        );
}

static NTSTATUS UsbHubGetPortStatus(PUSB_DEVICE Hub, USHORT Port, PUSHORT StatusOut, PUSHORT ChangeOut) {
    UCHAR setup[8];
    UCHAR buf[4];
    ULONG got = 0;
    NTSTATUS status;

    UsbBuildSetup(
        setup,
        USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_OTHER,
        USB_REQ_GET_STATUS,
        0,
        Port,
        4
        );
    RtlZeroMemory(buf, sizeof(buf));
    status = OhciControlTransfer(
        Hub->Controller, Hub->Address, Hub->LowSpeed, Hub->MaxPacketSize0,
        setup, buf, 4, TRUE, &got
        );
    if (!NT_SUCCESS(status) || got < 4) {
        return NT_SUCCESS(status) ? STATUS_IO_DEVICE_ERROR : status;
    }
    if (StatusOut != NULL) {
        *StatusOut = UsbReadLe16(&buf[0]);
    }
    if (ChangeOut != NULL) {
        *ChangeOut = UsbReadLe16(&buf[2]);
    }
    return STATUS_SUCCESS;
}

static VOID UsbGetStringAscii(
    PUSB_DEVICE Dev,
    UCHAR StringIndex,
    USHORT LangId,
    PCHAR OutBuf,
    ULONG OutBufSize
    )
{
    UCHAR raw[130];
    ULONG got = 0;
    ULONG i, outIdx = 0;
    NTSTATUS status;

    if (OutBufSize == 0) {
        return;
    }
    OutBuf[0] = '\0';
    if (StringIndex == 0) {
        return;
    }

    RtlZeroMemory(raw, sizeof(raw));
    status = UsbGetDescriptor(
        Dev->Controller,
        Dev->Address,
        Dev->LowSpeed,
        Dev->MaxPacketSize0,
        USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
        USB_DESC_STRING,
        StringIndex,
        LangId,
        raw,
        (USHORT)sizeof(raw),
        &got
        );
    if (!NT_SUCCESS(status) || got < 2 || raw[1] != USB_DESC_STRING) {
        return;
    }

    if (raw[0] < got) {
        got = raw[0];
    }
    for (i = 2; i + 1 < got && outIdx + 1 < OutBufSize; i += 2) {
        USHORT ch = UsbReadLe16(&raw[i]);
        OutBuf[outIdx++] = (ch >= 0x20 && ch <= 0x7E) ? (CHAR)ch : '?';
    }
    OutBuf[outIdx] = '\0';
}

static VOID UsbHidOnReport(PVOID Context, const UCHAR *Data, ULONG Length) {
    PUSB_HID_INTERFACE hid = (PUSB_HID_INTERFACE)Context;
    PUSB_DEVICE dev = hid->Device;

    hid->ReportCount++;

    if (hid->Kind == UsbHidKeyboard) {
        USB_KBD_REPORT rep;
        ULONG copyLen = (Length < sizeof(rep)) ? Length : sizeof(rep);
        RtlZeroMemory(&rep, sizeof(rep));
        RtlCopyMemory(&rep, Data, copyLen);

        if (hid->ReportCount <= 5) {
            DbgPrint(
                "[macusb] KBD#%u (dev %u, \"%s\") report #%u (len=%u): mod=%02x keys=%02x %02x %02x %02x %02x %02x\n",
                dev->Controller->Index, dev->Address, dev->Product,
                hid->ReportCount, Length,
                rep.Modifiers,
                rep.KeyCode[0], rep.KeyCode[1], rep.KeyCode[2],
                rep.KeyCode[3], rep.KeyCode[4], rep.KeyCode[5]
                );
        }
        KbdReadComplete((PUSB_KBD_REPORT)hid->LastReport, &rep);
    } else if (hid->Kind == UsbHidMouse) {
        if (hid->ReportCount <= 5) {
            UCHAR btn = (Length >= 1) ? Data[0] : 0;
            SCHAR dx = (Length >= 2) ? (SCHAR)Data[1] : 0;
            SCHAR dy = (Length >= 3) ? (SCHAR)Data[2] : 0;
            SCHAR dz = (Length >= 4) ? (SCHAR)Data[3] : 0;
            DbgPrint(
                "[macusb] MOU#%u (dev %u, \"%s\") report #%u (len=%u): btn=%02x dx=%d dy=%d dz=%d\n",
                dev->Controller->Index, dev->Address, dev->Product,
                hid->ReportCount, Length,
                btn, (LONG)dx, (LONG)dy, (LONG)dz
                );
        }
        MouReadComplete(&hid->LastReport[0], Data, Length);
    }
}

static VOID UsbInitHub(PUSB_DEVICE Dev) {
    USB_HUB_DESCRIPTOR hubDesc;
    ULONG got = 0;
    NTSTATUS status;
    ULONG p;

    RtlZeroMemory(&hubDesc, sizeof(hubDesc));
    status = UsbGetDescriptor(
        Dev->Controller,
        Dev->Address,
        Dev->LowSpeed,
        Dev->MaxPacketSize0,
        USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_DEVICE,
        USB_DESC_HUB,
        0,
        0,
        &hubDesc,
        sizeof(hubDesc),
        &got
        );
    if (!NT_SUCCESS(status) || got < sizeof(hubDesc)) {
        DbgPrint("[macusb] OHCI#%u dev %u: GET_DESCRIPTOR(Hub) failed (%08x, got=%u)\n",
            Dev->Controller->Index, Dev->Address, status, got);
        return;
    }

    Dev->IsHub = TRUE;
    Dev->HubNumPorts = hubDesc.bNbrPorts;
    if (Dev->HubNumPorts > USB_MAX_HUB_PORTS) {
        Dev->HubNumPorts = USB_MAX_HUB_PORTS;
    }
    Dev->HubPowerOnDelayMs = (ULONG)hubDesc.bPwrOn2PwrGood * 2u;
    if (Dev->HubPowerOnDelayMs < 20u) {
        Dev->HubPowerOnDelayMs = 20u;
    }

    DbgPrint("[macusb] OHCI#%u dev %u: USB Hub with %u downstream ports (powerDelay=%ums)\n",
        Dev->Controller->Index, Dev->Address, Dev->HubNumPorts, Dev->HubPowerOnDelayMs);

    for (p = 1; p <= Dev->HubNumPorts; p++) {
        UsbHubSetPortFeature(Dev, (USHORT)p, USB_HUB_FEAT_PORT_POWER);
    }
    OhciSleepMs(Dev->HubPowerOnDelayMs);
}

static VOID UsbParseConfigAndBind(PUSB_DEVICE Dev, const UCHAR *CfgBuf, ULONG CfgLen) {
    ULONG pos = 0;
    BOOLEAN inBootHid = FALSE;
    USB_HID_KIND curKind = UsbHidNone;
    UCHAR curIfaceNum = 0;
    BOOLEAN epBoundForIface = FALSE;

    BOOLEAN inMassStorage = FALSE;
    UCHAR msIfaceNum = 0;
    UCHAR msBulkInEp = 0, msBulkOutEp = 0;
    USHORT msBulkInMps = 0, msBulkOutMps = 0;
    BOOLEAN msBound = FALSE;

    while (pos + 2 <= CfgLen) {
        UCHAR len = CfgBuf[pos];
        UCHAR type = CfgBuf[pos + 1];
        if (len < 2 || pos + len > CfgLen) {
            break;
        }

        if (type == USB_DESC_INTERFACE && len >= sizeof(USB_INTERFACE_DESCRIPTOR)) {
            const USB_INTERFACE_DESCRIPTOR *iface =
                (const USB_INTERFACE_DESCRIPTOR *)&CfgBuf[pos];
            inBootHid = FALSE;
            curKind = UsbHidNone;
            epBoundForIface = FALSE;
            inMassStorage = FALSE;
            msBulkInEp = 0;
            msBulkOutEp = 0;
            msBulkInMps = 0;
            msBulkOutMps = 0;

            DbgPrint(
                "[macusb]   iface %u alt=%u eps=%u class=%02x.%02x.%02x\n",
                iface->bInterfaceNumber,
                iface->bAlternateSetting,
                iface->bNumEndpoints,
                iface->bInterfaceClass,
                iface->bInterfaceSubClass,
                iface->bInterfaceProtocol
                );

            if (iface->bAlternateSetting == 0 &&
                iface->bInterfaceClass == USB_CLASS_HID &&
                iface->bInterfaceSubClass == USB_HID_SUBCLASS_BOOT) {
                if (iface->bInterfaceProtocol == USB_HID_PROTO_KEYBOARD) {
                    inBootHid = TRUE;
                    curKind = UsbHidKeyboard;
                    curIfaceNum = iface->bInterfaceNumber;
                } else if (iface->bInterfaceProtocol == USB_HID_PROTO_MOUSE) {
                    inBootHid = TRUE;
                    curKind = UsbHidMouse;
                    curIfaceNum = iface->bInterfaceNumber;
                }
            } else if (iface->bAlternateSetting == 0 &&
                !msBound &&
                iface->bInterfaceClass == USB_CLASS_MASS_STORAGE &&
                iface->bInterfaceProtocol == USB_MSC_PROTO_BULK_ONLY) {
                inMassStorage = TRUE;
                msIfaceNum = iface->bInterfaceNumber;
            }
        } else if (type == USB_DESC_ENDPOINT && len >= sizeof(USB_ENDPOINT_DESCRIPTOR)) {
            const USB_ENDPOINT_DESCRIPTOR *ep =
                (const USB_ENDPOINT_DESCRIPTOR *)&CfgBuf[pos];
            USHORT mps = UsbReadLe16((const UCHAR *)&ep->wMaxPacketSize) & 0x07FFu;
            UCHAR epType = ep->bmAttributes & 0x03u;
            BOOLEAN isIn = (BOOLEAN)((ep->bEndpointAddress & 0x80u) != 0);

            DbgPrint(
                "[macusb]     ep 0x%02x (%s) type=%u mps=%u interval=%u\n",
                ep->bEndpointAddress,
                isIn ? "IN" : "OUT",
                epType,
                mps,
                ep->bInterval
                );

            if (inMassStorage && !msBound && epType == 2u) {
                if (isIn && msBulkInEp == 0) {
                    msBulkInEp = ep->bEndpointAddress;
                    msBulkInMps = (mps != 0) ? mps : 64u;
                } else if (!isIn && msBulkOutEp == 0) {
                    msBulkOutEp = ep->bEndpointAddress;
                    msBulkOutMps = (mps != 0) ? mps : 64u;
                }
                if (msBulkInEp != 0 && msBulkOutEp != 0) {
                    msBound = TRUE;
                    UsbMsAttachDevice(Dev, msIfaceNum, msBulkInEp, msBulkInMps, msBulkOutEp, msBulkOutMps);
                }
            }

            if (inBootHid && !epBoundForIface && isIn && epType == 3u) {
                if (Dev->NumHidInterfaces < USB_MAX_HID_INTERFACES) {
                    PUSB_HID_INTERFACE hid = &Dev->HidInterfaces[Dev->NumHidInterfaces];
                    NTSTATUS st;
                    ULONG reqLen;
                    LONG slot;

                    RtlZeroMemory(hid, sizeof(*hid));
                    hid->Kind = curKind;
                    hid->InterfaceNumber = curIfaceNum;
                    hid->EndpointAddress = ep->bEndpointAddress;
                    hid->MaxPacketSize = (mps != 0) ? mps : 8;
                    hid->Interval = ep->bInterval;
                    hid->IntrSlot = -1;
                    hid->Device = Dev;

                    st = UsbHidSetProtocol(Dev, curIfaceNum, USB_HID_PROTOCOL_BOOT);
                    if (!NT_SUCCESS(st)) {
                        DbgPrint("[macusb]   WARN: SET_PROTOCOL(boot) on dev %u iface %u failed (%08x)\n",
                            Dev->Address, curIfaceNum, st);
                    }
                    // Some non-Apple keyboards drop key-release reports under SET_IDLE(0);
                    // match Mac OS 9's 24 ms (6 * 4 ms) idle rate on 3rd-party keyboards.
                    {
                        UCHAR idleDuration = 0;
                        if (curKind == UsbHidKeyboard &&
                            Dev->VendorId != 0x05ACu &&
                            Dev->VendorId != 0x0627u) {
                            idleDuration = 6u;
                        }
                        st = UsbHidSetIdle(Dev, curIfaceNum, idleDuration);
                        if (!NT_SUCCESS(st)) {
                            DbgPrint("[macusb]   WARN: SET_IDLE(%u) on dev %u iface %u failed (%08x)\n",
                                idleDuration, Dev->Address, curIfaceNum, st);
                        }
                    }

                    reqLen = (curKind == UsbHidKeyboard) ? 8u : (ULONG)hid->MaxPacketSize;
                    if (reqLen > DMA_INTR_BUF_SIZE) {
                        reqLen = DMA_INTR_BUF_SIZE;
                    }

                    slot = OhciOpenIntrEndpoint(
                        Dev->Controller,
                        Dev->Address,
                        ep->bEndpointAddress,
                        Dev->LowSpeed,
                        hid->MaxPacketSize,
                        reqLen,
                        UsbHidOnReport,
                        hid
                        );
                    hid->IntrSlot = slot;
                    Dev->NumHidInterfaces++;
                    epBoundForIface = TRUE;

                    DbgPrint(
                        "[macusb] OHCI#%u dev %u: bound HID Boot %s (\"%s\", iface=%u, ep=0x%02x, mps=%u, slot=%d)\n",
                        Dev->Controller->Index,
                        Dev->Address,
                        (curKind == UsbHidKeyboard) ? "Keyboard" : "Mouse",
                        Dev->Product,
                        curIfaceNum,
                        ep->bEndpointAddress,
                        hid->MaxPacketSize,
                        slot
                        );
                }
            }
        }

        pos += len;
    }
}

static UCHAR UsbAllocAddress(POHCI_CONTROLLER Hc) {
    ULONG i;
    for (i = 1; i < OHCI_MAX_USB_DEVICES; i++) {
        if (Hc->Devices[i] == NULL) {
            return (UCHAR)i;
        }
    }
    return 0;
}

UCHAR UsbEnumerateDevice(
    POHCI_CONTROLLER Hc,
    UCHAR ParentHubAddr,
    UCHAR ParentPort,
    BOOLEAN LowSpeed
    )
{
    UCHAR devDescPrefix[8];
    USB_DEVICE_DESCRIPTOR devDesc;
    USB_CONFIG_DESCRIPTOR cfgHdr;
    UCHAR cfgBuf[DMA_CTRL_DATA_MAX];
    ULONG got = 0;
    USHORT mps0 = 8;
    USHORT langId = 0x0409;
    UCHAR newAddr;
    PUSB_DEVICE dev;
    NTSTATUS status;

    // Steps 1-3: Address-0 GET_DESCRIPTOR(8), SET_ADDRESS, and full GET_DESCRIPTOR(18).
    // Retry with progressive settle delays for slow USB 1.1 devices, NEC hubs, and Philips chips.
    newAddr = UsbAllocAddress(Hc);
    if (newAddr == 0) {
        DbgPrint("[macusb] OHCI#%u no free USB addresses\n", Hc->Index);
        return 0;
    }

    {
        static const ULONG kBackoffMs[3] = { 20u, 50u, 100u };
        ULONG attempt;
        BOOLEAN gotDevDesc = FALSE;

        for (attempt = 0; attempt < 3; attempt++) {
            if (attempt > 0) {
                OhciSleepMs(kBackoffMs[attempt]);
            }

            RtlZeroMemory(devDescPrefix, sizeof(devDescPrefix));
            got = 0;
            status = UsbGetDescriptor(
                Hc, 0, LowSpeed, 8,
                USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
                USB_DESC_DEVICE, 0, 0,
                devDescPrefix, 8, &got
                );
            if (!NT_SUCCESS(status) || got < 8 || devDescPrefix[7] == 0) {
                DbgPrint("[macusb] OHCI#%u hub=%u port=%u: GET_DESCRIPTOR(8) try %u failed (%08x, got=%u)\n",
                    Hc->Index, ParentHubAddr, ParentPort, attempt + 1, status, got);
                continue;
            }
            mps0 = devDescPrefix[7];

            status = UsbSetAddress(Hc, LowSpeed, mps0, newAddr);
            if (!NT_SUCCESS(status)) {
                DbgPrint("[macusb] OHCI#%u hub=%u port=%u: SET_ADDRESS(%u) try %u failed (%08x)\n",
                    Hc->Index, ParentHubAddr, ParentPort, newAddr, attempt + 1, status);
                continue;
            }
            OhciSleepMs(15);

            RtlZeroMemory(&devDesc, sizeof(devDesc));
            got = 0;
            status = UsbGetDescriptor(
                Hc, newAddr, LowSpeed, mps0,
                USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
                USB_DESC_DEVICE, 0, 0,
                &devDesc, sizeof(devDesc), &got
                );
            if (NT_SUCCESS(status) && got >= sizeof(devDesc)) {
                gotDevDesc = TRUE;
                break;
            }
            DbgPrint("[macusb] OHCI#%u dev %u: GET_DESCRIPTOR(18) try %u failed (%08x, got=%u)\n",
                Hc->Index, newAddr, attempt + 1, status, got);
        }

        if (!gotDevDesc) {
            return 0;
        }
    }

    dev = (PUSB_DEVICE)ExAllocatePoolWithTag(NonPagedPool, sizeof(USB_DEVICE), 'BSUM');
    if (dev == NULL) {
        return 0;
    }
    RtlZeroMemory(dev, sizeof(*dev));
    dev->Controller = Hc;
    dev->Address = newAddr;
    dev->ParentHubAddr = ParentHubAddr;
    dev->ParentPort = ParentPort;
    dev->LowSpeed = LowSpeed;
    dev->MaxPacketSize0 = (devDesc.bMaxPacketSize0 != 0) ? devDesc.bMaxPacketSize0 : mps0;
    dev->VendorId = UsbReadLe16((const UCHAR *)&devDesc.idVendor);
    dev->ProductId = UsbReadLe16((const UCHAR *)&devDesc.idProduct);
    dev->BcdUsb = UsbReadLe16((const UCHAR *)&devDesc.bcdUSB);
    dev->DeviceClass = devDesc.bDeviceClass;
    dev->DeviceSubClass = devDesc.bDeviceSubClass;
    dev->DeviceProtocol = devDesc.bDeviceProtocol;
    Hc->Devices[newAddr] = dev;

    // Step 4: Query supported language ID and Manufacturer / Product strings.
    {
        UCHAR langBuf[8];
        ULONG langGot = 0;
        RtlZeroMemory(langBuf, sizeof(langBuf));
        if (NT_SUCCESS(UsbGetDescriptor(
                Hc, newAddr, LowSpeed, dev->MaxPacketSize0,
                USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
                USB_DESC_STRING, 0, 0,
                langBuf, sizeof(langBuf), &langGot)) && langGot >= 4) {
            langId = UsbReadLe16(&langBuf[2]);
        }
    }
    UsbGetStringAscii(dev, devDesc.iManufacturer, langId, dev->Manufacturer, sizeof(dev->Manufacturer));
    UsbGetStringAscii(dev, devDesc.iProduct, langId, dev->Product, sizeof(dev->Product));

    OhciBootLog(
        "[macusb] OHCI#%u dev %u p%u %s %04x:%04x \"%s\"\r\n",
        Hc->Index, dev->Address, ParentPort,
        LowSpeed ? "LS" : "FS",
        dev->VendorId, dev->ProductId,
        dev->Product
        );

    if (devDesc.bNumConfigurations == 0) {
        return newAddr;
    }

    // Step 5: Read Configuration Descriptor header, then full total length.
    RtlZeroMemory(&cfgHdr, sizeof(cfgHdr));
    status = UsbGetDescriptor(
        Hc, newAddr, LowSpeed, dev->MaxPacketSize0,
        USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
        USB_DESC_CONFIGURATION, 0, 0,
        &cfgHdr, sizeof(cfgHdr), &got
        );
    if (!NT_SUCCESS(status) || got < sizeof(cfgHdr)) {
        DbgPrint("[macusb] OHCI#%u dev %u: GET_DESCRIPTOR(Config hdr) failed (%08x, got=%u)\n",
            Hc->Index, newAddr, status, got);
        return newAddr;
    }

    {
        USHORT totalLen = UsbReadLe16((const UCHAR *)&cfgHdr.wTotalLength);
        if (totalLen < sizeof(cfgHdr)) {
            totalLen = sizeof(cfgHdr);
        }
        if (totalLen > sizeof(cfgBuf)) {
            totalLen = sizeof(cfgBuf);
        }

        RtlZeroMemory(cfgBuf, totalLen);
        status = UsbGetDescriptor(
            Hc, newAddr, LowSpeed, dev->MaxPacketSize0,
            USB_DIR_IN | USB_TYPE_STANDARD | USB_RECIP_DEVICE,
            USB_DESC_CONFIGURATION, 0, 0,
            cfgBuf, totalLen, &got
            );
        if (!NT_SUCCESS(status) || got < sizeof(cfgHdr)) {
            DbgPrint("[macusb] OHCI#%u dev %u: GET_DESCRIPTOR(Config %u B) failed (%08x)\n",
                Hc->Index, newAddr, totalLen, status);
            return newAddr;
        }

        // Step 6: Activate configuration.
        status = UsbSetConfiguration(dev, cfgHdr.bConfigurationValue);
        if (!NT_SUCCESS(status)) {
            DbgPrint("[macusb] OHCI#%u dev %u: SET_CONFIGURATION(%u) failed (%08x)\n",
                Hc->Index, newAddr, cfgHdr.bConfigurationValue, status);
            return newAddr;
        }

        // Step 7: Walk interfaces/endpoints and bind HID boot devices.
        UsbParseConfigAndBind(dev, cfgBuf, got);
    }

    // Step 8: If this device is an external USB hub, initialize its downstream ports.
    if (dev->DeviceClass == USB_CLASS_HUB) {
        UsbInitHub(dev);
    }

    return newAddr;
}

VOID UsbDetachDevice(POHCI_CONTROLLER Hc, UCHAR DevAddr) {
    PUSB_DEVICE dev;
    ULONG i;

    if (DevAddr == 0 || DevAddr >= OHCI_MAX_USB_DEVICES) {
        return;
    }
    dev = Hc->Devices[DevAddr];
    if (dev == NULL) {
        return;
    }

    // Recursively detach any downstream devices if this was a hub.
    if (dev->IsHub) {
        for (i = 0; i < dev->HubNumPorts; i++) {
            if (dev->HubPortDevAddr[i] != 0) {
                UsbDetachDevice(Hc, dev->HubPortDevAddr[i]);
                dev->HubPortDevAddr[i] = 0;
            }
        }
    }

    UsbMsDetachDevice(dev);

    for (i = 0; i < dev->NumHidInterfaces; i++) {
        if (dev->HidInterfaces[i].IntrSlot >= 0) {
            OhciCloseIntrEndpoint(Hc, dev->HidInterfaces[i].IntrSlot);
            dev->HidInterfaces[i].IntrSlot = -1;
        }
        if (dev->HidInterfaces[i].Kind == UsbHidKeyboard) {
            KbdReleaseAll((PUSB_KBD_REPORT)dev->HidInterfaces[i].LastReport);
        } else if (dev->HidInterfaces[i].Kind == UsbHidMouse) {
            MouReleaseAll(&dev->HidInterfaces[i].LastReport[0]);
        }
    }

    Hc->Devices[DevAddr] = NULL;
    ExFreePool(dev);
}

VOID UsbRecoverStalledEndpoints(POHCI_CONTROLLER Hc) {
    ULONG s;
    for (s = 0; s < OHCI_MAX_INTR_SLOTS; s++) {
        POHCI_INTR_SLOT slot = &Hc->IntrSlots[s];
        PUSB_DEVICE dev;
        UCHAR errCc;

        if (!slot->InUse || !slot->NeedsRecovery) {
            continue;
        }
        slot->NeedsRecovery = FALSE;
        errCc = slot->LastErrorCc;
        if (slot->StallRetries >= 8u) {
            continue;
        }
        slot->StallRetries++;

        dev = (slot->DevAddr < OHCI_MAX_USB_DEVICES) ? Hc->Devices[slot->DevAddr] : NULL;
        if (dev == NULL) {
            continue;
        }

        if (errCc == OHCI_TD_CC_STALL) {
            NTSTATUS st = UsbClearEndpointHalt(dev, (UCHAR)(0x80u | slot->Endpoint));
            if (NT_SUCCESS(st)) {
                OhciClearIntrHalt(Hc, (LONG)s, TRUE);
            }
            DbgPrint("[macusb] OHCI#%u cleared stall on dev %u ep 0x%02x (try %u, status=%08x)\n",
                Hc->Index, slot->DevAddr, 0x80u | slot->Endpoint, slot->StallRetries, st);
        } else {
            // Transient bus/CRC/toggle error: clear ED HALT without resetting data toggle
            // or blocking the poll thread on a 1s control timeout if the device was unplugged.
            OhciClearIntrHalt(Hc, (LONG)s, FALSE);
            DbgPrint("[macusb] OHCI#%u unhalted dev %u ep 0x%02x after CC=%u (try %u)\n",
                Hc->Index, slot->DevAddr, 0x80u | slot->Endpoint, errCc, slot->StallRetries);
        }
    }
}

VOID UsbSetAllKeyboardLeds(POHCI_CONTROLLER Hc, UCHAR LedMask) {
    ULONG d, i;
    for (d = 1; d < OHCI_MAX_USB_DEVICES; d++) {
        PUSB_DEVICE dev = Hc->Devices[d];
        if (dev == NULL) {
            continue;
        }
        for (i = 0; i < dev->NumHidInterfaces; i++) {
            if (dev->HidInterfaces[i].Kind == UsbHidKeyboard) {
                UsbHidSetReport(dev, dev->HidInterfaces[i].InterfaceNumber, 2u, 0u, &LedMask, 1u);
            }
        }
    }
}

VOID UsbPollHubs(POHCI_CONTROLLER Hc) {
    ULONG devIdx;

    for (devIdx = 1; devIdx < OHCI_MAX_USB_DEVICES; devIdx++) {
        PUSB_DEVICE hub = Hc->Devices[devIdx];
        ULONG p;
        if (hub == NULL || !hub->IsHub) {
            continue;
        }

        for (p = 0; p < hub->HubNumPorts; p++) {
            USHORT portStatus = 0, portChange = 0;
            BOOLEAN connected;
            ULONG waitMs;

            if (!NT_SUCCESS(UsbHubGetPortStatus(hub, (USHORT)(p + 1), &portStatus, &portChange))) {
                continue;
            }

            connected = (BOOLEAN)((portStatus & USB_HUB_PS_CONNECTION) != 0);
            if ((portChange & USB_HUB_PS_CONNECTION) == 0 && connected == hub->HubPortConnected[p]) {
                continue;
            }

            if ((portChange & USB_HUB_PS_CONNECTION) != 0) {
                UsbHubClearPortFeature(hub, (USHORT)(p + 1), USB_HUB_FEAT_C_PORT_CONN);
            }

            if (hub->HubPortDevAddr[p] != 0) {
                DbgPrint("[macusb] OHCI#%u hub %u port %u detached (dev %u)\n",
                    Hc->Index, hub->Address, p + 1, hub->HubPortDevAddr[p]);
                UsbDetachDevice(Hc, hub->HubPortDevAddr[p]);
                hub->HubPortDevAddr[p] = 0;
            }

            hub->HubPortConnected[p] = connected;
            if (!connected) {
                continue;
            }

            DbgPrint("[macusb] OHCI#%u hub %u port %u connected (st=%04x), resetting...\n",
                Hc->Index, hub->Address, p + 1, portStatus);

            if (!NT_SUCCESS(UsbHubSetPortFeature(hub, (USHORT)(p + 1), USB_HUB_FEAT_PORT_RESET))) {
                continue;
            }

            for (waitMs = 0; waitMs < 100; waitMs++) {
                OhciSleepMs(5);
                if (!NT_SUCCESS(UsbHubGetPortStatus(hub, (USHORT)(p + 1), &portStatus, &portChange))) {
                    break;
                }
                if ((portStatus & USB_HUB_PS_RESET) == 0) {
                    break;
                }
            }
            UsbHubClearPortFeature(hub, (USHORT)(p + 1), USB_HUB_FEAT_C_PORT_RESET);
            OhciSleepMs(20);

            if (NT_SUCCESS(UsbHubGetPortStatus(hub, (USHORT)(p + 1), &portStatus, &portChange)) &&
                (portStatus & (USB_HUB_PS_CONNECTION | USB_HUB_PS_ENABLE)) ==
                (USB_HUB_PS_CONNECTION | USB_HUB_PS_ENABLE)) {
                BOOLEAN lowSpeed = (BOOLEAN)((portStatus & USB_HUB_PS_LOW_SPEED) != 0);
                hub->HubPortDevAddr[p] = UsbEnumerateDevice(Hc, hub->Address, (UCHAR)(p + 1), lowSpeed);
            }
        }
    }
}

// Standard USB 1.1 descriptor structures, HID boot definitions, and enumeration API.
#pragma once

#include "ohci.h"

// USB bmRequestType helpers.
#define USB_DIR_OUT                 0x00u
#define USB_DIR_IN                  0x80u
#define USB_TYPE_STANDARD           0x00u
#define USB_TYPE_CLASS              0x20u
#define USB_RECIP_DEVICE            0x00u
#define USB_RECIP_INTERFACE         0x01u
#define USB_RECIP_ENDPOINT          0x02u
#define USB_RECIP_OTHER             0x03u

// Standard USB requests.
#define USB_REQ_GET_STATUS          0x00u
#define USB_REQ_CLEAR_FEATURE       0x01u
#define USB_REQ_SET_FEATURE         0x03u
#define USB_REQ_SET_ADDRESS         0x05u
#define USB_REQ_GET_DESCRIPTOR      0x06u
#define USB_REQ_SET_CONFIGURATION   0x09u

// Descriptor types.
#define USB_DESC_DEVICE             0x01u
#define USB_DESC_CONFIGURATION      0x02u
#define USB_DESC_STRING             0x03u
#define USB_DESC_INTERFACE          0x04u
#define USB_DESC_ENDPOINT           0x05u
#define USB_DESC_HID                0x21u
#define USB_DESC_HUB                0x29u

// USB classes / HID boot & Mass Storage constants.
#define USB_CLASS_HID               0x03u
#define USB_CLASS_MASS_STORAGE      0x08u
#define USB_CLASS_HUB               0x09u
#define USB_HID_SUBCLASS_BOOT       0x01u
#define USB_HID_PROTO_KEYBOARD      0x01u
#define USB_HID_PROTO_MOUSE         0x02u
#define USB_MSC_PROTO_BULK_ONLY     0x50u

// HID class requests.
#define USB_HID_REQ_SET_REPORT      0x09u
#define USB_HID_REQ_SET_IDLE        0x0Au
#define USB_HID_REQ_SET_PROTOCOL    0x0Bu
#define USB_HID_PROTOCOL_BOOT       0x00u

// Standard feature selectors.
#define USB_FEAT_ENDPOINT_HALT      0x00u

// Hub class port features & status bits.
#define USB_HUB_FEAT_PORT_ENABLE    0x01u
#define USB_HUB_FEAT_PORT_RESET     0x04u
#define USB_HUB_FEAT_PORT_POWER     0x08u
#define USB_HUB_FEAT_C_PORT_CONN    0x10u
#define USB_HUB_FEAT_C_PORT_RESET   0x14u
#define USB_HUB_PS_CONNECTION       0x0001u
#define USB_HUB_PS_ENABLE           0x0002u
#define USB_HUB_PS_RESET            0x0010u
#define USB_HUB_PS_LOW_SPEED        0x0200u

#define USB_MAX_HUB_PORTS           16
#define USB_MAX_HID_INTERFACES      4

#pragma pack(push, 1)

typedef struct _USB_DEVICE_DESCRIPTOR {
    UCHAR  bLength;
    UCHAR  bDescriptorType;
    USHORT bcdUSB;
    UCHAR  bDeviceClass;
    UCHAR  bDeviceSubClass;
    UCHAR  bDeviceProtocol;
    UCHAR  bMaxPacketSize0;
    USHORT idVendor;
    USHORT idProduct;
    USHORT bcdDevice;
    UCHAR  iManufacturer;
    UCHAR  iProduct;
    UCHAR  iSerialNumber;
    UCHAR  bNumConfigurations;
} USB_DEVICE_DESCRIPTOR, *PUSB_DEVICE_DESCRIPTOR;

typedef struct _USB_CONFIG_DESCRIPTOR {
    UCHAR  bLength;
    UCHAR  bDescriptorType;
    USHORT wTotalLength;
    UCHAR  bNumInterfaces;
    UCHAR  bConfigurationValue;
    UCHAR  iConfiguration;
    UCHAR  bmAttributes;
    UCHAR  bMaxPower;
} USB_CONFIG_DESCRIPTOR, *PUSB_CONFIG_DESCRIPTOR;

typedef struct _USB_INTERFACE_DESCRIPTOR {
    UCHAR bLength;
    UCHAR bDescriptorType;
    UCHAR bInterfaceNumber;
    UCHAR bAlternateSetting;
    UCHAR bNumEndpoints;
    UCHAR bInterfaceClass;
    UCHAR bInterfaceSubClass;
    UCHAR bInterfaceProtocol;
    UCHAR iInterface;
} USB_INTERFACE_DESCRIPTOR, *PUSB_INTERFACE_DESCRIPTOR;

typedef struct _USB_ENDPOINT_DESCRIPTOR {
    UCHAR  bLength;
    UCHAR  bDescriptorType;
    UCHAR  bEndpointAddress;
    UCHAR  bmAttributes;
    USHORT wMaxPacketSize;
    UCHAR  bInterval;
} USB_ENDPOINT_DESCRIPTOR, *PUSB_ENDPOINT_DESCRIPTOR;

typedef struct _USB_HUB_DESCRIPTOR {
    UCHAR  bDescLength;
    UCHAR  bDescriptorType;
    UCHAR  bNbrPorts;
    USHORT wHubCharacteristics;
    UCHAR  bPwrOn2PwrGood;
    UCHAR  bHubContrCurrent;
} USB_HUB_DESCRIPTOR, *PUSB_HUB_DESCRIPTOR;

#pragma pack(pop)

typedef enum _USB_HID_KIND {
    UsbHidNone = 0,
    UsbHidKeyboard = 1,
    UsbHidMouse = 2
} USB_HID_KIND;

typedef struct _USB_HID_INTERFACE {
    USB_HID_KIND Kind;
    UCHAR InterfaceNumber;
    UCHAR EndpointAddress;
    USHORT MaxPacketSize;
    UCHAR Interval;
    LONG IntrSlot;
    ULONG ReportCount;
    UCHAR LastReport[8];
    struct _USB_DEVICE *Device;
} USB_HID_INTERFACE, *PUSB_HID_INTERFACE;

typedef struct _USB_DEVICE {
    POHCI_CONTROLLER Controller;
    UCHAR Address;
    UCHAR ParentHubAddr;
    UCHAR ParentPort;
    BOOLEAN LowSpeed;
    USHORT MaxPacketSize0;

    USHORT VendorId;
    USHORT ProductId;
    USHORT BcdUsb;
    UCHAR DeviceClass;
    UCHAR DeviceSubClass;
    UCHAR DeviceProtocol;
    CHAR Manufacturer[64];
    CHAR Product[64];

    // External USB hub state (when DeviceClass == USB_CLASS_HUB).
    BOOLEAN IsHub;
    ULONG HubNumPorts;
    ULONG HubPowerOnDelayMs;
    USB_PORT HubPorts[USB_MAX_HUB_PORTS];

    // Active HID boot interfaces on this device.
    ULONG NumHidInterfaces;
    USB_HID_INTERFACE HidInterfaces[USB_MAX_HID_INTERFACES];
} USB_DEVICE, *PUSB_DEVICE;

// Enumeration & hub polling entry points.
BOOLEAN UsbPortNeedsReset(
    POHCI_CONTROLLER Hc,
    PUSB_PORT Port,
    BOOLEAN Connected,
    BOOLEAN Enabled,
    BOOLEAN Changed
    );

UCHAR UsbEnumerateDevice(
    POHCI_CONTROLLER Hc,
    UCHAR ParentHubAddr,
    UCHAR ParentPort,
    BOOLEAN LowSpeed
    );

VOID UsbDetachDevice(POHCI_CONTROLLER Hc, UCHAR DevAddr);
VOID UsbPollHubs(POHCI_CONTROLLER Hc);
VOID UsbRecoverStalledEndpoints(POHCI_CONTROLLER Hc);
VOID UsbSetAllKeyboardLeds(POHCI_CONTROLLER Hc, UCHAR LedMask);

VOID UsbTreeInit(PDRIVER_OBJECT driver);
VOID UsbTreeStop(VOID);
VOID UsbPublishTree(POHCI_CONTROLLER controllers, ULONG count);
BOOLEAN UsbTreeQuery(PDEVICE_OBJECT object, PIRP irp);

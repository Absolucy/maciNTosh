"""NT4 PowerPC setup mappings and fresh-install registry entries for Mac99."""

import os
import struct
import subprocess
from pathlib import Path

import hivex
import nt4hive

# The ARC tree calls the USB SCSI adapter OHCI. The IDE controller is a
# MultiFunctionAdapter, which the NT4 ARC SCSI enumerator never visits.
SECTIONS = {
    "Map.Computer": "mac99_up = Mac99",
    "Computer": 'mac99_up = "Power Macintosh Mac99",files.none',
    "hal": "mac99_up = halunin.dll,,hal.dll",
    "Hal.Load": "mac99_up = halunin.dll",
    "Map.SCSI": "macusb = OHCI",
    "SCSI.Load": "macusb = macusb.sys,4",
    "SCSI": 'macusb = "Apple Mac99 USB Input, Storage and Ramdisk"',
    "DiskDrivers.Load": "atapimio = atapimio.sys,4",
    "DiskDrivers": 'atapimio = "Mac I/O IDE Controller"',
    "Map.Display": "offrmbuf = FRAME_BUF",
    "Display.Load": "offrmbuf = offrmbuf.sys",
    "Display": 'offrmbuf = "Open Firmware Frame Buffer",files.video',
    "files.video": "offrmbuf.sys,4\r\noffrmbuf.dll,2",
    # arcunin leaves KeyboardPeripheral's identifier empty and has no
    # PointerPeripheral (so Setup falls back to "NO MOUSE").
    "Map.Keyboard": 'STANDARD = ""',
    "Map.Mouse": 'none = "NO MOUSE"',
}

# Boot media ordinal, destination, upgrade policy, fresh-install policy.
# The HAL has its own copy/rename rule in [hal].
OEM = {
    "halunin.dll": "_x,1,3",
    "snap.dll": ",2,3,0",
    "atapimio.sys": "_3,4,3,0",
    "macusb.sys": "_3,4,3,0",
    "offrmbuf.sys": "_x,4,3,0",
    "offrmbuf.dll": ",2,3,0",
}
EXTRA = {
    "macsnd.sys": ",4,3,0",
    "macsnd.dll": ",2,3,0",
    "r128mp.sys": ",4,3,0",
    "r128disp.dll": ",2,3,0",
    "r128.inf": ",20,3,0",
    "gmacdrv.sys": ",4,3,0",
    "oemnadgm.inf": ",2,3,0",
}


def stage(image, ppc, copy):
    # Use the USB image's own HAL, IDE and MacUsb builds, including local fixes.
    work = ppc.parent
    ramdisk = work / "drivers.img"
    env = dict(os.environ, HOME=str(work.resolve()))
    subprocess.run(["hmount", image, "1"], env=env, check=True)
    try:
        subprocess.run(["hcopy", "-r", ":drivers.img", ramdisk], env=env, check=True)
    finally:
        subprocess.run(["humount"], env=env, check=True)
    for name in OEM:
        subprocess.run(["mcopy", "-i", ramdisk, "::" + name, ppc / name], check=True)
    for name in ("macsnd.sys", "macsnd.dll", "r128mp.sys", "r128disp.dll", "r128.inf"):
        folder = "SOUND" if name.startswith("macsnd") else "RAGE128"
        copy(f"::MACPANEL/{folder}/{name}", ppc / name)
    gmac = Path(__file__).resolve().parents[1] / "gmacdrv"
    (ppc / "gmacdrv.sys").write_bytes((gmac / "gmacdrv.sys").read_bytes())
    inf = (gmac / "OEMSETUP.INF").read_text().replace("\n", "\r\n")
    (ppc / "oemnadgm.inf").write_bytes(inf.encode("ascii"))
    copy("::PPC/SOFTWARE._", work / "software.cab")
    with (ppc / "SOFTWARE").open("wb") as out:
        subprocess.run(["cabextract", "-qp", work / "software.cab"], stdout=out, check=True)


def node(hive, parent, path):
    for key in path.split("\\"):
        parent = hive.node_get_child(parent, key) or hive.node_add_child(parent, key)
    return parent


def put(hive, parent, path, **values):
    target = node(hive, parent, path)
    for key, value in values.items():
        if key.lower() in (hive.value_key(v).lower() for v in hive.node_values(target)):
            raise ValueError(f"Unexpected stock value {path}\\{key}")
        if isinstance(value, int):
            kind, data = 4, struct.pack("<I", value)
        elif isinstance(value, list):
            kind, data = 7, ("\0".join(value) + "\0\0").encode("utf-16le")
        else:
            kind = 2 if key == "ImagePath" else 1
            data = (value + "\0").encode("utf-16le")
        hive.node_set_value(target, {"key": key, "t": kind, "value": data})


def system(hive, services, rage):
    def driver(name, title, group, start, error=1, **other):
        put(
            hive,
            services,
            name,
            DisplayName=title,
            Group=group,
            Type=1,
            ErrorControl=error,
            Start=start,
            **other,
        )

    driver("macusb", "Apple Mac99 USB", "SCSI miniport", 0)
    driver("atapimio", "Mac I/O IDE Controller", "SCSI miniport", 0)
    driver("macsnd", "Apple PowerMac AWACS/Screamer Audio", "Base", 1)
    # Text Setup always uses the firmware framebuffer. Only one miniport
    # should claim it in the installed OS.
    for name, title, dll, active in (
        ("offrmbuf", "Open Firmware Frame Buffer", "offrmbuf", not rage),
        ("r128mp", "ATI Rage 128", "r128disp", rage),
    ):
        driver(name, title, "Video", 1 if active else 4, 0)
        put(hive, services, name + r"\Device0", InstalledDisplayDrivers=[dll], VgaCompatible=0)

    # Mirror gmacdrv/OEMSETUP.INF's NDIS service and first adapter instance.
    driver(
        "Gmac", "Apple GMAC Ethernet Driver", "NDIS", 3, ImagePath=r"\SystemRoot\System32\drivers\gmacdrv.sys"
    )
    node(hive, services, r"Gmac\Parameters")
    put(
        hive, services, r"Gmac\Linkage", Bind=[r"\Device\Gmac1"], Export=[r"\Device\Gmac1"], Route=['"Gmac1"']
    )
    put(hive, services, "Gmac1", Type=4, Start=3, ErrorControl=1)
    put(hive, services, r"Gmac1\Parameters", BusType=5, BusNumber=0, MediaType=1)
    node(hive, services, r"Gmac1\Linkage")


def software(path):
    hive = hivex.Hivex(str(path), write=True)
    root = hive.root()
    nt = r"Microsoft\Windows NT\CurrentVersion"
    # Keep NT's mmdrv.dll wave alias intact.
    put(hive, root, nt + r"\Drivers32", wave1="macsnd.dll", mixer="macsnd.dll")
    title = "Apple GMAC (SunGEM) Ethernet Adapter"
    product = r"Apple\Gmac\CurrentVersion"
    card = nt + r"\NetworkCards\1"
    if hive.node_get_child(node(hive, root, nt + r"\NetworkCards"), "1"):
        raise ValueError("Expected an empty NT4 network card template")
    put(
        hive,
        root,
        product,
        SoftwareType="driver",
        MajorVersion=4,
        MinorVersion=0,
        Title="Apple GMAC Ethernet Driver",
        Description="Apple GMAC (SunGEM) Ethernet Driver",
        ServiceName="Gmac",
        RefCount=1,
    )
    rules = {"InfName": "oemnadgm.inf", "InfOption": "APPLEGMAC"}
    put(
        hive,
        root,
        product + r"\NetRules",
        **rules,
        type="gmacSys ndisDriver gmacDriver",
        use="driver",
        bindform='"GmacSys" yes no container',
        bindable=["gmacDriver applegmacAdapter non exclusive 100"],
        **{"class": ["gmacDriver basic"]},
    )
    put(
        hive,
        root,
        card,
        Manufacturer="Apple",
        Title="[1] " + title,
        Description=title,
        ProductName="Gmac",
        ServiceName="Gmac1",
        OperationsSupport=132,
    )
    put(
        hive,
        root,
        card + r"\NetRules",
        **rules,
        type="applegmac applegmacAdapter",
        bindform='"Gmac1" yes yes container',
        **{"class": ["applegmacAdapter basic"]},
    )
    temp = path.with_suffix(".new")
    hive.commit(str(temp))
    nt4hive.make_nt4(temp)
    temp.replace(path)

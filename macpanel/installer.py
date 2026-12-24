"""Add Macintosh Properties to fresh NT4 PPC installs on a copy of a Mac99 USB image."""

import argparse
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path

import hivex
import mac99
import nt4hive


def service(hive):
    """Follow the template's default control set before CurrentControlSet exists."""
    select = hive.node_get_child(hive.root(), "Select")
    default = hive.value_dword(hive.node_get_value(select, "Default"))
    control = hive.node_get_child(hive.root(), f"ControlSet{default:03d}")
    return hive.node_get_child(control, "Services")


def register(path, profile):
    hive = hivex.Hivex(str(path), write=True)
    services = service(hive)
    if hive.node_get_child(services, "MacInfo"):
        raise ValueError("MacInfo is already registered")
    node = hive.node_add_child(services, "MacInfo")
    # NT defaults a kernel service's image path to System32\drivers\<name>.sys.
    values = {key: (4, struct.pack("<I", 1)) for key in ("Type", "Start", "ErrorControl")}
    values["DisplayName"] = (1, "Macintosh Hardware Information\0".encode("utf-16le"))
    hive.node_set_values(node, [{"key": k, "t": t, "value": v} for k, (t, v) in values.items()])
    if profile:
        mac99.system(hive, services, profile == "rage128")
    temp = path.with_suffix(".new")
    hive.commit(str(temp))
    nt4hive.make_nt4(temp)
    check = hivex.Hivex(str(temp))
    node = check.node_get_child(service(check), "MacInfo")
    for key, expected in values.items():
        if check.value_value(check.node_get_value(node, key)) != expected:
            raise ValueError(f"Registry verification failed for {key}")
    temp.replace(path)


def manifests(ppc, profile):
    # Use 8.3 source names. NT Setup supplies the long destination name.
    files = {"MACPANEL.CPL": ",2,3,0,macintosh.cpl", "MACINFO.SYS": ",4,3,0"}
    if profile:
        files.update(mac99.OEM)
        files.update(mac99.EXTRA)
    for name in ("TXTSETUP.SIF", "LAYOUT.INF"):
        path = ppc / name
        data = path.read_bytes()
        rows = []
        for src, target in files.items():
            if any(
                line.partition(b"=")[0].strip().lower() == src.lower().encode()
                for line in data.splitlines()
                if b"=" in line
            ):
                raise ValueError(f"Duplicate {src} in {name}")
            size = ((ppc / src).stat().st_size + 511) & ~511 if name == "LAYOUT.INF" else ""
            rows.append(f"{src.lower()} = 1,,{size},,,,{target}")
        sections = {"SourceDisksFiles.ppc": "\r\n".join(rows)}
        if profile and name == "TXTSETUP.SIF":
            sections.update(mac99.SECTIONS)
            # Point SetupSourceDevice at macusb's stable alias so GUI-Mode Setup
            # resolves the USB stick's drive letter instead of Harddisk0 (C:).
            data = data.replace(
                b"SetupSourceDevice = \\device\\harddisk0\\partition1\r\n",
                b"SetupSourceDevice = \\device\\macusb0partition1\r\n",
            )
        for section, body in sections.items():
            header = f"[{section}]\r\n".encode()
            if data.count(header) != 1:
                raise ValueError(f"Expected exactly one {section} in {name}")
            data = data.replace(header, header + body.encode("ascii") + b"\r\n")
        if name == "LAYOUT.INF":
            for src in ("SYSTEM", "SOFTWARE", "TXTSETUP.SIF", "LAYOUT.INF"):
                if not (ppc / src).exists():
                    continue
                # Layout sizes on this disc are rounded up to 512 bytes.
                size = len(data) if src == name else (ppc / src).stat().st_size
                lines = data.splitlines(keepends=True)
                matches = [
                    i
                    for i, line in enumerate(lines)
                    if line.partition(b"=")[0].strip().upper() == src.encode()
                ]
                if len(matches) != 1:
                    raise ValueError(f"Missing or ambiguous layout row for {src}")
                index = matches[0]
                row = lines[index].split(b",")
                row[2] = str((size + 511) & ~511).encode()
                lines[index] = b",".join(row)
                data = b"".join(lines)
        path.write_bytes(data)


def build(source, output, profile=None):
    if not source.is_file():
        raise ValueError("Use an image file, not a physical device")
    with source.open("rb") as f:
        header = f.read(512)
    start, count = struct.unpack_from("<II", header, 454)
    if (
        header[510:] != b"\x55\xaa"
        or header[450] != 6
        or start != 8192
        or source.stat().st_size != (start + count) * 512
    ):
        raise ValueError("Expected a Mac99 installer with a FAT16 partition at sector 8192")
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        root = Path(work)
        image = root / "installer.img"
        shutil.copyfile(source, image)
        volume = f"{image}@@{start * 512}"

        def copy(src, dst):
            subprocess.run(["mcopy", "-o", "-i", volume, src, dst], check=True)

        ppc = root / "PPC"
        ppc.mkdir()
        for name in ("TXTSETUP.SIF", "LAYOUT.INF", "SYSTEM"):
            copy(f"::PPC/{name}", ppc / name)
        copy("::MACPANEL/macintosh.cpl", ppc / "MACPANEL.CPL")
        copy("::MACPANEL/macinfo.sys", ppc / "MACINFO.SYS")
        if profile:
            mac99.stage(image, ppc, copy)
            mac99.software(ppc / "SOFTWARE")
            # Use an uncompressed hive beside SYSTEM. Leave no stale compressed twin.
            subprocess.run(["mdel", "-i", volume, "::PPC/SOFTWARE._"], check=True)
        register(ppc / "SYSTEM", profile)
        manifests(ppc, profile)
        for path in ppc.iterdir():
            dest = f"::PPC/{path.name}"
            copy(path, dest)
            copy(dest, root / path.name)
            if path.read_bytes() != (root / path.name).read_bytes():
                raise ValueError(f"Failed readback of {dest}")
        # Publish only a verified image. Refuse to replace an existing file.
        output.hardlink_to(image)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--mac99",
        choices=("framebuffer", "rage128"),
        help="integrate Mac99 USB, IDE, HAL, GMAC, AWACS and the specified video driver",
    )
    args = parser.parse_args()
    build(args.source, args.output, args.mac99)

"""Check the image and every static import against the NT4 PPC install CD."""

import subprocess
import sys
import tempfile
from pathlib import Path

import pefile


def check(exe, iso):
    pe = pefile.PE(exe)
    h = pe.OPTIONAL_HEADER
    assert pe.FILE_HEADER.Machine == 0x1F0 and h.Magic == 0x10B
    assert h.Subsystem == 3 and (h.MajorSubsystemVersion, h.MinorSubsystemVersion) == (
        4,
        0,
    )
    assert (h.MajorOperatingSystemVersion, h.MinorOperatingSystemVersion) <= (4, 0)
    with tempfile.TemporaryDirectory() as work:

        def extract(archive, *files):
            subprocess.run(
                ["7z", "e", "-y", archive, *files],
                cwd=work,
                stdout=subprocess.DEVNULL,
                check=True,
            )

        extract(
            iso,
            "PPC/KERNEL32.DL_",
            "PPC/ADVAPI32.DL_",
            "PPC/NTDLL.DLL",
            "PPC/WS2_32.DL_",
            "PPC/MSVCRT.DL_",
        )
        for cab in Path(work).glob("*.DL_"):
            extract(cab)
        dlls = {p.name.lower(): p for p in Path(work).iterdir()}
        for dep in pe.DIRECTORY_ENTRY_IMPORT:
            name = dep.dll.decode().lower()
            dll = pefile.PE(dlls[name])
            assert dll.FILE_HEADER.Machine == 0x1F0
            exports = {s.name for s in dll.DIRECTORY_ENTRY_EXPORT.symbols if s.name}
            missing = {i.name for i in dep.imports} - exports
            if missing:
                raise ValueError(f"{name} missing {missing}")
            print(f"{name} matched all {len(dep.imports)} imports")


if __name__ == "__main__":
    check(sys.argv[1], Path(sys.argv[2]).resolve())

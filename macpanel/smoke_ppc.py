"""Run the relocated NT4 applet's pre-UI callbacks on a little-endian PowerPC.

This exercises real PPC descriptors and code without booting Windows. No
Win32 imports are needed until CPL_DBLCLK. Use the Wine test for the UI.
"""

import os
import socket
import struct
import subprocess
import tempfile
import time
from pathlib import Path

import pefile

BASE = 0x200000
DEVKIT = Path(os.environ.get("DEVKITPPC", "/opt/devkitpro/devkitPPC")) / "bin"


def lanes(data):
    # Patched Mac99 QEMU, like the 7400, reverses byte lanes within 64-bit words.
    return b"".join(data[i : i + 8][::-1] for i in range(0, len(data), 8))


def assemble(work, text):
    subprocess.run(
        [DEVKIT / "powerpc-eabi-as", "-mbig", "-o", "code.o"], input=text.encode(), cwd=work, check=True
    )
    subprocess.run([DEVKIT / "powerpc-eabi-objcopy", "-O", "binary", "code.o", "code"], cwd=work, check=True)
    return (work / "code").read_bytes()


def program(work, pe):
    entry = pe.OPTIONAL_HEADER.AddressOfEntryPoint
    (export,) = pe.DIRECTORY_ENTRY_EXPORT.symbols
    assert pe.FILE_HEADER.Machine == 0x1F0 and export.name == b"CPlApplet"
    image = pe.get_memory_mapped_image(ImageBase=BASE)

    def call(rva, message, offset):
        code, toc = struct.unpack_from("<II", image, rva)
        assert BASE <= code < BASE + len(image)
        return f"""
            lis 12,{code >> 16}
            ori 12,12,{code & 65535}
            mtctr 12
            lis 2,{toc >> 16}
            ori 2,2,{toc & 65535}
            lis 3,{BASE >> 16}
            li 4,{message}
            li 5,0
            mr 6,31
            bctrl
            stw 3,{offset}(31)
        """

    # Stack at 4 MiB, CPLINFO and return values at 3 MiB.
    asm = "lis 1,64\nlis 31,48\n" + call(entry, 1, 16)
    for message in (1, 2, 3):
        asm += call(export.address, message, 16 + 4 * message)
    asm += "li 3,77\nstw 3,32(31)\nb .\n.balign 8\n"

    # Reset starts big-endian. Switch to MSR_LE at 0x110000.
    start = assemble(work, "lis 3,17\nmtsrr0 3\nli 3,1\nmtsrr1 3\nrfi\n")
    body = assemble(work, asm)
    pairs = b"".join(body[i + 4 : i + 8] + body[i : i + 4] for i in range(0, len(body), 8))
    (work / "code.bin").write_bytes(start.ljust(65536, b"\0") + pairs)
    (work / "panel.bin").write_bytes(lanes(image))


def run_image(work, result_size):
    vm = subprocess.Popen(
        [
            "qemu-system-ppc-nt",
            "-M",
            "mac99",
            "-m",
            "64",
            "-display",
            "none",
            "-monitor",
            "unix:mon,server,nowait",
            "-device",
            f"loader,file=panel.bin,addr={BASE},force-raw=on",
            "-device",
            "loader,file=code.bin,addr=0x100000,force-raw=on,cpu-num=0",
        ],
        cwd=work,
    )
    try:
        with socket.socket(socket.AF_UNIX) as monitor:
            monitor.settimeout(5)
            for _ in range(100):
                if (work / "mon").exists() or vm.poll() is not None:
                    break
                time.sleep(0.05)
            monitor.connect(str(work / "mon"))
            time.sleep(0.3)
            for cmd in ("", "stop", f"pmemsave 0x300000 {result_size} result"):
                if cmd:
                    monitor.sendall((cmd + "\n").encode())
                response = b""
                while not response.endswith(b"(qemu) "):
                    chunk = monitor.recv(8192)
                    if not chunk:
                        raise RuntimeError("QEMU monitor closed")
                    response += chunk
        return lanes((work / "result").read_bytes())
    finally:
        vm.terminate()
        vm.wait(timeout=5)


def run(work):
    result = struct.unpack("<10I", run_image(work, 40))
    assert result[:9] == (101, 1, 2, 0, 1, 1, 1, 0, 77), result
    print("PowerPC DllMain, CPL_INIT, CPL_GETCOUNT and CPL_INQUIRE passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        program(Path(tmp), pefile.PE("macintosh.cpl"))
        run(Path(tmp))

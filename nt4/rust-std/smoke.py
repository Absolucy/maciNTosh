"""Run the linked console EXE with a single-threaded mock NT import table."""

import struct
import sys
import tempfile
from pathlib import Path

import pefile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "macpanel"))
from smoke_ppc import BASE, assemble, lanes, run_image

# r2 is the mock DLL TOC at 3 MiB. The first page holds the exit flag,
# output, command line, TLS slots and bump allocator state.
STUBS = {
    "CreateFileW": "li 3,8",
    "CloseHandle": "li 3,1",
    # BY_HANDLE_FILE_INFORMATION has nFileSizeLow at byte 36.
    "GetFileInformationByHandle": "li 3,3; stw 3,36(4); li 3,1",
    # First NtReadFile delivers three bytes. The next signals EOF.
    "NtReadFile": """
        lwz 3,1036(2)
        cmpwi 3,0
        bne 1f
        li 3,3
        stw 3,1036(2)
        stw 3,4(7)
        li 3,65
        stb 3,0(8)
        stb 3,1(8)
        stb 3,2(8)
        li 3,0
        blr
    1:  lis 3,0xc000
        ori 3,3,0x11
    """,
    "GetCommandLineW": "addi 3,2,512",
    "GetProcessHeap": "li 3,1",
    "HeapAlloc": """
        lwz 3,1024(2)
        add 4,3,5
        addi 4,4,15
        clrrwi 4,4,4
        stw 4,1024(2)
    """,
    "HeapReAlloc": """
        lwz 3,1024(2)
        add 4,3,6
        addi 4,4,15
        clrrwi 4,4,4
        stw 4,1024(2)
        mr 7,3
        mtctr 6
    1:  lbz 8,0(5)
        stb 8,0(7)
        addi 5,5,1
        addi 7,7,1
        bdnz 1b
    """,
    "HeapFree": "li 3,1",
    "TlsAlloc": "lwz 3,1028(2); addi 4,3,1; stw 4,1028(2)",
    "TlsSetValue": "slwi 3,3,2; addi 3,3,2048; stwx 4,2,3; li 3,1",
    "TlsGetValue": "slwi 3,3,2; addi 3,3,2048; lwzx 3,2,3",
    "GetModuleHandleA": "li 3,0",
    "GetModuleHandleW": "li 3,0",
    "GetProcAddress": "li 3,0",
    "GetCurrentThread": "li 3,-2",
    "SetLastError": "stw 3,1032(2)",
    "GetLastError": "lwz 3,1032(2)",
    "GetStdHandle": "li 3,7",
    "GetConsoleMode": "li 3,1; stw 3,0(4)",
    "WriteConsoleW": """
        stw 5,0(6)
        lwz 7,8(2)
        mtctr 5
        addi 8,2,16
        add 8,8,7
    1:  lhz 9,0(4)
        sth 9,0(8)
        addi 4,4,2
        addi 8,8,2
        addi 7,7,2
        bdnz 1b
        stw 7,8(2)
        li 3,1
    """,
    "ExitProcess": "stw 3,4(2); li 4,1; stw 4,0(2); b .",
}


def program(work, pe):
    image = bytearray(pe.get_memory_mapped_image(ImageBase=BASE))
    entry = pe.OPTIONAL_HEADER.AddressOfEntryPoint
    code, toc = struct.unpack_from("<II", image, entry)
    assert BASE <= code < BASE + len(image)
    start = assemble(work, "lis 3,17; mtsrr0 3; li 3,1; mtsrr1 3; rfi\n")
    asm = f"""
        lis 1,128
        lis 2,{toc >> 16}
        ori 2,2,{toc & 65535}
        lis 12,{code >> 16}
        ori 12,12,{code & 65535}
        mtctr 12
        bctr
        .balign 128
    """
    descriptors = bytearray()
    names = []
    for dll in pe.DIRECTORY_ENTRY_IMPORT:
        for imp in dll.imports:
            name = imp.name.decode()
            names.append(name)
            struct.pack_into(
                "<I", image, imp.address - BASE, 0x120000 + len(descriptors)
            )
            descriptors.extend(
                struct.pack("<II", 0x110000 + 128 * len(names), 0x300000)
            )
            stub = STUBS.get(name, f"li 3,{len(names) + 1}; stw 3,0(2); b .")
            asm += stub + "\nblr\n.balign 128\n"
    body = assemble(work, asm)
    pairs = b"".join(
        body[i + 4 : i + 8] + body[i : i + 4] for i in range(0, len(body), 8)
    )
    (work / "code.bin").write_bytes(
        start.ljust(65536, b"\0") + pairs.ljust(65536, b"\0") + lanes(descriptors)
    )
    image.extend(bytes(0x101000 - len(image)))
    command = r'probe.exe "C:\hello world.txt"'.encode("utf-16le")
    image[0x100200 : 0x100200 + len(command)] = command
    struct.pack_into("<I", image, 0x100400, 0x500000)
    (work / "panel.bin").write_bytes(lanes(image))
    return names


with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp)
    names = program(work, pefile.PE("build/out/powerpcle-pc-windows-msvc/release/probe.exe"))
    result = run_image(work, 512)
    flag, status, size = struct.unpack_from("<III", result)
    if flag > 1:
        raise RuntimeError("Unexpected import " + names[flag - 2])
    output = result[16 : 16 + size].decode("utf-16le")
    assert (flag, status, output) == (
        1,
        0,
        "NT4 Rust std: 2 args, [1, 2, 3, 4]\nRead 3 bytes\n",
    ), (flag, status, output)
    print(output, end="")

"""Check registry hives against NT4's loader, and rewrite XP-style subkey lists it rejects.

hivex writes "lh" (hash leaf) subkey lists for new keys. Those first appeared
in XP. NT4's CmpCheckKey (ntos/config/cmchek.c) only accepts li, lf and ri, so
it fails the whole hive and text-mode Setup stops at "Setup cannot set required
Windows NT configuration information".
"""

import struct
import sys
from itertools import pairwise
from pathlib import Path

NIL = 0xFFFFFFFF
BASE = 0x1000


def u16(data, offset):
    return struct.unpack_from("<H", data, offset)[0]


def u32(data, offset):
    return struct.unpack_from("<I", data, offset)[0]


def at(cell):
    """File offset of a cell's data, past its size field."""
    return BASE + cell + 4


def upcase(ch):
    up = ch.upper()
    return up if len(up) == 1 else ch


def compare(a, b):
    """Key name order, as CmpCompareCompressedName: upcased characters, then length."""
    for x, y in zip(a, b):
        diff = ord(upcase(x)) - ord(upcase(y))
        if diff:
            return diff
    return len(a) - len(b)


def hint(name):
    """lf name hint, as CmpAddToLeaf builds it: the first four characters as stored, not
    upcased, zero padded. A character above 0xff zeroes it and everything before it."""
    out = bytearray(4)
    for i in reversed(range(min(len(name), 4))):
        if ord(name[i]) > 0xFF:
            break
        out[i] = ord(name[i])
    return bytes(out)


def checksum(data):
    """HvpHeaderCheckSum."""
    total = 0
    for (word,) in struct.iter_unpack("<I", data[:508]):
        total ^= word
    return {0: 1, NIL: NIL - 1}.get(total, total)


def key_name(data, cell):
    nk = at(cell)
    raw = data[nk + 0x4C : nk + 0x4C + u16(data, nk + 0x48)]
    # KEY_COMP_NAME: one byte per character
    return raw.decode("latin-1" if u16(data, nk + 2) & 0x20 else "utf-16le")


def allocated_cells(data, problems):
    """Cell index -> usable size, for every allocated cell. Walks bins as HvpBuildMap and HvCheckBin do."""
    found = {}
    length = u32(data, 0x28)
    offset = 0
    while offset < length:
        start = BASE + offset
        size = u32(data, start + 8)
        if (
            data[start : start + 4] != b"hbin"
            or u32(data, start + 4) != offset
            or not size
            or size > length - offset
        ):
            problems.append(f"bad bin header at {offset:#x}")
            return found
        cell = start + 0x20
        while cell < start + size:
            cell_size = struct.unpack_from("<i", data, cell)[0]
            if not cell_size or cell + abs(cell_size) > start + size:
                problems.append(f"bad cell size at {cell - BASE:#x}")
                return found
            if cell_size < 0:
                found[cell - BASE] = -cell_size - 4
            cell += abs(cell_size)
        offset += size
    return found


def leaf_entries(data, leaf):
    """(child cell, hint or None) for each entry of an li, lf or lh leaf."""
    start = at(leaf)
    kind, count = data[start : start + 2], u16(data, start + 2)
    if kind == b"li":
        return [(u32(data, start + 4 + 4 * i), None) for i in range(count)]
    return [
        (u32(data, start + 4 + 8 * i), bytes(data[start + 8 + 8 * i : start + 12 + 8 * i]))
        for i in range(count)
    ]


def subkey_leaves(data, cell):
    """Leaf cells of a key's stable subkey list, in order. An ri root fans out to several leaves."""
    nk = at(cell)
    if not u32(data, nk + 0x14):
        return []
    top = u32(data, nk + 0x1C)
    if data[at(top) : at(top) + 2] != b"ri":
        return [top]
    return [u32(data, at(top) + 4 + 4 * i) for i in range(u16(data, at(top) + 2))]


def check(data):
    """Problems NT4 would hit loading or searching this hive. Empty means it should load."""
    problems = []
    if data[:4] != b"regf":
        return ["not a regf hive"]
    if u32(data, 4) != u32(data, 8):
        problems.append("sequence numbers differ, NT4 would try log recovery")
    major, minor, kind, layout = struct.unpack_from("<4I", data, 0x14)
    if major != 1 or minor > 3 or kind != 0 or layout != 1:
        problems.append(f"header version {major}.{minor} type {kind} format {layout}")
    if checksum(data) != u32(data, 0x1FC):
        problems.append("header checksum mismatch")
    cells = allocated_cells(data, problems)
    root = u32(data, 0x24)

    stack = [(root, NIL, "")]
    while stack:
        cell, parent, path = stack.pop()
        if cell not in cells or data[at(cell) : at(cell) + 2] != b"nk":
            problems.append(f"{path or 'root'}: child cell {cell:#x} is not an allocated key")
            continue
        nk = at(cell)
        path = f"{path}\\{key_name(data, cell)}" if parent != NIL else ""
        if parent != NIL and u32(data, nk + 0x10) != parent:
            problems.append(f"{path}: wrong parent")
        if 0x4C + u16(data, nk + 0x48) > cells[cell]:
            problems.append(f"{path}: name runs past its cell")
        if u16(data, nk + 0x4A) and u32(data, nk + 0x30) not in cells:
            problems.append(f"{path}: class not allocated")
        if u32(data, nk + 0x2C) != NIL and u32(data, nk + 0x2C) not in cells:
            problems.append(f"{path}: security not allocated")
        problems += check_values(data, cells, nk, path)

        count = u32(data, nk + 0x14)
        if not count:
            continue
        if u32(data, nk + 0x1C) not in cells:
            problems.append(f"{path}: subkey list not allocated")
            continue
        leaves = subkey_leaves(data, cell)
        kinds = {bytes(data[at(leaf) : at(leaf) + 2]) if leaf in cells else b"??" for leaf in leaves}
        if not kinds <= {b"li", b"lf"}:
            # CmpCheckKey error 4120 (4140 under an ri). NT4 stops here.
            problems.append(f"{path}: subkey list is {kinds - {b'li', b'lf'}}, NT4 reads only li, lf and ri")
            continue
        children = []
        for leaf in leaves:
            for child, stored in leaf_entries(data, leaf):
                name = key_name(data, child) if child in cells else ""
                if stored is not None and stored != hint(name):
                    problems.append(f"{path}\\{name}: lf hint {stored!r}, NT4 expects {hint(name)!r}")
                children.append((child, name))
        if len(children) != count:
            problems.append(f"{path}: {count} subkeys but the list holds {len(children)}")
        for (_, a), (_, b) in pairwise(children):
            if compare(a, b) >= 0:
                problems.append(f"{path}: subkeys {a!r} and {b!r} out of order, lookups would miss")
        stack += [(child, cell, path) for child, _ in reversed(children)]

    problems += check_security(data, cells, u32(data, at(root) + 0x2C) if root in cells else NIL)
    return problems


def check_values(data, cells, nk, path):
    """CmpCheckValueList."""
    count, listing = u32(data, nk + 0x24), u32(data, nk + 0x28)
    if not count:
        return []
    if listing not in cells:
        return [f"{path}: value list not allocated"]
    problems = []
    for i in range(count):
        cell = u32(data, at(listing) + 4 * i)
        vk = at(cell)
        if cell not in cells or data[vk : vk + 2] != b"vk":
            problems.append(f"{path}: value {i} is not an allocated value")
            continue
        if 0x14 + u16(data, vk + 2) > cells[cell]:
            problems.append(f"{path}: value {i} name runs past its cell")
        size, store = u32(data, vk + 4), u32(data, vk + 8)
        if size & 0x80000000:
            continue
        if not size and store != NIL:
            problems.append(f"{path}: value {i} is empty but has data")
        if size and (store not in cells or cells[store] < size):
            # XP's "db" big-data cells also land here; NT4 would read past them
            problems.append(f"{path}: value {i} data cell missing or short")
    return problems


def check_security(data, cells, anchor):
    """CmpValidateHiveSecurityDescriptors, minus the full descriptor parse."""
    problems = []
    cell, last = anchor, None
    for _ in range(len(cells)):
        sk = at(cell)
        if cell not in cells or data[sk : sk + 2] != b"sk":
            return [f"security cell {cell:#x} not allocated"]
        if last is not None and u32(data, sk + 8) != last:
            problems.append(f"security cell {cell:#x} back link broken")
        if data[sk + 0x14] != 1:
            problems.append(f"security cell {cell:#x} descriptor revision {data[sk + 0x14]}")
        last, cell = cell, u32(data, sk + 4)
        if cell == anchor:
            return problems
    return problems + ["security list never returns to the root's descriptor"]


def fix(data):
    """Rewrite every lh subkey list reachable from the root as an NT4 lf list. Returns how many.

    lh and lf entries are both a cell index plus four bytes, so only the signature
    and the four bytes change. hivex keeps entries in name order already; check()
    reports it if not.
    """
    fixed = 0
    stack = [u32(data, 0x24)]
    while stack:
        cell = stack.pop()
        for leaf in subkey_leaves(data, cell):
            start = at(leaf)
            entries = leaf_entries(data, leaf)
            if data[start : start + 2] == b"lh":
                data[start : start + 2] = b"lf"
                for i, (child, _) in enumerate(entries):
                    data[start + 8 + 8 * i : start + 12 + 8 * i] = hint(key_name(data, child))
                fixed += 1
            stack += [child for child, _ in entries]
    return fixed


def make_nt4(path):
    """Fix a hive file in place, then refuse it if NT4 would still reject it."""
    data = bytearray(path.read_bytes())
    fix(data)
    problems = check(data)
    if problems:
        raise ValueError(f"{path.name} is not NT4-compatible: " + "; ".join(problems[:5]))
    path.write_bytes(data)


if __name__ == "__main__":
    # nt4hive.py [--fix] HIVE...  (--fix rewrites lh lists in place first)
    names = sys.argv[1:]
    if names[:1] == ["--fix"]:
        names = names[1:]
        for name in names:
            data = bytearray(Path(name).read_bytes())
            print(f"{name}: rewrote {fix(data)} lh lists")
            Path(name).write_bytes(data)
    status = 0
    for name in names:
        problems = check(Path(name).read_bytes())
        print(f"{name}: {'ok' if not problems else f'{len(problems)} problems'}")
        for problem in problems:
            print("   " + problem)
        status |= bool(problems)
    sys.exit(status)

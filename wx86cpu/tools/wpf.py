#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Summarize one or more WOWPPC WPF1 captures from PowerXP."""

import argparse
import bisect
import collections
import re
import shutil
import struct
import subprocess
import sys
from pathlib import Path

ROW = struct.Struct("<4sIII")
TIERS = ("AOT", "JIT", "NAT", "RETN", "INDR", "CARY")
EXITS = ("dispatch", "budget", "chain", "interpret", "BOP", "unsimulate", "native_exc")
TIMES = {"PTIM": "image probes", "ATIM": "packed lookup", "JTIM": "compile", "ITIM": "install"}
HERE = Path(__file__).resolve().parent


PMU_STATUS = {
    1: "emulator detected, hardware counters disabled",
    2: "unsupported CPU (requires MPC7400 or MPC7410)",
    3: "requires one active processor",
    4: "monitor already configured",
    5: "missing firmware or time base",
    6: "monitor configuration changed during capture",
    0xc0000034: "G4Pmu device missing",
    0xc0000022: "G4Pmu access denied",
}
# g4pmu.sys v1 uses four simultaneous counters per group. Never divide
# events from different groups or scale counts to the entire process.
PMU_GROUPS = (
    ("General", ("cycles", "L1D misses", "completed", "branch misses")),
    ("Fetch", ("L1I miss fetches", "L1I reloads", "completed", "cycles")),
    ("MMU", ("cycles", "ITLB misses", "DTLB misses", "completed")),
    ("Atomics", ("cycles", "lwarx", "stwcx.", "successful stwcx.")),
)


def ratio(a, b, scale=1):
    return f"{scale * a / b:.3f}" if b else "n/a"


class Monitor:
    def __init__(self, hz, timeline):
        self.hz = hz
        self.timeline = timeline
        self.previous = None
        self.totals = [[0] * 7 for _ in PMU_GROUPS]
        self.pvr = None
        self.clients = 0
        self.status = 0
        self.intervals = []

    def update(self, rows, elapsed, selected):
        info = next((r for r in rows if r[0] == "PMU1"), None)
        if info is None:
            self.previous = None
            return
        _, pvr, self.status, clients = info
        self.pvr = pvr or self.pvr or 0
        self.clients = max(self.clients, clients)
        if self.status:
            self.previous = None
            return
        values = {a: b | (n << 32) for tag, a, b, n in rows if tag == "PMC"}
        if any(i * 8 + j not in values for i in range(4) for j in range(7)):
            print("WARNING  Incomplete PMU snapshot, skipping interval")
            self.previous = None
            return
        previous, self.previous = self.previous, values
        if previous is None or not selected:
            return
        delta = [[values[i*8+j] - previous[i*8+j] for j in range(7)] for i in range(4)]
        if any(min(group) < 0 for group in delta):
            print("WARNING  Counters reset, skipping interval")
            return
        for i, group in enumerate(delta):
            for j, value in enumerate(group):
                self.totals[i][j] += value
        if self.timeline:
            self.intervals.append((elapsed, delta))

    def show(self):
        if self.pvr is None:
            return
        print(f"PMU  PVR 0x{self.pvr:08x}  CPU-wide user mode, up to {self.clients} open readers observed")
        if self.status:
            reason = PMU_STATUS.get(self.status, f"NTSTATUS 0x{self.status:08x}")
            print(f"  PMU unavailable: {reason}")
        if not any(any(group) for group in self.totals):
            if not self.status:
                print("  No complete PMU intervals selected")
            return
        if self.intervals:
            print("   end(s)      IPC   L1D MPKI   br MPKI  L1I MPKI  ITLB MPKI  DTLB MPKI  stwcx. OK%")
            for t, (g, f, m, a) in self.intervals:
                values = (ratio(g[2], g[0]), ratio(g[1], g[2], 1000), ratio(g[3], g[2], 1000),
                          ratio(f[0], f[2], 1000), ratio(m[1], m[3], 1000), ratio(m[2], m[3], 1000),
                          ratio(a[3], a[2], 100))
                print(f"{t:9.2f} " + " ".join(f"{v:>9}" for v in values))
        for (name, names), group in zip(PMU_GROUPS, self.totals):
            duration = group[4] * 1000 / self.hz
            print(f"  {name:<8} {duration:9.2f} ms  accepted {group[5]:,}  rejected {group[6]:,}")
            print("    " + "  ".join(f"{key} {n:,}" for key, n in zip(names, group)))
        g, f, m, a = self.totals
        print(f"  IPC {ratio(g[2], g[0])}  stwcx. success (%) {ratio(a[3], a[2], 100)}")
        print(f"  Misses per 1,000 completed PPC instructions   L1D {ratio(g[1], g[2], 1000)}"
              f"  branch {ratio(g[3], g[2], 1000)}  L1I {ratio(f[0], f[2], 1000)}"
              f"  ITLB {ratio(m[1], m[3], 1000)}  DTLB {ratio(m[2], m[3], 1000)}")
        if any(group[6] for group in self.totals):
            print("WARNING  Excluded delayed or overflowing PMU intervals")
        if g[5] and not g[0]:
            print("WARNING  General group recorded no user cycles. Check a longer busy run.")


class Symbols:
    def __init__(self, path):
        self.timestamp = None
        self.addresses = []
        self.names = []
        if not path:
            return
        text = path.read_text(errors="replace")
        self.timestamp = int(re.search(r"Timestamp is (\w+)", text)[1], 16)
        base = int(re.search(r"Preferred load address is (\w+)", text)[1], 16)
        entries = {}
        for name, addr in re.findall(r"^ 0001:\w+\s+(\S+)\s+([0-9a-fA-F]+)\s", text, re.M):
            entries[int(addr, 16) - base] = name.removeprefix("..").split(".llvm.")[0]
        self.addresses = sorted(entries)
        self.names = [entries[a] for a in self.addresses]
        if self.names and shutil.which("c++filt"):
            result = subprocess.run(["c++filt", "-s", "rust"], input="\n".join(self.names),
                                    capture_output=True, text=True)
            lines = result.stdout.splitlines()
            if result.returncode == 0 and len(lines) == len(self.names):
                self.names = [re.sub(r"\[[0-9a-f]{5,}\]", "", name) for name in lines]

    def lookup(self, rva):
        i = bisect.bisect_right(self.addresses, rva) - 1
        return self.names[i] if i >= 0 else f"wowppc.dll+0x{rva:x}"


def frames(data):
    """Only return complete batches. A copy from an active process can end mid-write."""
    rows = []
    for tag, a, b, n in ROW.iter_unpack(data[:len(data) // ROW.size * ROW.size]):
        key = tag.decode("ascii").strip()
        if key in ("TIME", "STOP"):
            yield a | (b << 32), n, rows
            rows = []
        else:
            rows.append((key, a, b, n))
    if rows or len(data) % ROW.size:
        print("Warning: ignoring incomplete final batch", file=sys.stderr)


def guest(modules, addr):
    for start, (end, name) in reversed(modules.items()):
        if start <= addr < end:
            return f"{name}+0x{addr - start:x}"
    return f"0x{addr:08x}"


def ranking(title, counts, limit, total=0):
    if counts:
        print(title)
        for item, n in counts.most_common(limit):
            pct = f"{n * 100 / total:6.2f}% " if total else ""
            print(f"  {n:10,d} {pct}{item}")


def edge_ranking(title, by_src, limit, modules, max_targets=3):
    if not by_src:
        return
    totals = [(sum(dsts.values()), src, dsts) for src, dsts in by_src.items()]
    totals.sort(reverse=True)
    grand = sum(t for t, _, _ in totals)
    print(f"{title} ({grand:,} sampled edges across {len(totals):,} sites)")
    for tot, src, dsts in totals[:limit]:
        ranked = dsts.most_common(max_targets)
        top1_pct = ranked[0][1] * 100 / tot
        tlist = ", ".join(f"{guest(modules, d)} ({c * 100 / tot:.0f}%)" for d, c in ranked)
        print(
            f"  {tot:8,d} {tot * 100 / grand:5.1f}%  {guest(modules, src)}"
            f"  [{len(dsts)} dsts, top1 {top1_pct:5.1f}%] -> {tlist}"
        )


def report(path, symbols, args):
    data = path.read_bytes()
    if data[:4] != b"WPF1" or len(data) < 48:
        raise ValueError("missing WPF1 header")
    batches = frames(data)
    origin, _, header = next(batches)
    _, pid, exe, hz = header[0]
    _, cache, native, size = header[1]
    print(f"\n{path.name}  PID {pid}  time base {hz:,} Hz  cache {size >> 20} MiB")
    for kind, status in (("translation cache", cache), ("WOWPPC", native)):
        if status:
            print(f"WARNING  {kind} sampling failed with NTSTATUS 0x{status:08x}")
    for tag, timestamp, _, _ in header:
        if tag == "MAP" and symbols.timestamp is not None and timestamp != symbols.timestamp:
            print("WARNING  Link map timestamp mismatch. Showing native RVAs instead.")
            symbols = Symbols(None)
    if not hz:
        raise ValueError("invalid frequency")
    monitor = Monitor(hz, args.timeline)
    monitor.update(header, 0, False)
    modules = {}
    stats = collections.Counter()
    hotspots = collections.Counter()
    sites = collections.Counter()
    calls = collections.Counter()
    edges_ret = collections.defaultdict(collections.Counter)
    edges_indr = collections.defaultdict(collections.Counter)
    edges_ic = collections.defaultdict(collections.Counter)
    peak_blocks = longest_probe = 0
    elapsed = 0
    cpu = None
    by_module = collections.Counter()
    if args.timeline:
        print("   end(s)     AOT     JIT  native  return indirect  installs   flushes   fallbacks")
    for stamp, dropped, rows in batches:
        elapsed = (stamp - origin) / hz
        interval = collections.Counter()
        selected = args.since <= elapsed <= args.until
        monitor.update(rows, elapsed, selected)
        if dropped:
            print(f"WARNING  {dropped} records dropped at {elapsed:.2f}s")
        for tag, a, b, n in rows:
            if tag == "MOD":
                modules.pop(a, None)
                modules[a] = [b, ""]
            elif tag == "NAME":
                modules[a][1] += struct.pack("<II", b, n).rstrip(b"\0").decode("ascii")
            elif tag == "CPU":
                cpu = (a, b)
            elif selected and tag not in ("PMU1", "PMC"):
                interval[tag] += n
                if tag in ("JIT", "AOT"):
                    offset = f" PPC+0x{b:x}" if args.offsets else ""
                    block = guest(modules, a)
                    hotspots[f"{tag} {block}{offset}"] += n
                    by_module[f"{tag} {block.split('+0x')[0]}"] += n
                elif tag in ("RETN", "INDR"):
                    offset = f" PPC+0x{b:x}" if args.offsets else ""
                    hotspots[f"{tag} shared dispatch{offset}"] += n
                elif tag == "CARY":
                    offset = f" PPC+0x{b:x}" if args.offsets else ""
                    hotspots[f"CARY shared carry{offset}"] += n
                elif tag == "EDGR":
                    edges_ret[a][b] += n
                elif tag == "EDGI":
                    edges_indr[a][b] += n
                elif tag == "EDGC":
                    edges_ic[a][b] += n
                elif tag == "NAT":
                    hotspots[f"NAT {symbols.lookup(a)}"] += n
                elif tag == "SLOT":
                    peak_blocks = max(peak_blocks, a)
                    longest_probe = max(longest_probe, b)
                elif tag == "SITE":
                    sites[guest(modules, a)] += n
                elif tag == "EXIT":
                    interval[EXITS[a]] += n
                elif tag == "CALL":
                    calls[f"0x{a:04x}"] += n
        if selected:
            stats.update(interval)
            if args.timeline:
                print(f"{elapsed:9.2f} {interval['AOT']:7} {interval['JIT']:7} {interval['NAT']:7} "
                      f"{interval['RETN']:7} {interval['INDR']:8} "
                      f"{interval['AINS'] + interval['JINS']:10} {interval['FLSH']:9} {interval['FALL']:11}")
    print(f"Image {guest(modules, exe)}  last checkpoint {elapsed:.3f}s")
    if cpu is not None:
        print(f"Process CPU through last checkpoint  kernel {cpu[0]:,} ms  user {cpu[1]:,} ms")
    total = hotspots.total()
    if total:
        shown = [k for k in TIERS if k != "CARY" or stats[k]]
        print(f"{total:,} sampled PCs  " + "  ".join(f"{k} {stats[k]/total:.1%}" for k in shown))
    else:
        print("WARNING  No PC samples. Check the matching HAL and kernel, duration and selection.")
    monitor.show()
    for label, keys in [
        ("AOT", "PROB SIDE CHNK MISS AINS ABYT LLVM"),
        ("JIT", "COMP SKIP JINS JBYT LINK RACE FAIL"),
        ("Cache", "INVA FLSH FULL RIDX REST RYLD WYLD"),
        ("Fallback", "FALL LOST FORC FAUL RETR"),
        ("Exits", " ".join(EXITS)),
    ]:
        print(f"{label:9} " + "  ".join(f"{k} {stats[k]:,}" for k in keys.split()))
    if peak_blocks:
        mean = ratio(stats["SLOT"], stats["AINS"] + stats["JINS"])
        print(f"Dispatch  peak live blocks {peak_blocks:,}  probes per install {mean}  longest {longest_probe:,}")
    print("Wall ms   " + "  ".join(f"{label} {stats[k]*1000/hz:,.2f}" for k, label in TIMES.items()))
    ranking("Guest modules by share of captured samples", by_module, args.top, total)
    ranking("Hot PCs by share of captured samples", hotspots, args.top, total)
    ranking("Interpreter fallback entries", sites, args.top)
    ranking("NT / Win32k service numbers", calls, args.top)
    retn_edges = stats["ERL1"] + stats["ER2H"] + stats["ERGL"]
    indr_edges = stats["EIL1"] + stats["EIGL"]
    if retn_edges or indr_edges or edges_ret or edges_indr or edges_ic:
        print("Sampled dispatch outcomes")
        if retn_edges:
            print(
                f"  RETN ({retn_edges:,})  way0 {stats['ERL1'] * 100 / retn_edges:.1f}%"
                f"  way1 {stats['ER2H'] * 100 / retn_edges:.1f}%"
                f"  global {stats['ERGL'] * 100 / retn_edges:.1f}%"
            )
        if indr_edges:
            print(
                f"  INDR ({indr_edges:,})  L1 {stats['EIL1'] * 100 / indr_edges:.1f}%"
                f"  global {stats['EIGL'] * 100 / indr_edges:.1f}%"
                f"  INDR IC misses {stats['EICM']:,}  dropped {stats['ELOS']:,}"
            )
        if edges_ret:
            mono95 = mono80 = poly = 0
            for dsts in edges_ret.values():
                tot = sum(dsts.values())
                top1 = dsts.most_common(1)[0][1]
                if top1 * 100 >= tot * 95:
                    mono95 += tot
                elif top1 * 100 >= tot * 80:
                    mono80 += tot
                else:
                    poly += tot
            all_r = mono95 + mono80 + poly
            print(
                f"  RET site dominance  >=95% top1: {mono95 * 100 / all_r:.1f}%"
                f"  80-95%: {mono80 * 100 / all_r:.1f}%"
                f"  <80%: {poly * 100 / all_r:.1f}%"
            )
        edge_ranking("Hot RET edges", edges_ret, args.top, modules, max_targets=2)
        edge_ranking("Hot INDR edges", edges_indr, args.top, modules, max_targets=3)
        edge_ranking("Hot INDR IC cold-miss edges", edges_ic, args.top, modules, max_targets=3)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", type=Path, nargs="+")
    maps = [HERE / "wowppc.map", HERE.parent / "build/wowppc.map"]
    parser.add_argument("--map", type=Path, default=next((m for m in maps if m.exists()), None))
    parser.add_argument("--timeline", action="store_true")
    parser.add_argument("--offsets", action="store_true", help="split blocks by 8-byte PPC bucket")
    parser.add_argument("--top", type=int, default=12)
    parser.add_argument("--since", type=float, default=0, help="first checkpoint time in seconds")
    parser.add_argument("--until", type=float, default=float("inf"), help="last checkpoint time in seconds")
    args = parser.parse_args()
    symbols = Symbols(args.map)
    for path in args.files:
        try:
            report(path, symbols, args)
        except (OSError, ValueError, IndexError, KeyError, StopIteration) as exc:
            parser.error(f"{path}: invalid or unavailable capture ({exc})")


if __name__ == "__main__":
    main()

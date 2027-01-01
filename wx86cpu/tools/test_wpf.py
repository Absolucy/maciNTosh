# SPDX-License-Identifier: GPL-2.0-only

import contextlib
import io
import struct
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest

import wpf


class ReportTests(unittest.TestCase):
    def test_filters_checkpoints_and_handles_address_reuse(self):
        def module(name):
            x, y = struct.unpack("<II", name)
            return [(b"MOD ", 0x400000, 0x500000, 0), (b"NAME", 0x400000, x, y)]

        rows = [
            (b"WPF1", 23, 0x400000, 100), (b"INIT", 0, 0, 8388608),
            (b"MAP ", 1, 0, 0), (b"TIME", 0, 0, 0),
            *module(b"test.exe"), (b"AOT ", 0x400018, 8, 1),
            (b"SLOT", 15, 5, 20), (b"TIME", 500, 0, 0),
            (b"JIT ", 0x400018, 16, 2), *module(b"next.dll"),
            (b"SLOT", 8, 3, 5), (b"JINS", 0, 0, 2), (b"TIME", 750, 0, 0),
            (b"AOT ", 0x400018, 0, 3), (b"NAT ", 4096, 0, 5),
            (b"SLOT", 9, 1, 1), (b"AINS", 0, 0, 1), (b"EXIT", 6, 0, 1),
            (b"RETN", 0, 40, 6), (b"INDR", 0, 48, 4),
            (b"CPU ", 500, 1000, 0), (b"STOP", 1000, 0, 1),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "test.wpf"
            path.write_bytes(b"".join(wpf.ROW.pack(*row) for row in rows))
            symbols = wpf.Symbols(None)
            symbols.timestamp = 2
            args = SimpleNamespace(since=6, until=10, offsets=True, timeline=True, top=10)
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                wpf.report(path, symbols, args)
        text = output.getvalue()
        self.assertIn("20 sampled PCs", text)
        self.assertIn("RETN shared dispatch PPC+0x28", text)
        self.assertIn("INDR shared dispatch PPC+0x30", text)
        self.assertIn("JIT test.exe+0x18 PPC+0x10", text)
        self.assertIn("AOT next.dll+0x18 PPC+0x0", text)
        self.assertNotIn("AOT test.exe", text)
        self.assertIn("timestamp mismatch", text)
        self.assertIn("1 records dropped", text)
        self.assertIn("user 1,000 ms", text)
        self.assertIn("peak live blocks 9  probes per install 2.000  longest 3", text)
        self.assertIn("native_exc 1", text)

    def test_pmu_uses_selected_deltas_and_group_local_denominators(self):
        def counters(step):
            rows = [("PMU1", 0x000c0209, 0, 2)]
            for i, counts in enumerate(((200, 3, 100, 2), (10, 9, 500, 1000),
                                        (1200, 3, 6, 600), (1000, 10, 8, 7))):
                for j, value in enumerate((*counts, 10000, 1, i == 1)):
                    n = (1 << 32) - 1 + step * value
                    rows.append(("PMC", i * 8 + j, n & 0xffffffff, n >> 32))
            return rows

        pmu = wpf.Monitor(1000000, True)
        pmu.update(counters(0), 0, False)
        pmu.update(counters(3), 5, False)
        pmu.update(counters(5), 10, True)
        self.assertEqual(pmu.totals[0], [400, 6, 200, 4, 20000, 2, 0])
        with contextlib.redirect_stdout(io.StringIO()) as report:
            pmu.show()
        for expected in ("IPC 0.500", "L1I 20.000", "ITLB 5.000", "DTLB 10.000",
                         "L1D 30.000", "branch 20.000", "87.500", "rejected 2", "CPU-wide"):
            self.assertIn(expected, report.getvalue())
        self.assertEqual(wpf.ratio(1, 0), "n/a")

    def test_unsupported_pmu_does_not_invent_measurements(self):
        pmu = wpf.Monitor(25000000, True)
        pmu.update([("PMU1", 0xc0209, 1, 1)], 0, False)
        pmu.update([], 5, True)
        with contextlib.redirect_stdout(io.StringIO()) as report:
            pmu.show()
        self.assertIn("emulator detected", report.getvalue())
        self.assertNotIn("IPC", report.getvalue())

    def test_truncated_write_keeps_previous_checkpoint(self):
        data = wpf.ROW.pack(b"TIME", 0, 1, 0) + wpf.ROW.pack(b"FALL", 0, 0, 23) + b"ST"
        with contextlib.redirect_stderr(io.StringIO()) as warnings:
            self.assertEqual(list(wpf.frames(data)), [(1 << 32, 0, [])])
        self.assertIn("incomplete", warnings.getvalue())


if __name__ == "__main__":
    unittest.main()

"""A matrix summary is valid only when all six jobs ran the expected changes."""
import json
from pathlib import Path
import struct
import tempfile
import unittest

from check import Difference, header_copies
from mutations import GROUPS, complete, group_numbers, report


class MatrixTest(unittest.TestCase):
    def test_incomplete_or_stale_groups_do_not_count(self):
        with tempfile.TemporaryDirectory() as work:
            out = Path(work)
            for group in GROUPS:
                results = {f"F{i:02}": "wrong answer" for i in group_numbers(group)}
                record = dict(group=group, checker="current", control="base", detected=results)
                report(out, group).write_text(json.dumps(record))
            complete(out, "current", "base")

            file = report(out, 2)
            record = json.loads(file.read_text())
            file.unlink()
            with self.assertRaises(FileNotFoundError):
                complete(out, "current", "base")

            skipped = record["detected"].copy()
            del skipped["F02"]
            for change in (dict(group=1), dict(checker="old"), dict(control="old"),
                           dict(detected=skipped), dict(detected=skipped | {"F02": ""})):
                with self.subTest(change=change):
                    file.write_text(json.dumps(record | change))
                    with self.assertRaises(RuntimeError):
                        complete(out, "current", "base")


class LayoutTest(unittest.TestCase):
    def test_only_known_headers_and_complete_recovery_records(self):
        with tempfile.TemporaryDirectory() as work:
            db = Path(work) / "game.zobrist"
            place = struct.pack("<QII", 28, 1, 0)
            header = b"ZOBRIST\0" + struct.pack("<I", 6) + place
            db.write_bytes(header + b"x")
            self.assertFalse(header_copies(db))
            db.write_bytes(header + b"x" + bytes(16) + place)
            self.assertTrue(header_copies(db))

            db.write_bytes(header + b"x" + bytes(32))
            with self.assertRaises(Difference):
                header_copies(db)
            db.write_bytes(header + b"x" + bytes(33))
            with self.assertRaisesRegex(RuntimeError, "unknown state trailer"):
                header_copies(db)
            db.write_bytes(header[:8] + struct.pack("<I", 7) + place + b"x")
            with self.assertRaisesRegex(RuntimeError, "no independent decoder"):
                header_copies(db)

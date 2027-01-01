"""A matrix summary is valid only when all jobs ran the expected changes."""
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


class GeneratedTest(unittest.TestCase):
    def test_only_a_nonempty_page_earns_credit(self):
        from collections import Counter
        from types import SimpleNamespace
        from generated import coverage
        from questions import Question, check_answer

        game = SimpleNamespace(year=2020, fields="row")
        databases = [[game]]
        for page, year, response in [(1, 2021, "0"), (2, 2020, "1")]:
            q = Question("games", (0,), page=page, conditions=(f"years|{year}:{year}",))
            hit = check_answer(q, response, databases)
            self.assertFalse(hit)
            with self.assertRaises(RuntimeError):
                coverage(Counter(years=int(hit)), {"years": 1})
        q = Question("games", (0,), conditions=("years|2020:2020",))
        self.assertTrue(check_answer(q, "1\t1|row", databases))
        with self.assertRaises(Difference):
            check_answer(q, "1\t1|wrong", databases)

    def test_shrink_keeps_the_two_interacting_examples_in_order(self):
        from generated import smaller
        values = list(range(20))
        self.assertEqual(smaller(values, lambda xs: 4 in xs and 17 in xs), [4, 17])


class InventoryTest(unittest.TestCase):
    def test_detect_new_function_and_method_but_ignore_trait_implementations(self):
        import inventory
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work) / "zobrist_core"
            folder.mkdir()
            (folder / "fn.new.html").write_text('<main id="main-content">')
            (folder / "struct.SomeType.html").write_text(
                '<main id="main-content"><h4 id="method.extra"><div id="trait-implementations">'
                '<h4 id="method.clone">')
            self.assertEqual(set(inventory.public(Path(work))), {
                ("fn", "core", "new"), ("struct", "core", "SomeType"),
                ("method", "core::SomeType", "extra"),
            })
            with self.assertRaisesRegex(Difference, "unlisted public items.*extra"):
                inventory.verify(Path(work))

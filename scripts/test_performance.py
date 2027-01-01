import tempfile
import unittest
from pathlib import Path

from performance import SCENARIOS, SESSIONS, read_checks, read_samples, summary


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "samples.csv"

    def test_incomplete_or_wrong_samples(self):
        rows = ["session,scenario,games,state,milliseconds,expected,actual,outcome"]
        for session in range(1, SESSIONS + 1):
            for name, state in SCENARIOS.items():
                rows.append(f"{session},{name},4,{state},0.125,4,4,correct")
        complete = "\n".join(rows) + "\n\nsummary\n"
        self.path.write_text(complete)
        times, counts = read_samples(self.path, 4)
        self.assertEqual(times["walk_e4"], [0.125] * 4)
        self.assertEqual(counts["walk_e4"], 4)
        for changed in ("", rows[1], rows[-1].replace("correct", "mismatch"),
                        rows[-1].replace("0.125", "NaN"), rows[-1].replace(",4,4,", ",4,3,")):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                self.path.write_text(complete.replace(rows[-1] + "\n", changed + "\n" if changed else ""))
                read_samples(self.path, 4)

    def test_missing_probe(self):
        digest = "a" * 64
        self.path.write_text(f"export,4,,4,{digest}\n" + f"query,1,1,2,{digest}\n" * 15)
        with self.assertRaisesRegex(ValueError, "Missing"):
            read_checks(self.path, 4)

    def test_compare_answers_across_file_formats(self):
        def checks(version, export, total):
            self.path.write_text(f"export,{version},,4,{export * 64}\n"
                                 + f"query,1,1,{total},{'a' * 64}\n" * 16)
            return read_checks(self.path, 4)

        earlier, later = checks(4, "a", 2), checks(5, "a", 2)
        self.assertEqual((earlier["format_version"], later["format_version"]), (4, 5))
        self.assertEqual(earlier["answers_sha256"], later["answers_sha256"])
        for other in (checks(5, "b", 2), checks(5, "a", 3)):
            self.assertNotEqual(earlier["answers_sha256"], other["answers_sha256"])

    def test_withhold_partial_results(self):
        for status in ("failed", "incomparable"):
            report = {"games": 4, "seed": 1, "status": status, "attempts": {
                "baseline": {"db_revision": "a", "database_bytes": 1000},
                "candidate": {"db_revision": "b", "database_bytes": 500},
            }}
            self.assertIn("withheld", summary(report))
            self.assertNotIn("%", summary(report))

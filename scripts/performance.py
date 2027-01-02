"""Compare two committed Store revisions on the same collection and machine."""

import argparse
import csv
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tempfile
import uuid

SIDES = ("baseline", "candidate")
ROUNDS = 5
SESSIONS = 4
SCENARIOS = {
    "open": "prepare", "first_query": "first", "header_pass": "first",
    "walk_e4": "new", "walk_e5": "new", "walk_nf3": "new", "walk_nc6": "new",
    "jump_uncommon": "new", "jump_rare": "new", "jump_deep": "new", "jump_absent": "new",
    "back_nf3": "repeat", "back_e4": "repeat", "back_start": "repeat",
    "page_2_nc6": "repeat", "page_10_e4": "repeat", "last_after_queue": "repeat",
    "last_among_concurrent": "repeat",
}


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def build(folder, attempt, log):
    archive = folder / "source.tar"
    revision = attempt["db_revision"]
    subprocess.run(["git", "archive", "-o", archive, revision], check=True)
    with tarfile.open(archive) as source:
        source.extractall(folder, filter="data")
    examples = Path("crates/store/examples")
    for path in (examples / "position_walk.rs", examples / "position_walk/prepare.rs"):
        (folder / path).parent.mkdir(exist_ok=True)
        shutil.copyfile(path, folder / path)
    attempt["lockfile_sha256"] = sha256(folder / "Cargo.lock")
    target = folder / "target"
    env = os.environ.copy()
    env.pop("CARGO_BUILD_BUILD_DIR", None)
    env.update(CARGO_TARGET_DIR=str(target), CARGO_BUILD_TARGET_DIR=str(target))
    command = ["cargo", "build", "--release", "--locked", "-p", "zobrist-store",
               "--example", "position_walk"]
    attempt["rustc"] = subprocess.check_output(["rustc", "-V"], cwd=folder, text=True).strip()
    subprocess.run(command, cwd=folder, env=env, stdout=log, stderr=log, check=True)
    return target / "release/examples/position_walk"


def read_checks(path, games):
    with path.open() as source:
        rows = list(csv.reader(source))
    if len(rows) != 17 or any(len(row) != 5 for row in rows):
        raise ValueError("Missing import or search evidence")
    export, *queries = rows
    if export[0] != "export" or int(export[3]) != games:
        raise ValueError("Wrong number of exported games")
    for kind, number, ply, total, digest in queries:
        if (kind != "query" or not 1 <= int(number) <= games or int(ply) < 0
                or not 1 <= int(total) <= games or len(bytes.fromhex(digest)) != 32):
            raise ValueError("Invalid search evidence")
    if len(bytes.fromhex(export[4])) != 32:
        raise ValueError("Invalid export digest")
    # Each side reads its own file, so the answers can be compared even if the file format changed.
    answers = json.dumps([export[2:], queries]).encode()
    return {"format_version": int(export[1]), "export_sha256": export[4],
            "queries": len(queries), "answers_sha256": hashlib.sha256(answers).hexdigest()}


def read_samples(path, games):
    raw, separator, _ = path.read_text().partition("\n\n")
    if not separator:
        raise ValueError("Incomplete walk")
    remaining = {(session, name) for session in range(1, SESSIONS + 1) for name in SCENARIOS}
    times = {name: [] for name in SCENARIOS}
    counts = {}
    for row in csv.DictReader(raw.splitlines()):
        name = row["scenario"]
        key = (int(row["session"]), name)
        elapsed = float(row["milliseconds"])
        if (key not in remaining or row["state"] != SCENARIOS[name] or int(row["games"]) != games
                or row["outcome"] != "correct" or not math.isfinite(elapsed) or elapsed < 0
                or not 0 <= int(row["expected"]) <= games
                or row["expected"] != row["actual"]
                or counts.setdefault(name, int(row["expected"])) != int(row["actual"])):
            raise ValueError(f"Invalid or failed sample in {path.name}")
        remaining.remove(key)
        times[name].append(elapsed)
    if remaining:
        raise ValueError(f"Missing samples in {path.name}")
    return times, counts


def measure(options, report, root, log):
    attempts = report["attempts"]
    binaries = {}
    databases = {}
    for side in SIDES:
        folder = root / side
        folder.mkdir()
        attempt = attempts[side]
        attempt["status"] = "building"
        binaries[side] = build(folder, attempt, log)
        databases[side] = folder / "games.zobrist"
        attempt["status"] = "built"

    source = options.pgn
    if source is None:
        source = root / "games.pgn"
        subprocess.run([binaries["baseline"], "--games", str(options.games), "--write-pgn", source],
                       check=True, stderr=log)
    report["input_sha256"] = sha256(source)
    for side in SIDES:
        attempt = attempts[side]
        attempt["status"] = "checking"
        path = options.output / f"{side}-checks.csv"
        attempt["evidence"].append(path.name)
        with path.open("w") as checks:
            subprocess.run([binaries[side], "--prepare", source, "--file", databases[side],
                            "--seed", str(options.seed)], stdout=checks, stderr=log, check=True)
        attempt.update(read_checks(path, options.games))
        if sha256(source) != report["input_sha256"]:
            raise ValueError("PGN changed during comparison")
        if options.pgn is None and attempt["export_sha256"] != report["input_sha256"]:
            raise ValueError("Generated PGN did not round-trip")
        attempt["database_bytes"] = databases[side].stat().st_size
        attempt["status"] = "verified"
    if attempts["baseline"]["rustc"] != attempts["candidate"]["rustc"]:
        report["status"] = "incomparable"
        raise ValueError("Compiler versions differ")
    if attempts["baseline"]["answers_sha256"] != attempts["candidate"]["answers_sha256"]:
        report["status"] = "incomparable"
        raise ValueError("Export or search answers differ")

    samples = {side: {name: [] for name in SCENARIOS} for side in SIDES}
    expected = None
    for index in range(ROUNDS):
        for side in (SIDES if index % 2 == 0 else reversed(SIDES)):
            attempt = attempts[side]
            attempt["status"] = "timing"
            path = options.output / f"{side}-{index + 1}.csv"
            attempt["evidence"].append(path.name)
            with path.open("w") as raw:
                subprocess.run([binaries[side], "--file", databases[side], "--sessions",
                                str(SESSIONS)], check=True, stdout=raw, stderr=log)
            times, counts = read_samples(path, options.games)
            if expected is not None and counts != expected:
                report["status"] = "incomparable"
                raise ValueError("Walk results differ across samples")
            expected = counts
            for name in SCENARIOS:
                samples[side][name].extend(times[name])
            attempt["status"] = "verified"
    for side in SIDES:
        attempt = attempts[side]
        attempt["latency_ms"] = {}
        for name, times in samples[side].items():
            times.sort()
            attempt["latency_ms"][name] = {
                "state": SCENARIOS[name], "samples": len(times), "min": times[0], "max": times[-1],
                "p50": times[math.ceil(len(times) * .5) - 1], "p95": times[math.ceil(len(times) * .95) - 1],
            }
        attempt["status"] = "complete"
    report["status"] = "complete"


def summary(report):
    baseline, candidate = (report["attempts"][side] for side in SIDES)
    lines = [f"## Database comparison · {report['status']}", "",
             f"{report['games']:,} games · seed {report['seed']} · "
             f"{baseline['db_revision'][:10]} → {candidate['db_revision'][:10]}", ""]
    if report["status"] != "complete":
        lines.append("Comparison withheld. See report.json, run.log and the last CSV for the failing step.")
        return "\n".join(lines)
    if report["control"]:
        lines += ["**Control run.** Library sources and build inputs are unchanged. Timing differences show noise.", ""]
    formats = [attempt["format_version"] for attempt in (baseline, candidate)]
    if formats[0] != formats[1]:
        lines += [f"**The file format changed** from version {formats[0]} to {formats[1]}.", ""]
    lines += ["Both exports and 16 seeded searches agreed. Each timing uses 20 warm-cache samples.",
              "Timings are diagnostic. Check the range before interpreting a change.", "",
              "| Metric | Baseline | Candidate | Change |",
              "| --- | ---: | ---: | ---: |"]

    def row(label, first, second):
        change = f"{(second / first - 1):+.1%}" if first else "—"
        lines.append(f"| {label} | {first:,} | {second:,} | {change} |")

    row("Database bytes", baseline["database_bytes"], candidate["database_bytes"])
    row("Bytes per game", round(baseline["database_bytes"] / report["games"], 2),
        round(candidate["database_bytes"] / report["games"], 2))
    for name in ("walk_e4", "jump_deep", "page_10_e4", "first_query"):
        for rank in ("p50", "p95"):
            row(f"{name} {rank} (ms)", baseline["latency_ms"][name][rank],
                candidate["latency_ms"][name][rank])
    lines += ["", "All 18 scenarios, ranges and evidence files are listed in report.json."]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", default="HEAD^1")
    parser.add_argument("--games", type=int, default=10000)
    parser.add_argument("--seed", type=int, default=342)
    parser.add_argument("--pgn", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    options = parser.parse_args()
    if options.games < 1 or not 0 <= options.seed < 2**64:
        parser.error("Use a positive game count and an unsigned 64-bit seed")
    options.output.mkdir(parents=True)
    run = str(uuid.uuid4())
    report = {
        "comparison_id": run, "games": options.games, "seed": options.seed,
        "started_at": datetime.now(timezone.utc).isoformat(),
        "input": "local" if options.pgn else "generated",
        "machine": {"system": platform.platform(), "cores": os.cpu_count(),
                    "runner": os.environ.get("RUNNER_NAME", "local")},
        "status": "failed", "log": "run.log",
        "attempts": {side: {"run_id": f"{run}-{side}", "db_revision": "unknown",
                            "status": "pending", "evidence": []} for side in SIDES},
    }
    attempts = report["attempts"]
    attempts["candidate"]["baseline_run_id"] = attempts["baseline"]["run_id"]
    with (options.output / "run.log").open("w") as log:
        try:
            for side, revision in zip(SIDES, (options.baseline, "HEAD")):
                args = ["git", "rev-parse", "--verify", "--end-of-options", revision + "^{commit}"]
                attempts[side]["db_revision"] = subprocess.check_output(args, text=True).strip()
            report["verifier_revision"] = attempts["candidate"]["db_revision"]
            report["control"] = not subprocess.check_output([
                "git", "diff", "--name-only", attempts["baseline"]["db_revision"],
                report["verifier_revision"], "--", "crates/core", "crates/store/src",
                "crates/store/Cargo.toml", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
            ])
            subprocess.run(["git", "diff", "--quiet", "HEAD", "--", "crates/store/examples",
                            "scripts/performance.py"], check=True)
            with tempfile.TemporaryDirectory() as work:
                measure(options, report, Path(work), log)
        except (OSError, ValueError, KeyError, subprocess.SubprocessError, tarfile.TarError) as error:
            print(error, file=log)
            report["error"] = str(error)
            for attempt in attempts.values():
                if attempt["status"] in ("building", "checking", "timing"):
                    attempt["failed_step"] = attempt["status"]
                    attempt["status"] = "failed"
        finally:
            (options.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
            (options.output / "summary.md").write_text(summary(report) + "\n")
    return int(report["status"] != "complete")


if __name__ == "__main__":
    raise SystemExit(main())

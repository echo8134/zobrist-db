"""Run a group of source mutations or verify all reports."""
import argparse
import hashlib
import json
import os
import random
from pathlib import Path
import subprocess as sp
import tempfile

import edges
import generated
import questions
import sizes
import inventory
import notation
import sequences
import studies
import surface
from check import (HERE, Difference, Trial, build, checker_revision, corpus,
                   require, resolve, snapshot)
from faults import FAULTS

GROUPS = range(1, 16)
COUNT = 141


def group_numbers(group):
    # Keep the original groups stable when adding parallel jobs.
    if group <= 12:
        return range(group, 121, 12)
    return range(121 + group - 13, COUNT + 1, 3)


def exercise(case, trial, root, files):
    # Exercise the same production checks on a fixed, reproducible subset.
    if case == "inventory":
        inventory.check(root, dict(os.environ, CARGO_TARGET_DIR=str(root.parent / "target")), release=False)
    elif case == "spanning":
        sizes.spanning(trial, [4096])
    elif case in ("files", "editing", "recovery", "downloads", "imports"):
        getattr(surface, case)(trial)
    elif case in ("notation", "comments", "rules"):
        getattr(notation, case)(trial)
    elif case == "sequences":
        sequences.sequences(trial)
    elif case == "studies":
        studies.studies(trial)
    elif case == "questions":
        rng = random.Random(1)
        _, databases, paths = questions.setup(trial, rng)
        questions.exercise(trial, rng, "original", databases, paths)
    elif case == "trees":
        generated.trees(trial, 1)
    elif case == "lengths":
        sizes.lengths(trial, only="text")
    elif case == "counts":
        sizes.counts(trial, thresholds=[4096])
    elif case == "segments":
        sizes.segments(trial, thresholds=[sizes.BLOCK])
    elif case == "rewrites":
        sizes.rewrites(trial)
    elif case == "legacy":
        trial.legacy(root)
    elif case == "durability":
        trial.durability()
    elif case == "samples":
        trial.samples(files)
        for label in sorted(trial.plans, reverse=True):
            trial.search(label, verbose=False)
    else:
        getattr(edges, case)(trial)


def site(number):
    crate, _, name = FAULTS[number][1].partition("/")
    if not name:
        crate, name = "store", crate
    return f"crates/{crate}/src/{name}.rs"


def changed(original, number):
    _, module, *edits = FAULTS[number]
    data = original
    for old, new in zip(edits[::2], edits[1::2], strict=True):
        require(old != new and data.count(old.encode()) == 1, f"F{number:02} edit site {module}")
        data = data.replace(old.encode(), new.encode())
    require(data != original, f"F{number:02} did not change {module}")
    return data


def plant(root, sources, number):
    path = root / site(number)
    data = sources[path] = changed(sources[path], number)
    path.write_bytes(data)
    return hashlib.sha256(data).hexdigest()


def run(work, files, oracle, control, cases, mutation=None):
    root = work / "source"
    sources = snapshot(control, root)
    label = control
    if mutation is not None:
        label += "+" + plant(root, sources, mutation)
    probe, _ = build(root, work, label, sources)
    for case in cases:
        with tempfile.TemporaryDirectory(dir=work) as folder:
            trial = Trial(Path(folder), probe, oracle)
            try:
                exercise(case, trial, root, files)
            except Difference as error:
                if mutation is None:
                    raise
                message = " ".join(str(error).replace(str(work), "$WORK").split())[:500]
                require(message, f"empty discrepancy for F{mutation:02}")
                print(f"F{mutation:02} {case} detected {message}", flush=True)
                return message
            require(mutation is None, f"F{mutation} was missed by {case}")


def prove(work, data, control, numbers):
    files = corpus(work, data)
    target = work / "oracle"
    sp.run(["cargo", "build", "--release", "--offline", "--locked"], cwd=HERE,
           env=dict(os.environ, CARGO_TARGET_DIR=str(target)), check=True)
    oracle = target / "release/second-checker"
    with tempfile.TemporaryDirectory(dir=work) as clean:
        cases = sorted({FAULTS[n][0] for n in numbers})
        run(Path(clean), files, oracle, control, cases)
    results = {}
    for number in numbers:
        with tempfile.TemporaryDirectory(dir=work) as changed:
            results[f"F{number:02}"] = run(Path(changed), files, oracle, control,
                                           [FAULTS[number][0]], number)
    return results


def report(out, group):
    return out / f"group-{group}.json"


def complete(out, checker, control):
    found = set()
    for group in GROUPS:
        record = json.loads(report(out, group).read_text())
        require((record["checker"], record["control"], record["group"]) == (checker, control, group),
                f"wrong source or group {group}")
        results = record["detected"]
        require(set(results) == {f"F{i:02}" for i in group_numbers(group)}
                and all(isinstance(s, str) and s.strip() for s in results.values()),
                f"missing or unexpected results in group {group}")
        found.update(results)
    require(len(found) == COUNT, "incomplete proof")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--group", type=int, choices=GROUPS)
    mode.add_argument("--complete", action="store_true")
    parser.add_argument("--control", required=True, help="unmodified library commit")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--data", type=Path)
    args = parser.parse_args()
    # A planted fault can leave a variable unused, which the other jobs refuse.
    os.environ["CARGO_BUILD_WARNINGS"] = "allow"
    require(set(FAULTS) == set(range(1, COUNT + 1)), "incomplete fault list")
    require(len({edit[1:] for edit in FAULTS.values()}) == COUNT, "duplicate fault")
    control = resolve(args.control)
    checker = checker_revision()
    out = args.out.resolve()
    if args.complete:
        complete(out, checker, control)
        print(f"checker {checker} control {control} detected {COUNT} of {COUNT} faults")
        return
    require(args.data, "a group needs --data")
    out.mkdir(parents=True, exist_ok=True)
    result = report(out, args.group)
    require(not result.exists(), f"existing result {result}")
    with tempfile.TemporaryDirectory(dir=out) as folder:
        detected = prove(Path(folder), args.data, control, group_numbers(args.group))
    require(checker_revision() == checker, "checker changed")
    result.write_text(json.dumps(dict(checker=checker, control=control, group=args.group,
                                      detected=detected), indent=2) + "\n")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Check an immutable Store revision against a separate PGN reader and v6 decoder."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import itertools
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess as sp
import sys
import tempfile

import legacy

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
CORPUS = {
    "standard_rated_2013-01": "aa40b3671fa3cf1072eb182892cd90b0e1e003a4a5943492f64b77e7f3fd1635",
    "chess960_rated_2015-01": "cab2c3b5ccb17e53d2f7c3dc256894b1d8f7e32f71a10cdfe6292095622df9d7",
    "broadcast_2024-03": "1174cfd7900603ab9f435a1f37f0447aa613c3d646e650e8828e0a6eb7766551",
}
FIXTURES = {
    "append.pgn": "4dde67df89da7fb748871d36be7c8db2c47ea0812d5828b0db716d5364bd5b41",
    "cases.pgn": "f876f7593cb2aeb64cbfd06fdae98e9a6dac4b5cf068ecf86c5062a7422289a9",
    "replace.pgn": "23eed60020479674398688c4183c65fd47c6eb81125e492fff36ef85bd3870b7",
    "v1.pgn": "319d5e5f72dfe28a2cb7450ef36d16bcc92c8f2f48d1b56ac35f4b70718d127e",
    "v5.pgn": "b0e846164ff3f8f229bf6dfda8149c7d46e413aed744c520b6783f75ad0f276d",
}
LEGACY = {
    1: "a042495845975884d12d84656dbd30f12d3dcffe9f68040e2fe47632cd08b709",
    5: "bf89d9a64b892b6e1e2ed1a53a74b03fbd4602f9847a98c4edd873802bc5e8cb",
}
FILTERS = set("player year rating one result eco material placement note variation symbol combined".split())


class Difference(Exception):
    """A completed observation disagreed. Build and harness errors never count as detections."""


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def compare(actual, expected, what):
    if actual != expected:
        raise Difference(f"{what}: expected {str(expected)[:500]}, got {str(actual)[:500]}")


def git(*args):
    return sp.check_output(["git", *args], cwd=REPO)


def resolve(rev):
    return git("rev-parse", "--verify", "--end-of-options", rev + "^{commit}").decode().strip()


def different(rev, other):
    require(rev != other, "candidate and baseline resolve to the same commit")


def header_copies(db):
    """Recognise only the two v6 layouts written by a completed save."""
    with db.open("rb") as file:
        header = file.read(28)
        require(len(header) == 28 and header[:8] == b"ZOBRIST\0", "unknown database header")
        version, state, length = struct.unpack_from("<IQI", header, 8)
        require(version == 6, f"no independent decoder for database version {version}")
        file.seek(state + length)
        trailer = file.read(33)
        require(state + length <= db.stat().st_size and len(trailer) in (0, 32),
                "unknown state trailer, update the independent decoder")
        if trailer:
            compare(trailer[16:], header[12:], "saved header copy")
        return bool(trailer)


def checker_revision():
    require(not git("status", "--porcelain", "--untracked-files=all", "--", "tools/second-checker"),
            "uncommitted checker files")
    rev = resolve("HEAD")
    # Also refuse a checker copied into an untracked or ignored directory.
    for path in [HERE / "check", *HERE.glob("*.py"), HERE / "probe.rs", *HERE.glob("probe/*.rs"), *HERE.glob("src/*.rs"),
                 HERE / "inventory.txt", HERE / "Cargo.toml", HERE / "Cargo.lock"]:
        require(git("show", f"{rev}:{path.relative_to(REPO)}") == path.read_bytes(),
                f"checker differs from commit: {path.name}")
    return rev


def snapshot(rev, root, tests=None, own_probe=False):
    """Unpacks a revision with the probe of this checker or with its own. If a change lets a function
    return something else, no single probe builds with both sides of it."""
    home = root / HERE.relative_to(REPO) if own_probe else HERE
    root.mkdir()
    with sp.Popen(["git", "archive", rev], cwd=REPO, stdout=sp.PIPE) as archive:
        sp.run(["tar", "-xf", "-", "-C", root], stdin=archive.stdout, check=True)
        require(archive.wait() == 0, "archive failed")
    sources = {}
    for entry in git("ls-tree", "-r", "-z", rev, "Cargo.toml", "Cargo.lock", "crates").split(b"\0"):
        if not entry:
            continue
        meta, name = entry.split(b"\t", 1)
        path = root / name.decode()
        data = path.read_bytes()
        blob = hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()
        require(blob == meta.split()[2].decode(), f"wrong source for {path}")
        sources[path] = data
    if tests:
        # A candidate must not supply the tests that decide whether its
        # checksums work. Replace the whole suite, including its fixtures.
        folder = root / "crates/store/tests"
        shutil.rmtree(folder, ignore_errors=False)
        sources = {p: b for p, b in sources.items() if not p.is_relative_to(folder)}
        with sp.Popen(["git", "archive", tests, "crates/store/tests"], cwd=REPO, stdout=sp.PIPE) as archive:
            sp.run(["tar", "-xf", "-", "-C", root], stdin=archive.stdout, check=True)
            require(archive.wait() == 0, "test archive failed")
        # The end of the last required state can precede optional recovery
        # bytes. Cut into that state even when a trailer follows it.
        path = folder / "database.rs"
        path.write_text(path.read_text().replace("for length in [state, bytes.len() - 1] {",
            "for length in [state, state + u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize - 1] {"))
        sources.update({p: p.read_bytes() for p in folder.rglob("*") if p.is_file()})
    probe = root / "crates/store/examples/safety_probe.rs"
    require(not probe.exists(), "probe already present in library")
    shutil.copyfile(home / "probe.rs", probe)
    sources[probe] = probe.read_bytes()
    for module in home.glob("probe/*.rs"):
        dest = probe.parent / "probe" / module.name
        dest.parent.mkdir(exist_ok=True)
        require(not dest.exists(), "probe module already present")
        shutil.copyfile(module, dest)
        sources[dest] = dest.read_bytes()
    return sources


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity(probe, rev):
    require(sp.check_output([probe, "identity"]).decode().strip() == rev, "wrong probe revision")


def build(root, work, rev, sources, release=False):
    require(not (work / "target").exists(), "reused candidate build directory")
    for path, data in sources.items():
        require(path.read_bytes() == data, f"source changed: {path}")
    env = dict(os.environ, CHECKED_REVISION=rev, CARGO_TARGET_DIR=str(work / "target"),
               CARGO_PROFILE_DEV_DEBUG="0", TMPDIR=str(work))
    sp.run(["cargo", "build", "--offline", "--locked", "--example", "safety_probe",
            *(["--release"] if release else [])], cwd=root, env=env, check=True)
    profile = "release" if release else "debug"
    probe = work / f"target/{profile}/examples/safety_probe"
    identity(probe, rev)
    return probe, env


def input_file(path, checksum):
    require(digest(path) == checksum, f"wrong input {path}")


def corpus(work, data):
    for name, checksum in FIXTURES.items():
        input_file(HERE / name, checksum)
    files = []
    for name, checksum in CORPUS.items():
        src = data / f"lichess_db_{name}.pgn.zst"
        input_file(src, checksum)
        path = work / f"{name}.pgn"
        with path.open("wb") as out:
            sp.run(["zstd", "-dc", src], stdout=out, check=True)
        files.append(path)
    require(len(files) == 3, "missing corpus")
    return files


def records(path):
    # Source framing only. Each batch is independently parsed twice.
    game = bytearray()
    with path.open("rb") as source:
        for line in source:
            if line.startswith(b'[Event "') and game:
                yield bytes(game).strip() + b"\n\n"
                game.clear()
            game.extend(line)
        if game:
            yield bytes(game).strip() + b"\n\n"


# A full disk, no memory, too many open files or a broken drive says nothing about the library.
COMPUTER = re.compile(rb"\b(?:os error |code: )(?:5|12|23|24|28|30|122)\b|"
                      rb"No space left|StorageFull|QuotaExceeded|OutOfMemory")


def invoke(cmd, **kwargs):
    result = sp.run(cmd, stderr=sp.PIPE, **kwargs)
    if result.returncode == 101 and b"panicked at" in result.stderr:
        if COMPUTER.search(result.stderr):
            raise RuntimeError(f"the computer failed: {cmd}: {result.stderr.decode()[-500:]}")
        raise Difference(f"{Path(cmd[0]).name} {cmd[1]}: {result.stderr.decode()[:1100]}")
    if result.returncode:
        raise RuntimeError(f"{cmd}: {result.returncode} {result.stderr.decode()[:500]}")
    return result.stdout


def publication(target, before):
    # An acknowledgement must be for the file we requested. Check the
    # entire directory, including hidden staging folders and stray links.
    after = set(target.parent.iterdir())
    difference = after ^ (before | {target})
    compare(sorted(p.name for p in difference), [], f"{target.name} unexpected or missing entries")
    compare(target.is_file() and not target.is_symlink(), True, f"{target.name} regular file")


def check_publication(calls, target):
    """The last write of the staged file and its final name both need a sync."""
    header = re.search(r"^pwrite64\(\d+<([^>]+)>.*?, 16, 12\) += 16", calls, re.M)
    if not header:
        raise Difference("no staged header")
    staged = re.escape(header[1])
    writes = list(re.finditer(rf"^(?:pwrite64|write)\(\d+<{staged}>", calls, re.M))
    rest = calls[writes[-1].end():]
    for pattern in [rf"^fsync\(\d+<{staged}>\) += 0",
                    rf"^(?:link|rename)\w*\(.*{re.escape(target.name)}.* = 0",
                    rf"^fsync\(\d+<{re.escape(str(target.parent))}>\) += 0",
                    r'^write\(1.*"saved']:
        match = re.search(pattern, rest, re.M)
        if not match:
            raise Difference(f"{target.name} missing publication step {pattern}")
        rest = rest[match.end():]


class Trial:
    def __init__(self, path, probe, oracle):
        self.path = path
        self.probe = probe
        self.oracle = oracle
        require(not probe.samefile(oracle) and digest(probe) != digest(oracle), "compared with itself")
        self.games = self.positions = self.searches = self.faults = 0
        self.io_faults = 0
        self.plans = {}
        self.finished = set()
        self.traced = set()
        self.copies = None
        self.named = 0

    def save(self, op, db, *args):
        target = args[0] if op == "backup" else db
        before = set(target.parent.iterdir())
        cmd = [self.probe, op, db, *args]
        # The small first-game correction is a staged replacement. A
        # correction in a large collection can append a state in place.
        staged = op in ("backup", "upgrade") or (op == "replace" and len(args) == 1)
        if staged and op not in self.traced:
            trace = self.path / "publication.trace"
            trace.touch()
            before = set(target.parent.iterdir())
            output = invoke(["strace", "-qq", "-yy", "-s", "512", "-o", trace,
                             "-e", "trace=pwrite64,fsync,fdatasync,renameat2,rename,renameat,link,linkat,write",
                             *cmd], stdout=sp.PIPE)
            check_publication(trace.read_text(), target)
            self.traced.add(op)
        else:
            output = invoke(cmd, stdout=sp.PIPE)
        compare(output, b"saved\n", op)
        publication(target, before)

    def verify(self, name, db, pgn, count, indexed, *, named=False, exported=None, missing_index=False):
        require(name not in self.plans and name not in self.finished, "duplicate step")
        copies = header_copies(db)
        if self.copies is None:
            self.copies = copies
        compare(copies, self.copies, f"{name} consistent recovery layout")
        source = self.path / f"{name}.pgn"
        source.write_bytes(pgn)
        plan = source.with_suffix(".plan")
        dump = source.with_suffix(".dump")
        with dump.open("wb") as out:
            invoke([self.probe, "scan-dump" if missing_index else "dump", db], stdout=out)
        export = [exported] if exported else []
        if name in ("scan-create", "index-create"):
            written = source.with_suffix(".export")
            with written.open("wb") as out:
                invoke([self.probe, "export", db], stdout=out)
            # A permissive parser may also accept an unescaped backslash.
            compare(written.read_bytes().splitlines().count(br'[Site "A\\B"]'), 1, "escaped tag")
            export.append(written)
        kind = "backup" if name.endswith("-backup") else "ordinary"
        stats = invoke([self.oracle, source, str(count), db, str(indexed).lower(), dump, plan, kind, *export],
                       stdout=sp.PIPE).decode().split()
        checked, identity, history, npos, filters = stats
        saves = history.rstrip(",").split(",")
        if not named:
            facts = invoke([self.probe, "history", db], stdout=sp.PIPE).decode().splitlines()
            compare(facts, [identity, *(s.rsplit(":", 1)[0] for s in saves)], f"{name} ID and history")
        require(int(checked) == count and int(filters) == len(FILTERS), f"short check {name}")
        require(int(npos) > 0, "no positions")
        self.games += count
        if named:
            self.named += 1
            plan.unlink()
        else:
            self.plans[name] = (db, plan, int(npos))
        dump.unlink()
        source.unlink()
        return identity, saves

    def search(self, name, verbose=True):
        db, plan, npos = self.plans.pop(name)
        expected = plan.read_bytes().splitlines()
        keys = [row.split(b"\t", 1)[0].decode() for row in expected]
        require(len(set(keys)) == len(keys) == npos + len(FILTERS), f"missing questions {name}")
        require(set(keys) >= FILTERS, "skipped filter")
        request = "".join(q + "\n" for q in keys).encode()
        raw = invoke([self.probe, "search", db], input=request, stdout=sp.PIPE)
        actual = raw.splitlines()
        compare(len(actual), len(expected), f"{name} answer count")
        for q, got, want in zip(keys, actual, expected, strict=True):
            compare(got, want, f"{name} {q}")
            self.positions += int(q not in FILTERS)
            self.searches += 1
        self.finished.add(name)
        if name in ("scan-create", "index-create"):
            # Exact answers for the synthetic prefix. Public games may match
            # these conditions too, and appear after the first 25.
            import ast
            extra = {"accent": [16], "average": [1, 25], "two-queens": [23, 24],
                     "promoted": [24], "shape": [24, 25], "novelty": [25]}
            more = invoke([self.probe, "search", db], input=("\n".join(extra)+"\n").encode(),
                          stdout=sp.PIPE)
            for q, answer in zip(extra, more.decode().splitlines(), strict=True):
                key, response = answer.split("\t")
                total, numbers = response.removesuffix(" []").split(" ", 1)
                rows = ast.literal_eval(numbers)
                compare((key, int(total)), (q, len(rows)), "filter total")
                compare([n for n in rows if n <= 25], extra[q], f"{name} {q}")
                self.searches += 1
        if verbose:
            print(f"{name}: {npos} positions, {len(expected)} searches", flush=True)

    def sequence(self, data, count, indexed):
        label = "index" if indexed else "scan"
        original = self.path / f"{label}-create.zobrist"
        source = self.path / "input.pgn"
        source.write_bytes(data)
        self.save("create", original, source)
        identity, history = self.verify(original.stem, original, data, count, indexed)
        compare(len(history), 1, "initial history")
        for op in ("append", "replace", "backup"):
            db = self.path / f"{label}-{op}.zobrist"
            if op == "backup":
                self.save(op, original, db)
            else:
                shutil.copyfile(original, db)
                change = HERE / f"{op}.pgn"
                self.save(op, db, change)
                if op == "append":
                    count += 1
                    data += change.read_bytes()
                else:
                    data = change.read_bytes() + b"\n" + data[data.index(b'[Event "Transposition"'):]
            key, saves = self.verify(db.stem, db, data, count, indexed)
            compare(key, identity, op + " collection ID")
            compare(saves if op == "backup" else saves[1:], history, op + " save chain")
            compare(len(set(s.split(":")[2] for s in saves)), len(saves), "unique save names")
            history = saves
            original = db

    def legacy(self, root):
        for version, count in [(1, 2), (2, 130), (3, 130), (4, 130), (5, 3)]:
            db = self.path / f"upgrade-{version}.zobrist"
            if version in (1, 5):
                shutil.copyfile(root / f"crates/store/tests/fixtures/version-{version}.zobrist", db)
                input_file(db, LEGACY[version])
                pgn = (HERE / f"v{version}.pgn").read_bytes()
            else:
                data, pgn = legacy.collection(version, count)
                db.write_bytes(data)
            compare(int.from_bytes(db.read_bytes()[8:12], "little"), version, "fixture version")
            if version == 5:
                identity, history = legacy.saves(db.read_bytes())
            self.save("upgrade", db)
            key, saves = self.verify(db.stem, db, pgn, count, count >= 128)
            if version == 5:
                compare(key, identity, "upgrade ID")
                compare([s.rsplit(":", 1)[0] for s in saves[1:]], history, "upgrade history")
            self.search(db.stem)
        for label, data, pgn in legacy.setups():
            db = self.path / f"{label}.zobrist"
            db.write_bytes(data)
            self.save("upgrade", db)
            self.verify(label, db, pgn, 1, False)
            self.search(label)

    def samples(self, files):
        cases = (HERE / "cases.pgn").read_bytes() + b"\n"
        for n in (20, 64):
            games = [g for path in files for g in itertools.islice(records(path), n)]
            require(len(games) == 3 * n, "short input")
            self.sequence(cases + b"".join(games), 25 + 3*n, n == 64)

    def quick(self, root, files):
        self.samples(files)
        self.durability()
        expected = {mode + "-" + op for mode in ("scan", "index")
                    for op in ("create", "append", "replace", "backup")} | {"tiny", "synced"}
        require(self.plans.keys() == expected, "skipped snapshot")
        for name in sorted(expected, reverse=True):
            self.search(name)
        self.legacy(root)
        expected.update(("no-rights", "many-queens"))
        require(self.finished == expected | {f"upgrade-{i}" for i in range(1, 6)}, "skipped searches")
        require((self.games, self.positions, self.searches) == (1614, 1036, 1252)
                and self.io_faults > 0 and not self.plans, "incomplete comparison")

    def full(self, files):
        sizes = {}
        start, positions, searches = self.games, self.positions, self.searches
        before = len(self.finished)
        # First compare all stored games, keeping only the databases and
        # questions. Never proceed to a search after a failed game check.
        for path in files:
            expected = 0
            with path.open("rb") as source:
                for line in source:
                    expected += line.startswith(b'[Result "')
            checked = 0
            # 17 records in January 2015 literally give "?" for the Chess960
            # setup. They must get an InvalidFen report and no moves.
            bad = [g for g in records(path) if b'[FEN "?"]' in g]
            require(len(bad) == (17 if path.stem == "chess960_rated_2015-01" else 0),
                    "unexpected set of unreadable start positions")
            if bad:
                damaged = self.path / "unknown-start.pgn"
                damaged.write_bytes(b"".join(bad))
                report = invoke([self.probe, "rejected", damaged], stdout=sp.PIPE)
                compare(report, b"".join(f"{n} Some(InvalidFen) 0\n".encode() for n in range(1,18)),
                        "unknown-start reports")
                print("17 invalid Chess960 setup reports verified", flush=True)
            valid = (g for g in records(path) if b'[FEN "?"]' not in g)
            for batch, games in enumerate(itertools.batched(valid, 2048)):
                label = f"{path.stem}-{batch}"
                db = self.path / f"{label}.zobrist"
                source = self.path / "batch.pgn"
                data = b"".join(games)
                source.write_bytes(data)
                print(f"{label} starts at game {checked+1}", flush=True)
                self.save("create", db, source)
                self.verify(label, db, data, len(games), len(games) >= 128)
                checked += len(games)
            require(expected == checked + len(bad) == {"standard_rated_2013-01": 121332,
                    "chess960_rated_2015-01": 18559, "broadcast_2024-03": 17381}[path.stem],
                    f"short public input {path.name}")
            sizes[path.name] = checked
        require(len(sizes) == 3 and self.games == start + sum(sizes.values()), "short full run")
        batches = len(self.plans)
        for label in sorted(self.plans):
            self.search(label)
        require(not self.plans and len(self.finished) == before + batches, "missing public searches")
        require((batches, self.games - start, self.positions - positions, self.searches - searches)
                == (79, 157255, 87964, 88912),
                "incomplete public comparison")
        print(sizes, flush=True)

    def durability(self):
        # A tiny raw block. "North" can become "Oorth" without breaking decoding.
        tiny = self.path / "north.pgn"
        tiny.write_bytes(b'[White "North"]\n\n1. e4 *\n')
        db = self.path / "tiny.zobrist"
        trace = self.path / "syscalls"
        trace.touch()

        def traced(op, target, source, inject=None):
            before = set(target.parent.iterdir())
            cmd = ["strace", "-qq", "-yy", "-s", "512", "-o", trace,
                   "-e", "trace=pwrite64,fdatasync,fsync,link,linkat,rename,renameat,renameat2,write"]
            if inject:
                cmd.extend(["-xx", "-e", "inject=" + inject])
            run = sp.run([*cmd, self.probe, op, target, source], capture_output=True)
            calls = trace.read_text()
            if inject and "SIGKILL" in inject:
                require(run.returncode == -9 and "killed by SIGKILL" in calls, "missed process stop")
                compare(run.stdout, b"", "acknowledged before stop")
            elif inject:
                require("INJECTED" in calls, f"syscall missed: {inject}")
                compare(run.stdout, b"", f"reported save after {inject}")
                require(run.returncode == 101 and b"panicked at" in run.stderr, "unexpected injection result")
            else:
                require(run.returncode == 0, f"trace {op}: {run.stderr}")
                compare(run.stdout, b"saved\n", op)
                publication(target, before)
            return calls

        def order(calls, *patterns):
            for pattern in patterns:
                match = re.search(pattern, calls, re.M)
                if not match:
                    raise Difference(f"missing or out-of-order syscall {pattern}")
                calls = calls[match.end():]

        created = traced("create", db, tiny)
        check_publication(created, db)
        self.verify("tiny", db, tiny.read_bytes(), 1, False)
        data = db.read_bytes()
        state = struct.unpack_from("<Q", data, 12)[0]
        block = struct.unpack_from("<Q", data, state + 68)[0]
        require(data[block:block+2] == b"\0\0", "tiny block is not raw")
        old = invoke([self.probe, "dump", db], stdout=sp.PIPE)
        games = invoke([self.probe, "export", db], stdout=sp.PIPE)
        copy = self.path / "copy.zobrist"

        def changed_place(offset, name):
            # The other place still names the state. The games stay, and the whole check reports it.
            bad = bytearray(data)
            bad[offset] ^= 1
            copy.write_bytes(bad)
            compare(invoke([self.probe, "verify-only", copy], stdout=sp.PIPE),
                    b"damaged\n", f"verify changed {name}")
            compare(invoke([self.probe, "export", copy], stdout=sp.PIPE), games,
                    f"games behind a changed {name}")
            self.faults += 1

        for offset in (data.index(b"North", block, state), state + 36, 24):
            if offset == 24 and self.copies:
                changed_place(offset, "header")
                continue
            bad = bytearray(data)
            bad[offset] ^= 1
            copy.write_bytes(bad)
            if block <= offset < state:
                compare(invoke([self.probe, "verify-only", copy], stdout=sp.PIPE),
                        b"damaged\n", "verify last block")
            compare(invoke([self.probe, "damaged", copy], stdout=sp.PIPE), b"damaged\n", "bad checksum")
            self.faults += 1
        if self.copies:
            changed_place(len(data) - 17, "earlier recovery record")
            changed_place(len(data) - 1, "recovery record")

        copy.write_bytes(data)
        append = HERE / "append.pgn"
        calls = traced("append", copy, append)
        sync = r"^f(?:data)?sync\(.*?/copy.zobrist>\) += 0"
        header = r"^pwrite64\(.*?/copy.zobrist>.*?, 16, 12\) += 16"
        added = rf"^pwrite64\(.*?/copy.zobrist>.*?, {len(data)}\) += [1-9]"
        order(calls, added, sync, header, sync, r'^write\(1.*"saved')
        # No later state or segment write may slip between that sync and
        # publication, even if an earlier sync covered some of the data.
        before_header = re.split(header, calls, flags=re.M)[-2]
        writes_before = list(re.finditer(r"^pwrite64\(.*?/copy.zobrist>", before_header, re.M))
        order(before_header[writes_before[-1].end():], sync)
        # A save may write the earlier header again, but the disk needs it before the new games.
        earlier = re.split(added, calls, maxsplit=1, flags=re.M)[0]
        if re.search(header, earlier, re.M):
            order(earlier, header, sync)
        new = invoke([self.probe, "dump", copy], stdout=sp.PIPE)
        require(new.startswith(old) and new != old, "append control")
        self.verify("synced", copy, tiny.read_bytes() + b"\n" + append.read_bytes(), 2, False)
        if self.copies:
            saved = copy.read_bytes()
            compare(saved[-32:], data[12:28] + saved[12:28], "recovery records")
            torn = self.path / "torn.zobrist"
            torn.write_bytes(saved[:12] + data[12:20] + saved[20:])
            compare(invoke([self.probe, "dump", torn], stdout=sp.PIPE), new, "torn header recovery")
            self.faults += 1
        copy = self.path / "interrupted.zobrist"
        # Only the last sync follows the header that names the new games.
        writes, syncs = (len(re.findall(rf"^{name}\(", calls, re.M))
                         for name in ("pwrite64", "fdatasync"))
        require(writes >= 2 and syncs >= 2, "too few writes or syncs in a save")
        for fault, steps, expected in (
                ("pwrite64:error=ENOSPC", range(1, writes + 1), old),
                ("fdatasync:error=EIO", range(1, syncs), old),
                ("fdatasync:error=EIO", [syncs], new),
                ("fdatasync:signal=SIGKILL", range(1, syncs), old),
                ("fdatasync:signal=SIGKILL", [syncs], new)):
            for step in steps:
                copy.write_bytes(data)
                failed = traced("append", copy, append, f"{fault}:when={step}")
                compare(invoke([self.probe, "dump", copy], stdout=sp.PIPE), expected, f"{fault}, call {step}")
                self.faults += 1
                if fault.startswith("pwrite64") and step == writes:
                    # The device may commit the header even when it reports
                    # failure. Reapply the exact bytes from this failed save.
                    match = re.search(r'pwrite64\(.*?, "((?:\\x[0-9a-f]{2}){16})", 16, 12\) += -1 ENOSPC', failed)
                    require(match, "last failed write was not the header")
                    with copy.open("r+b") as output:
                        output.seek(12)
                        output.write(bytes.fromhex(match[1].replace("\\x", "")))
                    compare(invoke([self.probe, "dump", copy], stdout=sp.PIPE), new,
                            "header reached disk despite write error")
                    self.faults += 1
        # A partial append left behind without publication.
        copy.write_bytes(data + b"unfinished append")
        compare(invoke([self.probe, "dump", copy], stdout=sp.PIPE), old, "interrupted append")
        self.faults += 1
        self.io_faults = 5 + writes + 2 * syncs + 3 * int(self.copies)
        require(self.faults == self.io_faults, "missing fault control")


def compatibility(current, baseline, files):
    # Keep both archives and build directories disjoint. A shared Cargo
    # target can reuse a different revision's artifacts after git archive.
    directory = current.path / "baseline"
    directory.mkdir()
    root = directory / "source"
    probe, _ = build(root, directory, baseline, snapshot(baseline, root, own_probe=True), release=True)
    other = Trial(directory, probe, current.oracle)
    other.samples(files)
    other.legacy(root)
    if other.copies:
        compare(current.copies, True, "candidate dropped header recovery")
    for label in sorted(other.plans):
        other.search(label, verbose=False)
    require(len(other.finished) == 15 and other.finished <= current.finished,
            "missing compatibility fixtures")
    for writer, reader in [(current, other), (other, current)]:
        for label in sorted(other.finished):
            db = writer.path / f"{label}.zobrist"
            for command in ["dump", "history"]:
                own = invoke([writer.probe, command, db], stdout=sp.PIPE)
                foreign = invoke([reader.probe, command, db], stdout=sp.PIPE)
                compare(foreign, own, f"{label} cross-read {command}")
            plan = (writer.path / f"{label}.plan").read_bytes()
            questions = b"".join(row.split(b"\t", 1)[0] + b"\n" for row in plan.splitlines())
            require(questions, "empty compatibility search")
            answer = invoke([reader.probe, "search", db], input=questions, stdout=sp.PIPE)
            compare(answer, plan, f"{label} cross-read search")
    print("both revisions read games, indexes, IDs, history and searches on 15 files each way",
          flush=True)


def guards(work, rev, run):
    missing = work / "absent"
    changed = work / "original-changed"
    changed.write_bytes(b"edited")
    for title, reason, operation in [
        ("missing input", FileNotFoundError, lambda: input_file(missing, "")),
        ("changed input", RuntimeError, lambda: input_file(changed, CORPUS["broadcast_2024-03"])),
        ("same commit", RuntimeError, lambda: different(rev, rev)),
        ("same program", RuntimeError, lambda: Trial(work, run.probe, run.probe)),
        ("wrong build", RuntimeError, lambda: identity(run.probe, "wrong")),
        ("missing program", FileNotFoundError, lambda: invoke([missing, "identity"])),
        ("missing database", Difference, lambda: invoke([run.probe, "dump", missing], stdout=sp.PIPE)),
        ("no job", RuntimeError, lambda: complete(Trial(work, run.probe, run.oracle))),
    ]:
        try:
            operation()
        except reason:
            print("guard", title, "rejected", sep="\t")
            run.faults += 1
        else:
            raise RuntimeError(f"false pass: {title}")


def complete(t):
    require(t.games == 104177 and t.positions == 1172 and t.searches == 1854 and
            len(t.finished) == 48 and t.named == 200 and not t.plans and t.faults == t.io_faults + 3
            and t.traced == {"replace", "backup", "upgrade"}, "incomplete gate")


DAMAGE = """
every_single_byte_change_and_every_truncation_is_noticed
a_changed_byte_after_games_were_added_never_changes_a_game
a_changed_byte_far_inside_a_large_part_is_noticed
a_changed_byte_of_an_index_is_reported_wherever_it_lies
damage_never_changes_an_answer
damage_never_joins_other_games_of_two_collections
damage_and_stopped_searches_never_change_an_order
a_damaged_file_of_version_2_stays_as_it_is
a_damaged_or_unknown_file_stays_as_it_is
""".split()


def damage_tests(root, env):
    cmd = ["cargo", "test", "--offline", "--locked", "--release", "--no-fail-fast",
           "--test", "database", "--test", "position_index", "--test", "upgrade",
           "--test", "position_order", "--", "--exact", *DAMAGE, "--test-threads=3"]
    result = sp.run(cmd, cwd=root, env=env, stdout=sp.PIPE, stderr=sp.STDOUT, text=True)
    passed = re.findall(r"^test (\w+) \.\.\. ok$", result.stdout, re.M)
    require(result.returncode == 0 and Counter(passed) == Counter(DAMAGE),
            "failed or incomplete damage tests: " + result.stdout[-2000:])
    print(f"{len(DAMAGE)} library damage tests passed", flush=True)


def generated_checks(run, seeds, totals, pool):
    import surface
    import generated
    import questions
    import sizes

    def part(test, *args):
        path = run.path / "generated" / "-".join(map(str, (test.__name__, *args)))
        path.mkdir()
        trial = Trial(path, run.probe, run.oracle)
        try:
            test(trial, *args)
        except (Difference, RuntimeError) as error:
            raise type(error)(f"{path.name}: {error}") from error
        require(not trial.plans and trial.games and trial.searches, f"short {test.__name__} run")
        print(f"{path.name} checked {trial.games} games and {trial.searches} searches", flush=True)
        return trial

    trials = [pool.submit(part, test) for test in (sizes.counts, sizes.lengths, sizes.segments, sizes.rewrites, sizes.spanning)]
    extras = pool.submit(surface.run, run)
    for seed in seeds:
        print(f"generated checks --seed {seed}", flush=True)
        for test in (generated.trees, questions.questions):
            trials.append(pool.submit(part, test, seed))
    require(len(trials) == 5 + 2 * len(seeds) and seeds, "missing generated checks")
    totals.append(extras.result())
    for result in trials:
        totals.append(result.result())


def run(args, work, totals, rev, baseline):
    import inventory
    if baseline:
        different(rev, baseline)
    root = work / "source"
    sources = snapshot(rev, root, baseline)
    files = corpus(work, args.data)
    oracle = work / "oracle/release/second-checker"
    env = dict(os.environ, TMPDIR=str(work), CARGO_TARGET_DIR=str(work / "oracle"))
    with ThreadPoolExecutor(max_workers=1) as builds:
        independent = builds.submit(sp.run, ["cargo", "build", "--release", "--offline", "--locked"],
                                    cwd=HERE, env=env, check=True)
        probe, env = build(root, work, rev, sources, release=True)
        independent.result()
    inventory.check(root, env)
    run = Trial(work, probe, oracle)
    totals.append(run)
    run.quick(root, files)
    damage_tests(root, env)
    seeds = [args.seed] if args.seed is not None else [int(rev[:8], 16) + i for i in range(5 if args.full else 1)]
    # Publication checks inspect their whole directory. Keep concurrent work
    # below a pre-existing directory, with a private folder for each trial.
    (work / "generated").mkdir()
    with ThreadPoolExecutor(max_workers=3) as pool:
        existing = pool.submit(remaining, run, args, work, rev, baseline, files)
        generated_checks(run, seeds, totals, pool)
        existing.result()


def remaining(run, args, work, rev, baseline, files):
    import edges
    edges.history(run)
    edges.exchanges(run)
    edges.boundaries(run)
    edges.comparisons(run)
    edges.players(run)
    edges.removed_text(run)
    edges.names(run)
    edges.limits(run)
    edges.sorted_pages(run)
    edges.many(run)
    complete(run)
    guards(work, rev, run)
    require(run.faults == run.io_faults + 3 + 8, "incomplete negative controls")
    if baseline:
        compatibility(run, baseline, files)
    if args.full:
        edges.large_limits(run)
        run.full(files)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("commit")
    parser.add_argument("--against", help="baseline revision for cross-reading")
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--full", action="store_true")
    parser.add_argument("--seed", type=int, help="repeat just this generated seed, also with --full")
    args = parser.parse_args()
    totals = []
    status = "failed"
    checker = baseline = candidate = "none"
    try:
        checker = checker_revision()
        candidate = resolve(args.commit)
        baseline = resolve(args.against) if args.against else None
        print(f"checker {checker} candidate {candidate} baseline {baseline} damage tests {baseline or candidate}", flush=True)
        args.out.mkdir(exist_ok=True, parents=True)
        with tempfile.TemporaryDirectory(dir=args.out.resolve()) as tmp:
            run(args, Path(tmp), totals, candidate, baseline)
        require(checker_revision() == checker and resolve(args.commit) == candidate, "revision changed")
        if baseline:
            require(resolve(args.against) == baseline, "baseline moved")
        status = "passed" if baseline else "standalone checks passed"
    except (OSError, ValueError, RuntimeError, Difference, sp.CalledProcessError) as error:
        print(error, file=sys.stderr, flush=True)
    finally:
        counts = " ".join(f"{sum(getattr(t, k) for t in totals)} {k}" for k in
                          ("games", "positions", "searches", "faults"))
        print(f"checker {checker} candidate {candidate} baseline {baseline}", counts, status)
    return int(status == "failed")


if __name__ == "__main__":
    # edges.py imports the same exception and trial types.
    sys.modules["check"] = sys.modules[__name__]
    sys.exit(main())

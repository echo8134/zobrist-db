"""Reproducible game trees and the independent source records used by generated checks."""
from collections import Counter
from pathlib import Path
import random
import re
import subprocess as sp
import tempfile

import legacy
from check import Difference, Trial, compare, invoke, require


class Game:
    def __init__(self, pgn, tokens, final, result):
        self.pgn, self.tokens, self.result = pgn, tokens, result
        self.tags = {t[1]: t[2] for t in tokens if t[0] == "tag"}
        self.tokens = [t for t in tokens if t[0] != "tag"]
        self.line, self.words = [], []
        self.depth = self.siblings = depth = 0
        children = Counter()
        for op, *args in self.tokens:
            if op == "move":
                children[depth] = 0
                if not depth:
                    self.line.append((args[2], args[3]))
                    self.words.append(args[0])
            if op == "(":
                children[depth] += 1
                self.siblings = max(self.siblings, children[depth])
                depth += 1
                self.depth = max(self.depth, depth)
            if op == ")":
                depth -= 1
        self.line.append((final, None))


def read(t, records):
    source = t.path / "generated.pgn"
    source.write_bytes(b"".join(records))
    # A bad generator is a harness failure and must never kill a mutant.
    output = sp.check_output([t.oracle, source, str(len(records)), "facts"])
    games, tokens = [], []
    for line in output.decode().splitlines():
        fields = line.split("\t")
        if fields[0] == "end":
            games.append(Game(records[len(games)], tokens, *fields[1:]))
            tokens = []
        else:
            tokens.append(fields)
    require(not tokens and len(games) == len(records), "short source replay")
    return games


def coverage(counts, minimum):
    missing = {key: counts[key] for key, n in minimum.items() if counts[key] < n}
    require(not missing, f"insufficient coverage {missing}")
    print(" ".join(f"{key}={counts[key]}" for key in sorted(counts)), flush=True)


def smaller(items, fails):
    """Remove chunks, then individual examples, while the discrepancy reproduces."""
    step = (len(items) + 1) // 2
    while step:
        i = 0
        while i < len(items):
            less = items[:i] + items[i+step:]
            if less and fails(less):
                items = less
            else:
                i += step
        step //= 2
    return items


def reproduces(t, cases, replay):
    with tempfile.TemporaryDirectory(dir=t.path) as work:
        try:
            replay(Trial(Path(work), t.probe, t.oracle), cases)
        except Difference:
            return True
    return False


def isolate(t, cases, replay):
    return smaller(cases, lambda subset: reproduces(t, subset, replay))


def tree_games(t, rng):
    n = 16
    moves = sp.check_output([t.oracle, "trees", str(n)], input=rng.randbytes(65536))
    lines = moves.decode().splitlines()
    require(len(lines) == n, "missing generated trees")
    # Include nonstandard starts, promotions, castles and null moves in the old encodings.
    specials = [
        ("8/P6k/8/8/8/8/8/4K3 w - - 0 7", "a8=N (a8=B Kh6) (a8=R Kh6) (a8=Q Kh6)"),
        ("4k3/8/8/8/8/8/8/R3K2R w KQ - 13 40", "O-O (O-O-O Kf7) (Rh2 --)"),
    ]
    records = []
    for i, moves in enumerate(lines + [s[1] for s in specials]):
        result = rng.choice(["*", "1-0", "0-1", "1/2-1/2"])
        tags = f'[Event "Tree {i}"]\n[White "Åsa"]\n[Black "Pat"]\n[Result "{result}"]\n'
        if i >= n:
            tags += f'[SetUp "1"]\n[FEN "{specials[i-n][0]}"]\n'
        records.append(f"{tags}\n{moves} {result}\n\n".encode())
    return read(t, records)


def tree_roundtrip(t, games):
    data = b"".join(g.pgn for g in games)
    count = len(games)
    source = t.path / "trees.pgn"
    source.write_bytes(data)
    db = t.path / "trees.zobrist"
    report = invoke([t.probe, "import", db, source], stdout=sp.PIPE)
    stats = Counter(token[0] for g in games for token in g.tokens)
    plies = sum(len(g.line) - 1 for g in games)
    compare(report, f"{count} {plies} {stats['(']} {stats['note']} 0\n".encode(), "tree import")

    def verify(name, path, expected, n):
        exported = t.path / f"{name}.export.pgn"
        output = invoke([t.probe, "export-file", path, exported], stdout=sp.PIPE)
        compare(output, f"{n} 0\n".encode(), "tree export")
        history = t.verify(name, path, expected, n, False, exported=exported)
        t.search(name, verbose=False)
        return history

    verify("imported", db, data, count)
    target = t.path / "copy.zobrist"
    extra = b'[Event "Extra"]\n\n1. c4 *\n\n'
    source.write_bytes(extra)
    t.save("create", target, source)
    for added, skipped in [(count, 0), (0, count)]:
        output = invoke([t.probe, "copy", target, db], stdout=sp.PIPE)
        compare(output, f"{added} {skipped} 0\n".encode(), "tree copy")
    verify("copied", target, extra + data, count + 1)
    # Shift every tree one slot towards the beginning, retaining the final
    # game as an untouched neighbour. Check each state before the next edit.
    for i, game in enumerate(games, 1):
        source.write_bytes(game.pgn)
        t.save("replace", target, source, str(i))
        shifted = games[:i] + games[i-1:]
        verify(f"replace-{i}", target, b"".join(g.pgn for g in shifted), count + 1)
    for version in range(1, 6):
        path = t.path / f"v{version}.zobrist"
        old = legacy.trees(version, games)
        path.write_bytes(old)
        require(int.from_bytes(old[8:12], "little") == version, "wrong old layout")
        t.save("upgrade", path)
        key, saves = verify(f"v{version}", path, data, count)
        if version == 5:
            compare((key, [s.rsplit(":", 1)[0] for s in saves[1:]]), legacy.saves(old), "tree history")


def shrink_tree(t, game):
    # The generator uses brace comments without nested braces. Removing a
    # whole variation always leaves the parent moves legal.
    for pattern in (rb"\{[^}]*\}", rb"\$[0-9]+"):
        candidate = read(t, [re.sub(pattern, b"", game.pgn)])[0]
        if reproduces(t, [candidate], tree_roundtrip):
            game = candidate
    while True:
        stack = []
        for i, byte in enumerate(game.pgn):
            if byte == ord("("):
                stack.append(i)
            elif byte == ord(")"):
                start = stack.pop()
                candidate = read(t, [game.pgn[:start] + game.pgn[i+1:]])[0]
                if reproduces(t, [candidate], tree_roundtrip):
                    game = candidate
                    break
        else:
            return game


def trees(t, seed):
    games = tree_games(t, random.Random(seed))
    try:
        tree_roundtrip(t, games)
    except Difference as error:
        reduced = isolate(t, games, tree_roundtrip)
        if len(reduced) == 1:
            reduced = [shrink_tree(t, reduced[0])]
        raise Difference(f"{error}\nseed {seed}, reduced trees:\n" +
                         b"".join(g.pgn for g in reduced).decode()) from error
    counts = Counter(token[0] for g in games for token in g.tokens)
    counts["trees"] = sum(g.depth >= 2 and g.siblings >= 2 for g in games)
    counts.update({name: len(games) for name in t.finished if not name.startswith("replace-")})
    counts["replaced"] = sum(name.startswith("replace-") for name in t.finished)
    coverage(counts, {"trees": 15, "nag": 500, "note": 1000, "(": 80,
                      **dict.fromkeys("imported copied replaced v1 v2 v3 v4 v5".split(), 18)})

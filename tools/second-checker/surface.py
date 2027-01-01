"""Small, deterministic examples with answers specified independently of the probe."""
from collections import Counter
import subprocess as sp

from check import Difference, compare, invoke, require
from generated import coverage


def observe(t, *args, data=None):
    return invoke([t.probe, *args], input=data, stdout=sp.PIPE).decode()


def games(t, name, actual, expected):
    """Compare every tag, move, symbol, comment and branch, including extra games."""
    source = t.path / "expected.pgn"
    source.write_text("\n\n".join(expected) + "\n")
    dump = t.path / "observed.dump"
    dump.write_text(actual)
    require(expected, f"empty {name}")
    try:
        invoke([t.oracle, source, str(len(expected)), "api", dump])
    except Difference as error:
        raise Difference(f"{name} {expected[:2]}: {error}") from error
    t.games += len(expected)


def edits():
    base = "1. e4 e5 *"
    line = "1. e4 e5 2. Nf3 *"
    yield "play", base, "00", "", line, "000"
    yield "add", base, "0", "c7c5 g1f3", "1. e4 e5 (1... c5 2. Nf3) *", "0"
    yield "follow", base, "", "e2e4 e7e5 g1f3", line, "000"
    yield "insert", base, "0", '[Event "Cup"]\n\n1. e4 c5 2. Nf3 *', "1. e4 e5 (1... c5 2. Nf3 {Cup}) *", "0"
    yield "notes", "1. e4 $1 {old} e5 *", "00", "1. e4 $2 $14 {new} e5 (1... e6) *", "1. e4 $1 $14 {old} {new} e5 (1... e6) *", "00"
    cite = '[White "A"]\n[Black "B"]\n[Date "2024.??.??"]\n\n1. d4 1-0'
    yield "cite", base, "0", cite, "1. e4 {A – B, 2024, 1-0} e5 *", "0"
    fen = '[SetUp "1"]\n[FEN "4k3/8/8/8/8/8/8/R3K3 b Q - 12 70"]\n\n*'
    yield "start", '[Result "1-0"]\n\n1. e4 {old} 1-0', "0", fen, '[Result "*"]\n'+fen, ""
    yield "comment", "1. e4 {old [%csl Ge4]} e5 *", "0", "new", "1. e4 {new [%csl Ge4]} e5 *", "0"
    yield "after", base, "0", "last", "1. e4 e5 {last} *", "0"
    yield "before", base, "0", "first", "1. e4 {[%zobrist before] first} e5 *", "0"
    yield "one", "1. e4 e5 {a} {b} {c} *", "", "B", "1. e4 e5 {a} {B} {c} *", ""
    timed = "1. e4 e5 {[%clk 1:31:02.30]} {[%emt 0:00:04.5]} *"
    yield "time", base, "0", "", timed, "0"
    yield "clear", timed, "", "", base, ""
    yield "novelty", base, "0", "new", "1. e4 e5 $146 {new} *", "0"
    judged = "1. e4 e5 $4 (1... c5 {[%eval -0.38]} 2. Nf3) *"
    yield "mistake", base, "00", "", judged, "00"
    yield "retract", base, "00", "", judged, "00"
    yield "group", base, "0", "A", '[White "A"]\n[Result "1/2-1/2"]\n\n1. e4 e5 1/2-1/2', "0"
    yield "eval", line, "0", "", "1. e4 {[%eval 1.23]} e5 2. Nf3 {[%eval #-3]} *", "0"
    yield "shapes", "1. e4 {see [%cal Gd2d4]} *", "0", "", "1. e4 {see [%csl Yd4] [%cal Be2e4]} *", "0"
    for j, tag in enumerate("Event Site Date Round White Black".split()):
        text = "2021.??.??" if j == 2 else "Name"
        yield "tag", base, "0", f"{j} {text}", f'[{tag} "{text}"]\n\n{base}', "0"
    yield "tag", '[Black "remove"]\n\n'+base, "", "5 ", base, ""
    yield "result", base, "00", "", '[Result "0-1"]\n\n1. e4 e5 0-1', "00"
    for i in range(1, 7):
        yield "move", "1. e4 $14 $146 *", "0", str(i), f"1. e4 ${i} $14 $146 *", "0"
    for i in [10, *range(13, 20)]:
        yield "position", "1. e4 $6 $146 *", "0", str(i), f"1. e4 $6 ${i} $146 *", "0"
    yield "move-at", "1. e4 e5 $1 $14 *", "", "", "1. e4 e5 $14 *", ""
    yield "position-at", "1. e4 e5 $1 $14 *", "0", "", "1. e4 e5 $1 *", "0"
    branches = "1. e4 e5 (1... c5 {a} 2. Nf3) (1... e6 2. d4) 2. Bc4 *"
    promoted = "1. e4 c5 {a} (1... e5 2. Bc4) (1... e6 2. d4) 2. Nf3 *"
    deleted = "1. e4 e5 (1... e6 2. d4) 2. Bc4 *"
    yield "promote", branches, "010", "", promoted, "000"
    yield "promote-at", branches, "000", "01", promoted, "010"
    yield "delete", branches, "010", "", deleted, "0"
    yield "delete-at", branches, "020", "01", deleted, "010"
    yield "truncate", branches, "01", "", branches.replace(" 2. Nf3", ""), "01"
    yield "truncate-at", branches, "010", "0", "1. e4 *", "0"


def editing(t):
    tried = Counter()
    for cmd, before, start, arg, after, end in edits():
        label = f"{cmd} {arg}"
        lines = observe(t, "edit", before, start, cmd, arg).splitlines(keepends=True)
        headers = [l.strip() for l in lines if l.startswith(("@", "origin ", "citation "))]
        initial = 71
        if cmd == "retract":
            before, after = after, before
            initial += 1
        expected = []
        for n, cursor in enumerate([start, end, start, end]):
            undo = (cmd == "retract" or n % 2 == 1)
            flags = [undo, n == 2, any(c != '0' for c in cursor)]
            expected.append(f"@{initial+n} " + " ".join(str(b).lower() for b in flags)
                            + f" {list(map(int, cursor))} {len(cursor)}")
            if n == 0 and cmd in ("insert", "cite"):
                expected.append("origin [0]" if cmd == "insert" else "citation A – B, 2024, 1-0")
        compare(headers, expected, label)
        dump = "".join(l for l in lines if not l.startswith(("@", "origin ", "citation ")))
        games(t, label, dump, [before, after, before, after, after])
        tried[cmd] += 1
    minimum = dict.fromkeys("play add follow insert notes cite start comment after before one time clear novelty mistake retract group eval shapes tag result move move-at position position-at promote promote-at delete delete-at truncate truncate-at".split(), 1)
    coverage(tried, minimum | {"tag": 7, "move": 6, "position": 8})

    source = "1. e4 e5 (1... c5 {Sicilian} 2. Nf3) 2. Bc4 *"
    lines = observe(t, "navigate", source).splitlines(keepends=True)
    metadata = ("walk ", "board ", "comment ", "@")
    compare([line.strip() for line in lines if line.startswith(metadata)], [
        "walk [0] 1. e4 e4 1 0", "walk [0, 0] 1... e5 e5 2 1",
        "walk [0, 1] 1... c5 c5 2 0", "walk [0, 1, 0] 2. Nf3 f3 2 0",
        "walk [0, 0, 0] 2. Bc4 c4 2 0",
        "board rnbqkbnr/pp1ppppp/8/2p5/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 1 2",
        "comment Sicilian", "@3 true true true [0, 1] 2", "@8 true false true [0, 1] 2",
    ], "editor navigation, rollback and branching history")
    games(t, "editor history", "".join(l for l in lines if not l.startswith(metadata)),
          ["1. e4 c5 *", '[Event "old"]\n\n'+source, '[Event "old"]\n[White "different"]\n\n'+source])


def run(parent):
    from check import Trial
    path = parent.path / "generated" / "surface"
    path.mkdir()
    t = Trial(path, parent.probe, parent.oracle)
    editing(t)
    require(not t.plans and t.games >= 248, "short public API checks")
    return t

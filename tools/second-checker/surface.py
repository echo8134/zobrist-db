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


def files(t):
    folder = t.path / "file"
    folder.mkdir()
    target = folder / "collection.pgn"
    link = folder / "alias.pgn"
    link.symlink_to(target.name)
    records = [f'[Event "Round {n}"]\n\n1. {["e4 e5", "d4 d5", "Nf3 c5"][n%3]} {{note {n}}} 1-0'
               for n in range(32)]
    sources = []
    for i, record in enumerate(records):
        source = folder / f"{i}.pgn"
        source.write_text(record)
        sources.append(source)
    history = []
    tried = Counter()
    held = []

    def encoded(records):
        return ("\n\n".join(records) + "\n").encode()

    def step(op, expected, *args, output="", saved=True):
        when = 1000 + len(history)*17
        path = link if held and len(history) % 2 else target
        result = observe(t, "file", path, str(when), op, *args)
        compare(result, output, f"{op} report")
        if held and saved:
            history.append((when, held.copy()))
        held[:] = expected
        raw = "\n\n".join(held) + "\n"
        compare(target.read_bytes(), raw.encode(), f"PGN after {op}")
        compare(link.is_symlink(), True, f"symlink after {op}")
        earlier = observe(t, "file", link, "0", "inspect").splitlines()
        compare(earlier, [str(target), *(f"{i} {when} {len(encoded(content))}"
                for i, (when, content) in reversed(list(enumerate(history, 1))[-20:]))], "PGN history")
        dump, separator, export = observe(t, "file", target, "0", "read").partition("!")
        n = len(held)
        compare(separator + export, f"!{raw}@{n} {2*n} 0 {n} {n} 0 None\n", f"PGN export after {op}")
        games(t, op, dump, [r for r in held for _ in range(2)])
        tried[op] += 1

    step("save", records[:1], sources[0], output="saved 1\n")
    step("several", records[:3], *sources[1:3], output="saved 2\n")
    step("batch", records[:5], *records[3:5], output="saved 2\n")
    step("replace", [records[0], records[5], *held[2:]], "2", sources[5], sources[1])
    step("stale", held, "2", sources[4], sources[1], output="GameChanged\n", saved=False)
    step("cancel", held, sources[6], output="cancelled\n", saved=False)
    for n in (3, 1, 3):
        step("delete", held[:n-1]+held[n:], str(n), output=f"{target}\n")
    step("restore", records[:3], "2")
    step("restore", [records[5], records[3]], "7")
    for n in range(6, 32):
        step("replace", [records[n], held[1]], "1", sources[n], sources[n-1])
    oldest = len(history) - 19
    step("restore", history[oldest-1][1], str(oldest))
    coverage(tried, {"save":1, "several":1, "batch":1, "replace":27, "delete":3, "restore":3, "cancel":1, "stale":1})


def downloads(t):
    def item(n, **tags):
        return "\n".join(f'[{k} "{v}"]' for k,v in tags.items())+f"\n\n1. e4 e5 {{game {n}}} 0-1"

    target = t.path / "keys.zobrist"
    held = []
    tried = Counter()
    def batch(kind, keys, records, accepted=None):
        previous = target.read_bytes() if target.exists() else None
        lines = observe(t, "keys", target, kind, *records).splitlines(keepends=True)
        compare(lines[:len(keys)], [f"key {key}\n" for key in keys], f"{kind} keys")
        result = "InvalidData" if accepted is None else f"{len(accepted)} {len(keys)-len(accepted)} 0"
        compare(lines[-1], f"@{result}\n", f"{kind} counts")
        observed = "".join(lines[len(keys):-1])
        if not accepted:
            compare(observed, "", "no publication")
            compare(target.read_bytes(), previous, "unchanged after refused or duplicate download")
        else:
            held.extend(records[index] for index in accepted)
            games(t, kind, observed, held)
            label = f"download-{len(held)}"
            t.verify(label, target, ("\n\n".join(held)+"\n").encode(), len(held), False)
            t.search(label, verbose=False)
        tried[kind] += len(keys)

    a = item(1, Event="bad", Site="web/also", Link="id/AbC", Round="4")
    b = item(2, Link="id/abc", Round="5")
    c = item(3, Site="web/abc", Round="6")
    d = item(4, Event="also", Round="7")
    e = item(5, Event="other", Site="web/next", Round="8")
    batch("primary", ["abc","abc"], [a,b], [0])
    batch("fallback", ["abc","also","next","also"], [c,d,e,item(6,Link="id/ALSO")], [1,2])
    batch("fallback", ["other","abc","next"], [item(7,Event="other"),b,e], [0])
    batch("fallback", ["also","next","abc"], [d,e,c], [])
    batch("exact", ["4","5","6","7","8"], [a,b,c,d,e], [1,2])
    batch("fallback", ["fresh","-"], [item(8,Event="fresh"),item(9,Link="invalid", Site="web/abc")])
    batch("primary", ["-"], [d])
    batch("none", ["-"], [a])
    coverage(tried, {"primary":3, "fallback":12, "exact":5, "none":1})


def recovery(t):
    from edges import create
    initial = '[Event "Before"]\n\n1. d4 Nf6 *'
    second = '[Event "Between"]\n\n1. e4 e5 (1... c5) 1-0'
    third = '[Event "After"]\n\n1. c4 {kept} e6 0-1'
    db, src = create(t, "before", initial.encode(), 1)
    t.search("before", verbose=False)
    original = db.read_bytes()
    src.write_text(second)
    t.save("append", db, src)
    committed = db.read_bytes()
    t.verify("between", db, (initial+"\n\n"+second).encode(), 2, False)
    require(t.copies and len(committed) > len(original)+32, "missing recovery fixture")
    # Keep a partial segment, a completed but unpublished write and torn
    # state pointers. A second save must preserve precisely the chosen state.
    cases = {"partial": (original + committed[len(original):len(original)+19], [initial]),
             "unpublished": (original + committed[len(original):], [initial])}
    for split in (20, 24):
        cases[f"torn-{split}"] = (original[:split]+committed[split:], [initial, second])
    src.write_text(third)
    for name, (raw, held) in cases.items():
        target = t.path / f"{name}.zobrist"
        target.write_bytes(raw)
        info = target.stat()
        observed = observe(t, "resume", target, src).splitlines(keepends=True)
        compare(observed[:2], [f"[{info.st_dev}, {info.st_ino}]\n", f"{len(held)+1} true false\n"], name)
        games(t, name, "".join(observed[2:]), held + held[1:] + [third])
        expected = ("\n\n".join(held + [third])+"\n").encode()
        _, saves = t.verify(name, target, expected, len(held)+1, False)
        compare(len(saves), len(held)+1, f"save history {name}")
    require(len(cases) == 4, "short recovery checks")
    for label in ("between",*cases):
        t.search(label, verbose=False)


def imports(t):
    from zipfile import ZipFile
    from zlib import crc32
    a=b'[Event "First"]\n\n1. c4 e5 1-0\n\n'
    b=b'[Event "Second"]\n\n1. e4 c5 0-1\n\n'
    source=t.path/"task.pgn"
    source.write_bytes(a+b)
    archive=t.path/"task.zip"
    with ZipFile(archive,"w") as out:
        out.writestr("a.pgn",a)
        out.writestr("note.txt","not a game")
        out.writestr("second/b.pgn",b)
    packed=t.path/"task.pgn.zst"
    packed.write_bytes(b"".join(sp.check_output(["zstd","-qc"],input=data) for data in (a,b)))
    paths=[]
    for kind,src,args,raw,n in [
        ("text",source,[],a+b,2),
        ("export",source,[],a+b,2),
        ("zip",archive,["second/b.pgn",str(crc32(b))],b,1),
        ("zstd",packed,[],a+b,2),
    ]:
        label=f"task-{kind}"
        db=t.path/f"{label}.zobrist"
        output=observe(t,"import-task",db,kind,src,*args)
        expected = f"a.pgn {crc32(a)}\nsecond/b.pgn {crc32(b)}\n" if kind=="zip" else ""
        if kind!="text":
            expected+="diagnostics false\n"
        compare(output,expected+f"true {n} {2*n} 0 ({n}, 0, None)\n",label)
        t.verify(label,db,raw,n,False)
        paths.append(db)
    require(len(paths)==4,"short import checks")
    copy=t.path/"composed.zobrist"
    compare(observe(t,"import-task",copy,"compose",*paths),"7\n","composed size")
    t.verify("composed",copy,(a+b)*2+b+a+b,7,False)
    cancelled=t.path/"cancelled.zobrist"
    observe(t,"import-task",cancelled,"cancel",source)
    compare(cancelled.exists(),False,"cancelled publication")
    published=t.path/"new.pgn"
    observe(t,"import-task",published,"publish",source,archive)
    compare(published.read_bytes(),a+b,"no clobber")
    for label in list(t.plans):
        t.search(label,verbose=False)
    print("imports=4 composed=7 cancellation=1 publication=1",flush=True)


def run(parent):
    from check import Trial
    import notation
    from studies import studies
    from sequences import sequences
    path = parent.path / "generated" / "surface"
    path.mkdir()
    t = Trial(path, parent.probe, parent.oracle)
    for check, minimum in [(editing,248),(files,184),(recovery,25),(imports,14),(downloads,28),
                           (notation.notation,92),(notation.comments,5),(notation.rules,0),
                           (studies,16),(sequences,1266)]:
        before = t.games
        check(t)
        require(not t.plans and t.games-before >= minimum, f"short {check.__name__} checks")
        print(f"{check.__name__} compared {t.games-before} games",flush=True)
    require(t.searches >= 174+43+376,"short public API searches")
    return t

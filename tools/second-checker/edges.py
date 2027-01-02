"""Known-answer fixtures for large ordinal, page, and parser boundaries."""
import re
import struct
import subprocess as sp

from check import Difference, compare, invoke, require


def create(t, name, data, count):
    src = t.path / "original.pgn"
    src.write_bytes(data)
    db = t.path / f"{name}.zobrist"
    t.save("create", db, src)
    t.verify(name, db, data, count, count >= 128)
    return db, src


def names(t):
    # Distinct contents prevent one save from standing in for another. Use
    # sibling targets for the database and PGN publication paths.
    directory = t.path / "saves"
    directory.mkdir()
    source = t.path / "to-save.pgn"
    for i in range(1, 201):
        line = "1. e4 *"
        if i == 1:
            line = ("1. e4 {[%zobrist literal] [%zobrist before] text} "
                    "(1. d4 {D} {[%zobrist before] Reply?} 1... d5) *")
        data = f'[Event "Save {i}"]\n\n{line}\n'.encode()
        source.write_bytes(data)
        db = directory / f"save-{i}.zobrist"
        t.save("create", db, source)
        t.verify(db.stem, db, data, 1, False, named=True)
        pgn = directory / f"save-{i}.pgn"
        t.save("pgn", pgn, source)
        compare(pgn.read_bytes(), data, pgn.name)
        t.games += 1
    compare(len(list(directory.iterdir())), 400, "published file count")
    print("verified 200 named databases and 200 named PGNs", flush=True)


def many(t):
    # All games end at the starting position. A unique event makes every wrong
    # lookup visible, including two adjacent games whose numbers straddle 2^16.
    n = 100_000
    data = b"".join(f'[Event "{i}"]\n\n*\n\n'.encode() for i in range(1, n + 1))
    db, source = create(t, "empty", data, n)
    index_reads(t, db, n)
    listed = invoke([t.probe, "listed", source], stdout=sp.PIPE).splitlines()
    compare(len(listed), n, "PGN list size")
    for i, row in enumerate(listed, 1):
        compare(row, f"{i} {i} {i} *".encode(), f"PGN list and selected game {i}")
    before = t.positions
    t.search("empty")
    require(t.positions == before + 2, "skipped starting position")


def index_reads(t, db, count):
    data = db.read_bytes()
    state, length = struct.unpack_from("<QI", data, 12)
    compare(struct.unpack_from("<I", data, state + 48)[0], 1, "index count")
    start, size = struct.unpack_from("<QQ", data, state + length - 16)
    trace = t.path / "index.trace"
    output = invoke(["strace", "-f", "-qq", "-yy", "-s", "16", "-o", trace,
                     "-e", "trace=pread64,write", t.probe, "indexed", db], stdout=sp.PIPE)
    compare(output, f"query\n{count}\n".encode(), "traced position count")
    _, marker, reads = trace.read_text().partition('"query')
    require(marker, "query not traced")
    ranges = [(int(at), int(n)) for at, n in re.findall(
        rf"pread64\(\d+<{re.escape(str(db))}>.*?, (\d+)\) += (\d+)", reads)]
    used = [at for at, n in ranges if n and start <= at and at + n <= start + size]
    # This file's index is much larger than its compressed games. A replay
    # can read every game while touching only a small fraction of the file.
    packed, = struct.unpack_from("<Q", data, state + 68 + 56)
    if not used or sum(n for _, n in ranges) >= packed // 2:
        raise Difference(f"index not serving first page: {len(used)} reads inside the index")
    print(f"index served {len(used)} reads on the starting position", flush=True)
    # Damage the bytes actually read to serve this question.
    broken = t.path / "bad-index.zobrist"
    damaged = bytearray(data)
    observed = sorted({at + delta for at, n in ranges if at in used for delta in (0, n // 2, n - 1)})
    require(len(observed) >= 3, "too few index bytes read")
    for offset in (observed[0], observed[len(observed) // 2], observed[-1]):
        damaged[offset] ^= 1
        broken.write_bytes(damaged)
        compare(invoke([t.probe, "bad-index", broken], stdout=sp.PIPE), b"damaged\n", "index CRC")
        t.faults += 1
        damaged[offset] ^= 1
    broken.unlink()


def limits(t):
    # PGN's supported tag length counts through the closing quote.
    data = []
    errors = []
    for group, limit, text, reason in [
        ("comment", 1 << 21, lambda n: b'1. e4 {' + b"x"*n + b'} *', "CommentTooLong"),
        ("tag", 1 << 17, lambda n: b'[Tag "' + b"x"*(n-7) + b'"]\n\n1. e4 *', "UnreadableTagLine"),
        ("depth", 255, lambda n: b'1. e4 ' + b'(1. d4 '*n + b')'*n + b' *', "VariationTooDeep"),
    ]:
        for delta in (-1, 0, 1):
            game = f'[Event "{group}{delta}"]\n'.encode() + (b"" if group == "tag" else b"\n")
            game += text(limit + delta) + b"\n\n"
            if delta < 1:
                data.append(game)
            else:
                errors.append((game, reason))
    create(t, "limits", b"".join(data), 6)
    for game, reason in errors:
        path = t.path / "too-long.pgn"
        path.write_bytes(game + b'[Event "next"]\n\n1. d4 *\n')
        rows = invoke([t.probe, "rejected", path], stdout=sp.PIPE)
        # read_games keeps only moves parsed before the first error. A
        # rejected tag precedes the move, unlike the long comment and branch.
        moves = 0 if reason == "UnreadableTagLine" else 1
        compare(rows, f"1 Some({reason}) {moves}\n2 None 1\n".encode(), "limit and following game")
    t.search("limits")


def large_limits(t):
    # A quiet move costs one 112-byte node on this 64-bit host. Check the
    # former analysis cutoff and both sides of the actual memory limit.
    path = t.path / "boundary.pgn"
    limit = (1 << 28) // 112
    for n in (49999, 50000, 50001, limit - 1, limit, limit + 1):
        path.write_bytes(b"Nf3 Nf6 Ng1 Ng8 " * (n // 4) + b"Nf3 Nf6 Ng1 "[:4 * (n % 4)] + b"*\n")
        got = invoke([t.probe, "analysis", path], stdout=sp.PIPE)
        want = f"Some({n})\n".encode() if n <= limit else b"None\n"
        compare(got, want, f"{n} plies")

    # A tag costs two three-word Strings plus their bytes on this 64-bit
    # host. Stream one file at a time, keeping each line below 128 KiB.
    for delta in (-1, 0, 1):
        kept = []
        with path.open("wb") as out:
            for i in range(2048):
                name = f"K{i:04}"
                length = (1 << 17) - 48 - len(name) + (delta if i == 2047 else 0)
                out.write(f'[{name} "'.encode() + b"x" * length + b'"]\n')
                if i < 2047 or delta <= 0:
                    kept.append(f"{name} {length}")
            out.write(b"\n*\n")
        reason = "None" if delta <= 0 else "Some(GameTooLong)"
        got = invoke([t.probe, "large", path], stdout=sp.PIPE).decode().splitlines()
        compare(got, [f"1 {reason} 0", *kept], f"game memory budget {delta:+}")
        path.unlink()
    print("verified 256 MiB boundaries for moves and tags on both sides", flush=True)


def row(i):
    return [str(i), ("Ada", "Ben", "Ada", "Kai")[i % 4], "Pat", "*", "2024.??.??",
            f"Round {i}", "C20", "2200", "2222"]


def game(fields, comment):
    keys = "White Black Result Date Event ECO WhiteElo BlackElo".split()
    tags = "".join(f'[{k} "{v}"]\n' for k, v in zip(keys, fields[1:], strict=True))
    return (tags + "\n1. e4" + (" {clue}" if comment else "") + " e5 *\n\n").encode()


def pages(t, db, name, rows):
    if name in ("ties", "reverse"):
        rows = sorted(rows, key=lambda r: r[1], reverse=name == "reverse")
    total = len(rows)
    pages = (total + 99) // 100 + 1
    cmd = [t.probe, "pages", db, name, str(pages)]
    actual = invoke(cmd, stdout=sp.PIPE)
    lines = iter(actual.decode().splitlines())
    for i in range(pages + 1):
        wanted = rows[(i-1)*100:i*100] if i else rows
        compare(next(lines, None), f"page {i} {total} {len(wanted)}", f"{db.stem} {name} total")
        for r in wanted:
            compare(next(lines, None), "\t".join(r), f"{db.stem} {name} page {i}")
        t.searches += 1
    compare(next(lines, None), None, "extra rows")


def sorted_pages(t):
    for count in (101, 220):
        rows = [row(i) for i in range(1, count+1)]
        games = [game(r, True) for r in rows]
        db, _ = create(t, f"sorted-{count}", b"".join(games), count)
        for removed in (False, True):
            if removed:
                # The same path and game count now have a different save.
                change = t.path / "removed.pgn"
                games[0] = game(rows[0], False)
                change.write_bytes(games[0])
                t.save("replace", db, change)
                t.verify(f"removed-{count}", db, b"".join(games), count, count >= 128)
            t.search(f"removed-{count}" if removed else f"sorted-{count}")
            for name in ("all", "ties", "comments", "year", "reverse"):
                deep = name not in ("all", "ties")
                wanted = rows[1:] if deep and removed else rows
                pages(t, db, name, wanted)


def answer(t, command, db, expected, *args):
    output = invoke([t.probe, command, db, *args], stdout=sp.PIPE)
    compare(output, expected.encode(), f"{db.stem} {command}")
    t.searches += 1


def boundaries(t):
    # These groups share the board and turn after Nf3 Nf6 and after Rh8.
    # Both exceed the threshold for a long list, but castling rights differ.
    rook = b"1. Nf3 Nf6 2. Rg1 Rg8 3. Rh1 Rh8 *\n\n"
    pawn = b"1. Nf3 Nf6 2. e4 *\n\n"
    for count in (127, 128, 129):
        games = [rook] * 48 + [pawn] * (count - 48)
        name = f"boundary-{count}"
        db, src = create(t, name, b"".join(games), count)
        t.search(name)
        if count == 128:
            games[-1] = b"1. d4 *\n\n"
            src.write_bytes(games[-1])
            t.save("replace", db, src, str(count))
            t.verify("last-covered", db, b"".join(games), count, True)
            t.search("last-covered")


def history(t):
    import fcntl
    games = [b"1. e4 *\n\n"]
    db, src = create(t, "past", games[0], 1)
    t.search("past")
    with db.open("rb") as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        before = db.read_bytes()
        compare(invoke([t.probe, "locked", db, src], stdout=sp.PIPE), b"locked\n", "second writer")
        compare(db.read_bytes(), before, "write under lock")
        # A program that another thread starts just now has a copy of the open file.
        fcntl.flock(held, fcntl.LOCK_UN)
    prior = None
    for i in range(1, 7):
        op = "append" if i < 6 else "replace"
        if op == "append":
            games.append(f'[Event "{i}"]\n\n1. d4 *\n\n'.encode())
            src.write_bytes(games[-1])
        else:
            games[0] = b"1. c4 *\n\n"
            src.write_bytes(games[0])
        t.save(op, db, src)
        name = f"past-{i}"
        key, saves = t.verify(name, db, b"".join(games), len(games), False)
        compare(len(saves), i + 1, "number of saves")
        if prior:
            compare((key, saves[1:]), prior, "earlier saves")
        prior = (key, saves)
        t.search(name)


def exchanges(t):
    white = '[White "Müller"]\n[Black "Ada"]\n[Event "Club"]\n[Site "A"]\n'
    games = [(white + f"\n1. e4 {{{note}}} *\n\n").encode() for note in ("before", "after")]
    src = t.path / "latin.pgn"
    src.write_bytes(games[0].decode().encode("latin1"))
    db = t.path / "latin.zobrist"
    t.save("create", db, src)
    t.verify("latin", db, games[0], 1, False)
    t.search("latin")
    source, _ = create(t, "to-copy", games[1] * 2, 2)
    t.search("to-copy")
    report = invoke([t.probe, "copy", db, source], stdout=sp.PIPE)
    compare(report, b"1 1 0\n", "copy games differing only in notes")
    t.verify("copied", db, b"".join(games), 2, False)
    t.search("copied")
    batch = [f'[Site "{site}"]\n[Result "1-0"]\n\n1. {move} 1-0\n\n' for site, move in
             [("A", "d4"), ("B", "d4"), ("C", "c4"), ("B", "e4")]]
    batch.insert(1, '[Site "bad"]\n[Variant "Crazyhouse"]\n[Result "1-0"]\n\n1. N@e4 1-0\n\n')
    report = invoke([t.probe, "download", db, *batch], stdout=sp.PIPE)
    compare(report, b"2 2 1\n", "download with an unreadable game")
    t.verify("downloaded", db, b"".join(games) + "".join(batch[2:4]).encode(), 4, False)
    t.search("downloaded")


START = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
E4 = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1"


def comparisons(t):
    def game(round_number, date, elo):
        return (f'[White "Ada"]\n[Black "Pat"]\n[Event "Club"]\n[Site "Here"]\n'
                f'[Round "{round_number}"]\n[Result "1-0"]\n[Date "{date}"]\n'
                f'[WhiteElo "{elo}"]\n[BlackElo "{elo}"]\n\n1. e4 e5 1-0\n\n').encode()
    clubs = []
    for i in (1, 2):
        name = f"club-{i}"
        db, _ = create(t, name, game(i, "2024.01.02", 2500), 1)
        t.search(name)
        clubs.append(db)
    answer(t, "compare", clubs[0], 'page 1 2\n0 [(0, 1)] Some("e4")\n0 [(1, 1)] Some("e4")\n',
           START, clubs[1])
    answer(t, "novelties", clubs[0], "[NoEarlierGame]\n")
    data = game(1, "2024.??.??", 1500) + game(2, "2024.01.02", 2500)
    db, _ = create(t, "dated", data, 2)
    t.search("dated")
    answer(t, "dates", db, "2 [2, 1]\n1 [2]\n")

    # The first e4 is well past the maximum directly stored ply. Check
    # every origin on both pages and all three parent/move counts.
    data = (b"Nf3 Nf6 Ng1 Ng8 " * 75 + b"e4 *\n\n") * 140
    db, _ = create(t, "long-line", data, 140)
    t.search("long-line")
    rows = "".join((f"page {i//100 + 1} 140\n" if i % 100 == 0 else "") +
                   f"301 [(0, {i+1})] None\n" for i in range(140))
    answer(t, "compare", db, rows, E4)
    answer(t, "references", db, "140 140 140\n140 140 0\n140 140 140\n")


def players(t):
    def games(year, count):
        return b"".join((f'[White "Ada"]\n[Black "Ada"]\n[Date "{year}.01.01"]\n'
                         f'[Round "{i}"]\n\n1. e4 *\n\n').encode() for i in range(count))

    # The first index has more than twice as many games as the addition,
    # so the writer retains it alongside the new one.
    a, b = games(2024, 257), games(2001, 128)
    db, _ = create(t, "earlier", a, 257)
    t.search("earlier")
    answer(t, "players", db, "1\nAda 257 Some((2024, 2024))\n")
    source, _ = create(t, "later", b, 128)
    t.search("later")
    report = invoke([t.probe, "copy", db, source], stdout=sp.PIPE)
    compare(report, b"128 0 0\n", "second index addition")
    t.verify("together", db, a + b, 385, True)
    t.search("together")
    data = db.read_bytes()
    state, = struct.unpack_from("<Q", data, 12)
    compare(struct.unpack_from("<I", data, state + 48)[0], 2, "two indexes")
    answer(t, "players", db, "1\nAda 385 Some((2001, 2024))\n")


def removed_text(t):
    # Above 10 MiB a replacement can retain old segments. Random-looking
    # comments keep the collection large even after block compression.
    import base64
    import random
    comment = base64.b64encode(random.Random(57).randbytes(720000))
    data = (b"1. e4 {" + comment + b"} *\n\n") * 17
    db, src = create(t, "big", data, 17)
    t.search("big")
    require(db.stat().st_size > 10 * 1024**2, "short backup fixture")
    src.write_bytes(b'[Site "' + b'Z' * 60000 + b'"]\n\n1. e4 *\n\n')
    t.save("append", db, src)
    t.verify("big-added", db, data + src.read_bytes(), 18, False)
    t.search("big-added")
    src.write_bytes(b'[Site "gone"]\n\n1. d4 *\n\n')
    t.save("replace", db, src, "18")
    backup = t.path / "big-backup.zobrist"
    t.save("backup", db, backup)
    t.verify("big-backup", backup, data + src.read_bytes(), 18, False)
    t.search("big-backup")

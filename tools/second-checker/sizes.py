"""Storage transitions in store/src/{lib,writer,index_file,list_tables}.rs."""
from collections import Counter
import itertools
import os
from struct import pack, unpack_from
import subprocess as sp
from zlib import crc32

from check import compare, require, invoke, require
from generated import coverage
from legacy import number
from questions import Question, answers

KIB = 1024
MIB = KIB * KIB
BLOCK = 16 * KIB
DELTAS = (-1, 0, 1)
# Card and bit-set tails, pages, index creation, bucket and list groups,
# sorted ranks, rating groups, scan windows and sixteen rating groups.
GAME_COUNTS = (32, 64, 100, 128, 160, 256, 512, 4096, 16384, 65536, 100000, 262144)


def around(values):
    return [n + d for n in values for d in DELTAS]


def directory(path):
    data = path.read_bytes()
    state, = unpack_from("<Q", data, 12)
    count, indexes = unpack_from("<II", data, state + 44)
    lengths = [sum(unpack_from("<5Q", data, state + 68*(i+1) + 16)) for i in range(count)]
    return lengths, indexes


def numbered(start, stop):
    # Unique, zero-padded events make position and ordered rows unambiguous.
    return b"".join(f'[Event "{i:06}"]\n'.encode() +
                    (b'[WhiteElo "2200"]\n[BlackElo "2100"]\n[ECO "D02"]\n' if i % 3 else b'') +
                    b'\n*\n\n' for i in range(start, stop))


def counts(t, thresholds=GAME_COUNTS):
    tried = Counter()
    for n in around(thresholds):
        label = f"games-{n}"
        path = t.path / f"{label}.zobrist"
        source = t.path / "count.pgn"
        # Test both limits on merging indexes by adding a whole second batch.
        first = 50000 if abs(n - 100000) <= 1 else n
        data = numbered(1, first + 1)
        source.write_bytes(data)
        t.save("create", path, source)
        if first < n:
            tail = numbered(first + 1, n + 1)
            source.write_bytes(tail)
            report = invoke([t.probe, "batch", path, source], stdout=sp.PIPE)
            compare(report, f"{n-first} 0 0\n".encode(), "large addition")
            data += tail
        t.verify(label, path, data, n, n >= 128)
        compare(directory(path)[1], int(n >= 128) + int(n == 100001), "index pieces")
        t.search(label, verbose=False)
        # Read through the last ratings and codes, including the final partial word.
        wanted = [i for i in range(1, n + 1) if i % 3]
        pages = (len(wanted) + 99) // 100
        qs = [Question("games", (0,), "event", reverse, page, ("both|2100:2200", "codes|302:302"))
              for page, reverse in itertools.product(sorted({1, pages}), [False, True])]
        for q, line in zip(qs, answers(t, [path], qs), strict=True):
            rows = wanted[::-1] if q.descending else wanted
            fields = [f"{i}|?|?|*|?|{i:06}|D02|2200|2100" for i in rows[100*(q.page-1):100*q.page]]
            require(fields, "empty size check")
            compare(line.split("\t"), [str(len(wanted)), *fields], label + " filtered page")
            t.searches += 1
        tried[label] += 1
        path.unlink()
        print(label, "verified", flush=True)
    coverage(tried, {f"games-{n}": 1 for n in around(thresholds)})


def verify(t, label, data, count):
    source = t.path / "source.pgn"
    source.write_bytes(data)
    path = t.path / f"{label}.zobrist"
    t.save("create", path, source)
    t.verify(label, path, data, count, count >= 128)
    t.search(label, verbose=False)
    return path


def lengths(t, only=None):
    tried = Counter()
    limits = [
            ("text", (32, 127, 128, 1024, 16384)),
            ("plies", (128, 255, 16384, 50000)),
            ("common", (32, 512)),
            ("page-tags", (64*KIB,)),
            ("merge", (256,))]
    def lengths_to_try(sizes):
        return sorted(set(around(sizes)) | {n+n//4 for n in sizes})
    expected = {f"{kind}-{n}": 1 for kind, sizes in limits if only in (None, kind) for n in lengths_to_try(sizes)}
    require(expected, "empty size selection")
    for kind, sizes in limits:
        if only not in (None, kind):
            continue
        for n in lengths_to_try(sizes):
            label = f"{kind}-{n}"
            if kind == "text":
                # A non-ASCII final character straddles the row's 1024-byte cutoff.
                text = b"x" * (n - 2) + "é".encode()
                record = b'[Event "' + text + b'"]\n\n1. e4 {' + text + b'} *\n\n'
                path = verify(t, label, record * 128, 128)
                q = Question("games", (0,), page=2)
                line, = answers(t, [path], [q])
                event = text[:1024].decode(errors="ignore")
                compare(line.split("\t"), ["128", *(f"{i}|?|?|*|?|{event}|-|-|-" for i in range(101,129))], label)
                t.searches += 1
            elif kind == "plies":
                moves = itertools.islice(itertools.cycle([b"Nf3", b"Nf6", b"Ng1", b"Ng8"]), n-1)
                # First reach a new board on precisely this ply, even after the replay marker.
                record = b" ".join(moves) + (b" e4 *\n\n" if n % 2 else b" e5 *\n\n")
                repeat = 128 if n < 300 else 1
                path = verify(t, label, record * repeat, repeat)
                if repeat > 1:
                    # Check the reported ply as well as which games reached it.
                    plan = (t.path / f"{label}.plan").read_text()
                    target, = [line.split("\t")[0][4:] for line in plan.splitlines()
                               if line.startswith("std ") and ("4P3" in line or "4p3" in line)]
                    got = invoke([t.probe, "compare", path, target], stdout=sp.PIPE)
                    rows = "".join((f"page {i//100+1} {repeat}\n" if i % 100 == 0 else "") +
                                   f"{n} [(0, {i+1})] None\n" for i in range(repeat))
                    compare(got, rows.encode(), label + " first occurrence")
                    t.searches += 1
            elif kind == "page-tags":
                # Four one-byte default fields in addition to the event per row.
                length, extra = divmod(n - 400, 100)
                events = [f"{i:02}"+"x"*(length-2 + (i < extra)) for i in range(100)]
                data = "".join(f'[Event "{event}"]\n\n*\n\n' for event in events)
                path = verify(t, label, data.encode(), 100)
                q = Question("compare", (0,))
                want = [f"{i}|?|?|*|?|{e}|-|-|-|0|-|0:{i}" for i, e in enumerate(events, 1)]
                for line in answers(t, [path], [q, q]):
                    compare(line.split("\t"), ["100", *want], label)
                    t.searches += 1
                    t.positions += 1
            elif kind == "common":
                path = verify(t, label, b"e4 e5 *\n\n"*n + b"d4 *\n\n"*128, n+128)
            else:
                data = numbered(1, n+1)
                path = verify(t, label, data, n)
                tail = numbered(n+1, n+129)
                source = t.path / "source.pgn"
                source.write_bytes(tail)
                report = invoke([t.probe, "batch", path, source], stdout=sp.PIPE)
                compare(report, b"128 0 0\n", label)
                compare(directory(path)[1], 1 + (n > 256), label + " merged indexes")
                t.verify(label+"-added", path, data+tail, n+128, True)
                t.search(label+"-added", verbose=False)
            path.unlink()
            tried[label] += 1
    coverage(tried, expected)


def comments(size):
    # Each tagless game is three row bytes, one move, three instructions
    # (main move, comment, end) and the length-prefixed text.
    records = []
    raw = bytearray()
    while size:
        chunk = min(size, MIB)
        if 0 < size - chunk < 256:
            chunk -= 512
        n = next(n for n in range(chunk-11, chunk) if n + 7 + len(number(n)) == chunk)
        text = f"{len(records):04}".encode() + b"x" * (n-4)
        records.append(b"1. e4 {" + text + b"} *\n\n")
        raw.extend(b"\1\5" + number(n) + text + b"\0")
        size -= chunk
    return b"".join(records), len(records), raw


def segments(t, thresholds=(BLOCK, MIB, 512*BLOCK, 64*MIB)):
    tried = Counter()
    # Partial blocks, PartReader's 512-block window and a full writer segment.
    sizes = around(thresholds) + [n+n//8 for n in thresholds]
    if 512*BLOCK in thresholds:
        sizes.append(511*BLOCK)
    for n in sizes:
        label = f"bytes-{n}"
        data, count, _ = comments(n)
        tail = b"1. d4 *\n\n" if n >= 64*MIB-1 else b""
        path = verify(t, label, data + tail, count + bool(tail))
        expected = [n, 4] if n >= 64*MIB else [n + 4*bool(tail)]
        if n >= 65*MIB:
            expected = [64*MIB, n-64*MIB+4]
        compare(directory(path)[0], expected, label + " raw segment lengths")
        path.unlink()
        tried[label] += 1
        print(label, "verified", flush=True)
    for n in around([BLOCK]):
        label = f"join-{n}"
        data, count, _ = comments(n)
        path = verify(t, label, data, count)
        added, _, _ = comments(BLOCK//2)
        source = t.path / "add.pgn"
        source.write_bytes(added)
        t.save("append", path, source)
        expected = [n, BLOCK//2] if n > BLOCK else [n + BLOCK//2]
        compare(directory(path)[0], expected, label + " joined small segments")
        t.verify(label+"-added", path, data+added, count+1, False)
        t.search(label+"-added", verbose=False)
        tried[label] += 1
    coverage(tried, {**{f"bytes-{n}": 1 for n in sizes},
                     **{f"join-{n}": 1 for n in around([BLOCK])}})


def raw_segment(offset, parts, games):
    """Use raw v6 blocks so compression cannot move a file-size boundary."""
    raw, blocks, ends, checks = b"".join(parts), bytearray(), bytearray(), bytearray()
    for i in range(0, len(raw), BLOCK):
        block = b"\0" + raw[i:i+BLOCK]
        blocks.extend(block)
        ends.extend(pack("<I", len(blocks)))
        checks.extend(pack("<I", crc32(block)))
    table = ends + checks
    entry = pack("<8QI", offset, games, *map(len, parts), len(blocks), crc32(table))
    return entry, blocks + table


def rewrite_fixture(held, waste):
    # The second segment, a single e4, takes 4 + 1 + 8 bytes. Exchanging
    # that game supersedes only its segment. Leave unreachable bytes in
    # front of the current state to control the exact amount of waste.
    length = held - 13
    blocks = (length + BLOCK + 8) // (BLOCK + 9)
    data, count, notes = comments(length - 9*blocks)
    first, a = raw_segment(28, [b"\x10\1\0"*count, b"\x0f"*count, notes, b"", b""], count)
    last, b = raw_segment(28+len(a), [b"\0\1\0", b"\x0f", b"", b"", b""], 1)
    require(len(a) + len(b) == held, "unexpected block count")
    state = pack("<4Q", 0, 1000, count+1, 123)
    state += pack("<IQII", crc32(state), 0, 2, 0) + bytes(range(16)) + first + last
    place = pack("<QII", held + waste - len(state), len(state), crc32(state))
    header = pack("<8sI", b"ZOBRIST", 6) + place
    gap = bytes(waste - len(state) - len(header))
    return header + a + b + gap + state + bytes(16) + place, data, count


def rewrites(t):
    tried = Counter()
    for kind, delta in itertools.product(["replacement", "minimum-waste", "share", "rewrite-segment"], DELTAS):
        label = f"{kind}{delta:+d}"
        if kind == "replacement":
            # The threshold excludes the optional 32-byte recovery trailer.
            held, waste = 10*MIB - 232 + delta, 232
        elif kind == "minimum-waste":
            held, waste = MIB, MIB + delta
        elif kind == "share":
            held, waste = 12*MIB, 12*MIB//8 - 13 + delta
        else:
            # Compact two live segments. The first is written as soon as
            # 32 MiB of raw game data has accumulated in a rewrite.
            raw = 32*MIB + delta
            held = raw + 9*((raw + BLOCK - 1)//BLOCK) + 13
            waste = held//8 + 1
        before, data, count = rewrite_fixture(held, waste)
        path = t.path / f"{label}.zobrist"
        path.write_bytes(before)
        old = b"1. e4 *\n\n"
        new = b"1. d4 *\n\n"
        source = t.path / "change.pgn"
        source.write_bytes(new)
        key, history = t.verify(label, path, data + old, count+1, False)
        t.search(label, verbose=False)
        append = kind in ("minimum-waste", "rewrite-segment")
        with path.open("rb") as previous:
            if append:
                t.save("append", path, source)
            else:
                t.save("replace", path, source, str(count+1))
            same_file = path.stat().st_ino == os.fstat(previous.fileno()).st_ino
        rewritten = delta <= 0 if kind == "replacement" else delta > 0 or kind == "rewrite-segment"
        if kind == "rewrite-segment":
            compare(directory(path)[0], [raw, 8] if delta >= 0 else [raw+4, 4], label)
        compare(same_file, not rewritten, label + " publication")
        data += (old if append else b"") + new
        new_key, saves = t.verify(label+"-new", path, data, count+1+append, False)
        compare((new_key, saves[1:]), (key, history), label + " retained saves")
        t.search(label+"-new", verbose=False)
        path.unlink()
        tried[label] += 1
    coverage(tried, {f"{kind}{d:+d}": 1 for kind in ("replacement", "minimum-waste", "share", "rewrite-segment")
                     for d in DELTAS})


def spanning(t, borders=GAME_COUNTS):
    """Put each boundary inside a longer file, including the whole page on either side."""
    count=max(borders)+8193
    pages=sorted({n//100+1 for b in borders for n in (b-2,b-1,b,b+1)})
    near = {n for page in pages for n in range(page*100-99,page*100+1)}

    def fields(i):
        result = ("1-0","0-1","1/2-1/2","*")[i%4]
        return dict(White=f"W{i}",Black=f"B{count-i}",Result=result,
                    Date=f"{1980+i%44}.{1+i%12:02}.{1+i%28:02}",Event=f"E{i:06}",
                    ECO=f"B{i%100:02}",WhiteElo=1800+i%600,BlackElo=2400-i%600)

    def record(i):
        if i not in near:
            return f'[Event "E{i:06}"]\n\n*\n\n'.encode()
        tags=fields(i)
        text="".join(f'[{k} "{v}"]\n' for k,v in tags.items())
        moves=("1. e4 e5","1. d4 Nf6","1. c4 c5","1. Nf3 d5")[i%4]
        return f'{text}\n{moves} {{note {i}}} {tags["Result"]}\n\n'.encode()

    data=b"".join(map(record, range(1,count+1)))
    path=verify(t,"interior",data,count)
    queries=[Question("games",(0,),page=p) for p in pages]
    observed=set()
    for page,line in zip(pages,answers(t,[path],queries),strict=True):
        numbers=range(page*100-99,page*100+1)
        rows=[f"{i}|"+"|".join(map(str,fields(i).values())) for i in numbers]
        compare(line.split("\t"),[str(count),*rows],f"interior page {page}")
        observed.update(numbers)
        t.searches+=1
    require(borders and all({b-1,b,b+1}<=observed for b in borders),"short boundary coverage")
    print(f"{count} games, {len(observed)} full rows around {len(borders)} boundaries",flush=True)

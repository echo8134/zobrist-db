"""Small known-answer files for the layouts documented in upgrade.rs."""
from struct import pack, unpack_from
from zlib import crc32


def saves(file):
    offset, = unpack_from("<Q", file, 12)
    identity = int.from_bytes(file[offset + 44:offset + 60], "little")
    history = []
    while offset:
        prev, time, count = unpack_from("<3Q", file, offset)
        history.append(f"{count}:{time}")
        if prev >= offset:
            raise ValueError("invalid legacy history")
        offset = prev
    return f"{identity:x}", history


def collection(version, count):
    # Repeated games must retain their own numbers on both pages. The original
    # PGN is also used by the independent PGN reader after the upgrade.
    pgn = b'[White "Ada"]\n\n1. e4 1-0\n\n' * count
    word = pack("<H", 12 + 64 * 28) if version < 4 else bytes([15])
    parts = [bytes([1, 1, 1, 0, 0]) * count, word * count, b"", b"\x05White", b"\x03Ada"]
    segment = pack("<7Q", 28, count, *map(len, parts))
    block = b"".join(parts)
    table = b""
    if version == 4:
        block = b"\x00" + block
        segment += pack("<Q", len(block))
        table = pack("<I", len(block))
    table += pack("<I", crc32(block))
    state = pack("<3Q", 0, 1000, count)
    state += pack("<IQII", crc32(state), 1, 1, 0) + segment + pack("<I", crc32(table))
    header = pack("<8sIQII", b"ZOBRIST", version, 28 + len(block + table), len(state), crc32(state))
    return header + block + table + state, pgn


def setups():
    # Version 1 stored the castling mode even after the last right was lost.
    # In the second game a null move needs an extra byte before the next move.
    for label, mode, fen, nulls in [
        ("no-rights", 1, b"4k3/8/8/8/8/8/8/RK6 w - - 0 1", 0),
        ("many-queens", 0, b"knQ1QQQQ/pp5Q/QQ5Q/3Q3Q/Q6Q/Q6Q/Q6Q/QQQQQQQK w - - 0 1", 2),
    ]:
        def string(s):
            return pack("<Q", len(s)) + s

        tags = [(b"FEN", fen), (b"SetUp", b"1")]
        if mode:
            tags.append((b"Variant", b"Fischerandom"))
        parts = [
            pack("<QQBB", 0, nulls, 0, 1),
            b"\xff\xff" * nulls,
            bytes([mode]) + string(fen),
            b"".join(string(k) for k, _ in tags),
            b"".join(string(v) for _, v in tags),
            pack("<Q", len(tags)) + b"".join(pack("<QQ", i, i) for i in range(len(tags))),
            b"",
        ]
        data = pack("<8sIQ", b"ZOBRIST", 1, 8 + sum(map(len, parts)) + 172)
        table = b""
        for i, part in enumerate(parts, 1):
            table += pack("<IQQI", i, len(data), len(part), crc32(part))
            data += part
        pgn = b"".join(b'[' + k + b' "' + v + b'"]\n' for k, v in tags)
        yield label, data + table + pack("<I", crc32(table)), pgn + b"\n" + b"-- " * nulls + b"*\n"


def number(n):
    return bytes([n]) if n < 128 else bytes([128 | (n & 127)]) + number(n >> 7)


def trees(version, games):
    """Write all five old layouts directly from the independent PGN token stream."""
    size = (lambda n: pack("<Q", n)) if version == 1 else number

    def text(s):
        data = s.encode()
        return size(len(data)) + data

    rows, moves, starts, tags, notes = (bytearray() for _ in range(5))
    names, values = {}, {}
    for g in games:
        count = len(g.line) - 1
        result = ["*", "1-0", "0-1", "1/2-1/2"].index(g.result)
        fen = g.tags.get("FEN")
        first = len(moves)
        depth = 0
        for op, *args in g.tokens:
            if op == "move":
                word, code = map(int, args[:2])
                encoded = pack("<H", word) if version < 4 else (
                    bytes([code]) if code <= 255 else bytes([255, code - 255]))
                if depth:
                    notes.append(7 if version >= 4 and len(encoded) == 2 else 2)
                    notes.extend(encoded)
                else:
                    notes.append(1)
                    moves.extend(encoded)
            elif op == "nag":
                notes.extend([6, int(args[0])])
            elif op == "note":
                notes.append(5)
                notes.extend(text(args[0]))
            elif op in ("(", ")"):
                notes.append(3 if op == "(" else 4)
                depth += 1 if op == "(" else -1
            else:
                raise ValueError(op)
        notes.append(0)
        if version == 1:
            rows.extend(pack("<QQBB", first // 2, count, result, 2 + bool(fen)))
            if fen:
                starts.extend(b"\0" + text(fen))
        else:
            rows.append(result | 16 | (4 if fen else 0))
            rows.extend(number(count if version < 4 else len(moves) - first))
            if fen:
                rows.extend(text(fen))
            tags = rows
        tags.extend(size(len(g.tags)))
        for k, v in g.tags.items():
            tags.extend(size(names.setdefault(k, len(names))))
            tags.extend(size(values.setdefault(v, len(values))))

    keys, strings = (b"".join(map(text, table)) for table in (names, values))
    table = bytearray()
    if version == 1:
        parts = [rows, moves, starts, keys, strings, tags, notes]
        header = pack("<8sIQ", b"ZOBRIST", 1, 8 + sum(map(len, parts)) + 172)
        position = len(header)
        for i, part in enumerate(parts, 1):
            table.extend(pack("<IQQI", i, position, len(part), crc32(part)))
            position += len(part)
        return header + b"".join(parts) + table + pack("<I", crc32(table))

    parts = [rows, moves, notes, keys, strings]
    raw = b"".join(parts)
    blocks = bytearray()
    checksums = bytearray()
    for i in range(0, len(raw), 16384):
        block = raw[i:i+16384]
        if version >= 4:
            block = b"\0" + block
            table.extend(pack("<I", len(blocks) + len(block)))
        blocks.extend(block)
        checksums.extend(pack("<I", crc32(block)))
    table.extend(checksums)
    state = pack("<3Q", 0, 1000, len(games))
    state += pack("<IQII", crc32(state), len(values), 1, 0)
    if version == 5:
        state += bytes(range(16))
    state += pack("<7Q", 28, len(games), *map(len, parts))
    if version >= 4:
        state += pack("<Q", len(blocks))
    state += pack("<I", crc32(table))
    header = pack("<8sIQII", b"ZOBRIST", version, 28 + len(blocks + table), len(state), crc32(state))
    return header + blocks + table + state

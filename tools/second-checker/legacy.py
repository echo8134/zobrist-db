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

"""Search synthetic collections. All answers come from the independent PGN replay."""
from collections import Counter, defaultdict
from dataclasses import dataclass, replace
from functools import cache
import itertools
import random
import re
import subprocess as sp
import unicodedata

from check import Difference, compare, invoke, require
from generated import coverage, isolate, read, reproduces

COLUMNS = "number players white black result date event".split()
KINDS = "player pair white black event years results both one average codes annotations material placement".split()
RESULTS = ["*", "1-0", "1/2-1/2", "0-1"]
ROLES = "QRBNPqrbnp"
START = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"


def plain(text):
    text = unicodedata.normalize("NFD", text.lower().replace("ł", "l").replace("ß", "ss"))
    return "".join(c for c in text if not unicodedata.combining(c))


def matches(test, value, player=True):
    if test.startswith("="):
        return value == test[1:]
    part, name = plain(test[1:]), plain(value)
    if part in name:
        return True
    wanted, words = re.findall(r"\w+", part), re.findall(r"\w+", name)
    return player and len(wanted) > 1 and any(
        all(w.startswith(p) for w, p in zip(order, wanted))
        for order in itertools.permutations(words, len(wanted)))


def unpack(board):
    return "".join("." * int(c) if c.isdigit() else c for c in board.replace("/", ""))


def mirror(board):
    return "".join(board[i:i+8].swapcase() for i in range(56, -1, -8))


def placement(board):
    return "/".join(re.sub(r"\.+", lambda m: str(len(m[0])), board[i:i+8]) for i in range(0, 64, 8))


def material(board):
    counts = tuple(board.count(c) for c in ROLES)
    squares = "-"
    if counts[2] == counts[7] == 1:
        colors = [sum(divmod(board.index(b), 8)) % 2 for b in "Bb"]
        squares = "same" if colors[0] == colors[1] else "opposite"
    return counts, squares


def key(fen):
    return tuple(fen.split()[:4])


class Entry:
    """Searchable facts about one source game, retaining its original PGN for reduction."""
    def __init__(self, g):
        self.pgn, self.words = g.pgn, g.words
        tags = g.tags
        self.white, self.black, self.event = (tags.get(k, "?") for k in ("White", "Black", "Event"))
        self.result = g.result
        self.date = tags.get("Date", "?")
        if self.date.startswith("?"):
            self.date = tags.get("UTCDate", self.date)
        parts = re.split("[.-]", self.date)
        self.calendar = tuple(int(p) if p.isdigit() else None for p in parts)
        self.year = self.calendar[0]
        self.day = int("".join(parts)) if all(self.calendar) else None
        self.ratings = tuple(int(s) if (s := tags.get(k, "")).isdigit() and int(s) else None
                             for k in ("WhiteElo", "BlackElo"))
        eco = tags.get("ECO", "").upper()
        self.code = 100 * "ABCDE".index(eco[0]) + int(eco[1:3]) if re.match("[A-E][0-9]{2}", eco) else None
        self.fields = "|".join([self.white, self.black, self.result, self.date, self.event,
                                *(tags.get(k, "-") for k in ("ECO", "WhiteElo", "BlackElo"))])
        self.identity = (self.white, self.black, self.event, self.date, self.result,
                         tags.get("Site"), tags.get("Round"), tuple(g.line))
        self.named = not {"?", "-", ""}.intersection((self.white, self.black))
        self.positions = {}
        self.boards = []
        for ply, (fen, san) in enumerate(g.line):
            self.positions.setdefault(key(fen), (ply, san))
            self.boards.append(unpack(fen.split()[0]))
        self.material = list(map(material, self.boards))
        self.notes, self.kinds, self.symbols = [], set(), set()
        for op, *args in g.tokens:
            if op == "(":
                self.kinds.add("v")
            if op == "nag":
                self.symbols.add(args[0])
                if args[0] == "146":
                    self.kinds.add("n")
            if op == "note":
                if re.search(r"\[%c(?:al|sl) ", args[0]):
                    self.kinds.add("s")
                text = re.sub(r"\[%[^]]+\]", "", args[0])
                if text.strip():
                    self.notes.append(plain(" ".join(text.split())))
                    self.kinds.add("c")


def interval(a, b):
    return f"{a}:{b}"


def fits(bounds, value):
    low, high = map(int, bounds.split(":"))
    return value is not None and low <= value <= high


@cache
def predicate(test):
    kind, *args = test.split("|")
    if kind == "player":
        return lambda g: matches(args[0], g.white) or matches(args[0], g.black)
    if kind == "pair":
        return lambda g: any(matches(args[0], a) and matches(args[1], b)
                             for a, b in ((g.white, g.black), (g.black, g.white)))
    if kind in ("white", "black", "event"):
        return lambda g: matches(args[0], getattr(g, kind), kind != "event")
    if kind == "years":
        return lambda g: fits(args[0], g.year)
    if kind == "codes":
        return lambda g: fits(args[0], g.code)
    if kind == "results":
        return lambda g: not args or g.result in args
    if kind in ("both", "one", "average"):
        def ratings(g):
            if kind == "average":
                return all(g.ratings) and fits(args[0], sum(g.ratings) // 2)
            return (any if kind == "one" else all)(fits(args[0], r) for r in g.ratings)
        return ratings
    if kind == "annotations":
        text, kinds, symbols = args
        return lambda g: (g.kinds.issuperset(kinds)
                          and (not symbols or g.symbols.intersection(symbols.split(",")))
                          and (not text or any(plain(text) in note for note in g.notes)))
    if kind == "placement":
        board, exact, reversed_ = args
        wanted = unpack(board)
        boards = [wanted, mirror(wanted)] if reversed_ == "1" else [wanted]
        if exact == "1":
            return lambda g: any(b in g.boards for b in boards)
        pieces = [[(i, c) for i, c in enumerate(b) if c != "."] for b in boards]
        return lambda g: any(all(board[i] == c for i, c in p) for board in g.boards for p in pieces)
    require(kind == "material", f"unknown test {kind}")
    white, black, bishops, reversed_, positions = args
    bounds = white.split(",") + black.split(",")
    allowed = [bounds]
    if reversed_ == "1":
        allowed.append(bounds[5:] + bounds[:5])

    def reached(g):
        run = 0
        for counts, colors in g.material:
            yes = (bishops == "-" or bishops == colors) and any(
                all(fits(b, n) for b, n in zip(side, counts, strict=True)) for side in allowed)
            run = run + 1 if yes else 0
            if run >= int(positions):
                return True
        return False
    return reached


@dataclass(frozen=True)
class Question:
    method: str
    sources: tuple
    column: str = "number"
    descending: bool = False
    page: int = 1
    conditions: tuple = ()
    fen: str = START
    source: str = "-"
    san: str = "-"
    years: tuple = ()
    dates: str = "-"
    minimum: str = "-"

    def request(self):
        parts = [self.method, ",".join(map(str, self.sources)), self.column,
                 str(int(self.descending)), str(self.page)]
        if self.method == "games":
            parts.extend(self.conditions)
        else:
            parts.extend([self.fen, self.source, self.san, ",".join(self.years) or "-", self.dates, self.minimum])
        return "\t".join(parts)


def positions(q, sources):
    target = key(q.fen)
    cells = defaultdict(lambda: [Counter() for _ in sources])
    copies, words = defaultdict(list), {}
    for i, games in enumerate(sources):
        years = q.years[i] if q.years else "-"
        seen = Counter()
        for n, game in enumerate(games, 1):
            if (target not in game.positions or years != "-" and not fits(years, game.year)
                    or q.dates != "-" and not fits(q.dates, game.day)
                    or q.minimum != "-" and not all(r and r >= int(q.minimum) for r in game.ratings)):
                continue
            ply, san = game.positions[target]
            if san:
                cells[san][i][game.result] += 1
                require(words.setdefault(san, game.words[ply]) == game.words[ply], "ambiguous source move")
            if q.san != "-" and q.san != san:
                continue
            identity = game.identity if game.named else (i, n)
            seen[identity] += 1
            copies[identity, seen[identity]].append((i, n, game, ply, san))

    moves = []
    for san in sorted(cells, key=lambda s: (-sum(c.total() for c in cells[s]), s)):
        counts = [f"{san}:{c.total()}:{c['1-0']}:{c['1/2-1/2']}:{c['0-1']}" if c else "-"
                  for c in cells[san]]
        moves.append("|".join([f"{san}:{words[san]}", *counts]))
    rows = []
    for group in copies.values():
        selected = next((r for r in group if q.source in ("-", str(r[0]))), None)
        if selected:
            i, n, game, ply, san = selected
            suffix = f"|{ply}|{san or '-'}"
            origins = [(j, k) for j, k, *_ in [selected, *(r for r in group if r != selected)]]
            rows.append((i, n, game, suffix, origins))
    return moves, sorted(rows)


def expected(q, databases):
    sources = [databases[i] for i in q.sources]
    if q.method == "games":
        tests = list(map(predicate, q.conditions))
        rows = [(0, n, g, "", []) for n, g in enumerate(sources[0], 1) if all(test(g) for test in tests)]
        moves = []
    else:
        moves, rows = positions(q, sources)

    def column(row):
        i, n, g, *_ = row
        if q.column == "number":
            return i, n
        if q.column == "players":
            return g.white, g.black
        if q.column == "date" and q.method != "games":
            # Missing components sort after known ones even in descending order.
            return tuple((v is None, -v if v and q.descending else v) for v in g.calendar)
        return getattr(g, q.column)

    calendar = q.column == "date" and q.method != "games"
    rows.sort(key=column, reverse=q.descending and not calendar)
    page = rows[(q.page-1)*100:q.page*100] if q.page else rows
    output = [str(len(rows)), *moves]
    if q.method == "order":
        locations = {origin: rank//100+1 for rank, row in enumerate(rows) for origin in row[4]}
        for i, games in enumerate(sources):
            for n in (1, len(games)):
                output.append(f"{i}:{n}:{locations.get((i, n), 0)}")
    for _, n, g, tail, origins in page:
        fields = [str(n), g.fields + tail]
        for i, k in origins:
            fields.append(f"{i}:{k}" + (f":{q.page}" if q.method == "order" else ""))
        output.append("|".join(fields))
    return output, bool(page)


def collection(rng, n, start):
    # Deal from a shuffled deck instead of hoping legal random play happens to
    # produce a rare position. Pair identical boards with different rights.
    deck = [
        ("", "Nf3 d5 d4 Nf6 c4"), ("", "d4 Nf6 Nf3 d5 e3"),
        ("", "Nf3 Nf6 Ng1 Ng8 e4"), ("", "Nf3 Nf6 Rg1 Rg8 Rh1 Rh8 d4"),
        ("", "e4 a6 e5 d5 exd6"), ("", "e4 c5 Nf3 d6 d4 cxd4 Nxd4"),
        ("", "e4 e5 Nf3 Nc6 Bc4 Nf6 O-O"), ("", "d4 d5 c4"),
        ("", "e4 e5 Qh5 Nc6 Bc4 Nf6 Qxf7#"), ("", "e4 -- e5 d5 exd6"),
        ("8/P6k/8/8/8/8/8/4K3 w - - 0 7", "a8=" + rng.choice("QRBN")),
        ("4k3/8/8/8/8/8/6p1/4K2R b K - 0 1", "gxh1=" + rng.choice("QRBN")),
        ("4k3/8/8/8/8/8/8/R3K2R w KQ - 13 40", rng.choice(["O-O", "O-O-O"])),
        ("4k3/8/8/8/8/8/8/R3K2R w - - 0 1", "Rh2"),
        ("4k3/8/8/3pP3/8/8/8/4K2R w K d6 0 2", "exd6"),
        ("4k3/8/8/3pP3/8/8/8/4K2R w K - 0 2", "e6"),
        ("k3r3/8/8/3pP3/8/8/8/4K3 w - d6 0 2", "Kd2"),
        ("4kb2/8/8/8/8/8/8/2B1K3 w - - 0 1", "Bd2 Kf7"),
        ("2b1k3/8/8/8/8/8/8/2B1K3 w - - 0 1", "Bd2 Kf7"),
        ("", "e4 (d4 d5 (Nf6 $146 {hidden idea [%cal Ge2e4]})) e5"),
    ]
    names = ["Müller, Ada", "Łukasz", "Ben", "Anna", "Pat", "Ada", "Straße", "?", "-"]
    ratings = [None, "?", "0", "1800", "1999", "2000", "2001", "2400", "2701", "65535"]
    dates = ["????.??.??", "2020.??.??", "2020.02.??", "2020.02.29", "2020-02-29",
             "2019.01.01", "2021.10.31", "2020.02.28", "2020.03.01"]
    notes = ["", " $6", " {[%clk 0:01:00]}", " $146 {[%csl Ge4]}", " {résumé   here}",
             " $1 $3 {other} {[%cal Ge2e4]}", " $255 {[%eval 0.25]}"]
    for i in range(n):
        if i % len(deck) == 0:
            rng.shuffle(deck)
        fen, moves = deck[i % len(deck)]
        result = rng.choice(RESULTS)
        white = rng.choice(names[:6] if i % 4 == 0 else names)
        black = white if i % 4 == 0 else rng.choice(names)
        tags = dict(Event=rng.choice(["Club", "Open", "Club Open", "Zürich"]), White=white,
                    Black=black, Round=i+start, Site="Here", Result=result,
                    Date=rng.choice(dates), WhiteElo=rng.choice(ratings), BlackElo=rng.choice(ratings),
                    ECO=rng.choice(["A00", "B89", "b90/05", "B91", "D02", "E99", "?", None]))
        if i % 11 == 0:
            tags.update(Date="????.??.??", UTCDate="2018-01-02")
        if not fen and i < len(deck):
            tags.update(White="Müller, Ada", Black="Pat", Date="2020.02.29",
                        WhiteElo="2000", BlackElo="2001", ECO="B90")
        if fen:
            tags.update(SetUp=1, FEN=fen)
        header = "".join(f'[{k} "{v}"]\n' for k, v in tags.items() if v is not None)
        yield f"{header}\n{moves}{rng.choice(notes)} {result}\n\n".encode()


def game_counts(games):
    counts = Counter()
    paths = defaultdict(set)
    for g in games:
        for fen, (ply, san) in g.positions.items():
            if ply >= 4:
                paths[fen].add(tuple(g.boards[:ply]))
        counts["promotions"] += any(san and "=" in san for _, san in g.positions.values())
        counts["en-passant"] += any(k[3] != "-" and san == "exd6" for k, (_, san) in g.positions.items())
        counts["castles"] += any((san or "").startswith("O-O") for _, san in g.positions.values())
        counts["repeats"] += len(g.positions) < len(g.boards)
        counts["equal-names"] += g.named and g.white == g.black
        counts["incomplete"] += g.year is not None and g.day is None
        counts["missing-elo"] += None in g.ratings
    counts["transpositions"] = sum(any(len(paths[p]) > 1 for p in g.positions) for g in games)
    coverage(counts, dict.fromkeys("promotions en-passant castles repeats equal-names incomplete missing-elo transpositions".split(), 8))


def material_test(counts, bishop="-", reverse=0, run=1, widen=0):
    ranges = [interval(max(0, n-widen), n+widen) for n in counts]
    return f"material|{','.join(ranges[:5])}|{','.join(ranges[5:])}|{bishop}|{reverse}|{run}"


def game_questions(rng, index, games):
    def ask(*conditions):
        return Question("games", (index,), rng.choice(COLUMNS), bool(rng.randrange(2)),
                        rng.choice([0, 1]), conditions)

    for column, descending in itertools.product(COLUMNS, [False, True]):
        for page in [0, 1, 2, 3]:
            yield Question("games", (index,), column, descending, page)
    pool = defaultdict(list)

    def add(*conditions):
        for test in conditions:
            pool[test.split("|")[0]].append(test)

    for kind in ("years", "codes", "one", "both", "average"):
        values = []
        for g in games:
            if kind == "years":
                values.append(g.year)
            elif kind == "codes":
                values.append(g.code)
            elif kind == "one":
                values.extend(g.ratings)
            elif all(g.ratings):
                values.append(sum(g.ratings)//2 if kind == "average" else min(g.ratings))
        values = sorted(v for v in values if v is not None and 0 < v < 65535)
        pivot = values[len(values)//2]
        for delta in (-1, 0, 1):
            bound = pivot + delta
            for low, high in [(0, bound), (bound, 65535), (bound, bound)]:
                add(f"{kind}|{interval(low, high)}")
    add("results", *(f"results|{r}" for r in RESULTS), "results|1-0|1/2-1/2", "results|*|0-1")
    add("annotations|||", "annotations|resume here||", "annotations|hidden||", "annotations||c|",
        "annotations||v|", "annotations||s|", "annotations||n|", "annotations|||6",
        "annotations|||3,255", "annotations|idea|cvns|6,146")
    for g in rng.sample(games, 6):
        for kind, name in [("white", g.white), ("black", g.black), ("event", g.event)]:
            add(f"{kind}|={name}", f"{kind}|~{plain(name)[:2]}")
        add(f"player|={g.white}", f"player|~{plain(g.black)[:2]}",
            f"pair|={g.white}|={g.black}", f"pair|~{plain(g.black)[:2]}|={g.white}")
        board = rng.choice(g.boards)
        indices = [i for i, c in enumerate(board) if c != "."]
        chosen = rng.sample(indices, min(len(indices), rng.randint(2, 5)))
        sparse = "".join(c if i in chosen else "." for i, c in enumerate(board))
        for exact, b in enumerate([sparse, board]):
            add(f"placement|{placement(b)}|{exact}|0", f"placement|{placement(mirror(b))}|{exact}|1")
        counts, _ = material(board)
        add(material_test(counts), material_test(counts, widen=1),
            material_test(counts[5:] + counts[:5], reverse=1))
        # Vary each side independently. An off-by-one on just one role
        # can disappear if all ten counts are changed together.
        role = rng.randrange(10)
        for delta in (-1, 0, 1):
            changed = list(counts)
            changed[role] += delta
            if changed[role] >= 0:
                add(material_test(changed))
    add("player|~ad mul", "pair|~ad mul|~pa", "event|~ZUR")
    for bishop in ("same", "opposite"):
        add(material_test([0, 0, 1, 0, 0]*2, bishop))
    for run in (1, 2, 3, 4):
        add(material_test([1, 2, 2, 2, 8]*2, run=run))
    # Pick a real witness for conjunctions. Also test conflicting conditions,
    # but never give them credit for exercising the positive path.
    for kind in KINDS:
        tests = list(dict.fromkeys(pool[kind]))
        for test in tests:
            yield ask(test)
        rng.shuffle(tests)
        yield ask(*tests[:2])
        for g in rng.sample(games, len(games)):
            eligible = [s for s in tests if predicate(s)(g)]
            if len(eligible) >= 2:
                yield ask(*eligible[:2])
                extra = f"results|{g.result}" if kind != "results" else f"white|={g.white}"
                yield ask(extra, eligible[0])
                break
    yield ask("annotations||s|", "annotations||v|")
    yield ask("annotations||v|", "annotations||s|")
    for _ in range(24):
        g = rng.choice(games)
        options = [s for kind in rng.sample(KINDS, 6) for s in pool[kind] if predicate(s)(g)]
        if len(options) >= 2:
            yield ask(*rng.sample(options, min(len(options), rng.randint(2, 5))))


def position_questions(rng, databases):
    for sources in [(0,), (1,), (0, 1), (1, 1), (2, 0, 1), (0, 3, 1, 2)]:
        base = Question("order", sources)
        for column, descending in itertools.product(COLUMNS, [False, True]):
            yield replace(base, column=column, descending=descending)
        for method in ["compare", "order"]:
            for page in range(1, (sum(len(databases[i]) for i in sources)+99)//100 + 2):
                yield replace(base, method=method, page=page)
        for i in range(len(sources)):
            yield replace(base, method="compare", source=str(i))
            yield replace(base, column="date", source=str(i), descending=True)
        games = databases[sources[0]]
        # Include every distinct position, even transient EP and final positions.
        for fen in sorted({k for g in games for k in g.positions}):
            yield replace(base, method=rng.choice(["order", "compare"]), fen=" ".join(fen)+" 0 1")
        valid = [g for g in games if g.day and all(g.ratings) and min(g.ratings) < 65535 and key(START) in g.positions]
        witness = rng.choice(valid)
        elo = min(witness.ratings)
        yield replace(base, source="0", san=witness.positions[key(START)][1],
                      dates=interval(witness.day, witness.day), minimum=str(elo),
                      years=(interval(witness.year, witness.year),)*len(sources), column="date")
        for delta in (-1, 0, 1):
            y, day = witness.year + delta, witness.day + delta
            years = (interval(y, 9999),)*len(sources)
            mixed = tuple(rng.choice(["-", interval(0, y), interval(y, 9999)]) for _ in sources)
            yield replace(base, method="filtered", years=years)
            yield replace(base, method="filtered", years=(interval(0, y),)*len(sources))
            yield replace(base, method="by-source", years=mixed)
            for dates in [interval(day, 99991231), interval(10101, day)]:
                for method in (["order", "limits"] if len(sources) == 1 else ["order"]):
                    yield replace(base, method=method, dates=dates)
                    yield replace(base, method=method, minimum=str(elo+delta))
                yield replace(base, dates=dates, years=mixed, minimum=str(elo+delta), column="date")
        for _ in range(12):
            i = rng.randrange(len(sources))
            game = rng.choice(databases[sources[i]])
            pos, (_, san) = rng.choice(list(game.positions.items())[:-1])
            target = replace(base, fen=" ".join(pos)+" 0 1", san=san, source=str(i))
            yield replace(target, method="compare")
            yield replace(target, column=rng.choice(COLUMNS), descending=True)


def create(t, index, games):
    db = t.path / f"source-{index}.zobrist"
    source = t.path / "games.pgn"
    source.write_bytes(b"".join(g.pgn for g in games))
    t.save("create", db, source)
    return db


def answers(t, paths, questions):
    request = "".join(q.request() + "\n" for q in questions)
    answer = invoke([t.probe, "questions", *paths], input=request.encode(), stdout=sp.PIPE)
    lines = answer.decode().splitlines()
    compare(len(lines), len(questions), "question count")
    return lines


def check_answer(q, line, databases):
    want, positive = expected(q, databases)
    got = line.split("\t")
    for i, (actual, expected_field) in enumerate(itertools.zip_longest(got, want)):
        if actual != expected_field:
            raise Difference(f"{q.request()} field {i} expected {expected_field!r}, got {actual!r}")
    return positive


def reduce_case(t, databases, questions):
    # First discard other queries (some faults require a cache-priming query).
    paths = [t.path / f"source-{i}.zobrist" for i in range(len(databases))]

    def replay(trial, cases, files=paths, games=databases):
        for q, line in zip(cases, answers(trial, files, cases), strict=True):
            check_answer(q, line, games)

    cases = isolate(t, questions, replay)
    wanted = {i for q in cases for i in q.sources}
    records = [(i, g) for i in wanted for g in databases[i]]

    padding = Entry(read(t, [b'[Event "Padding"]\n\n*\n\n'])[0])

    def rebuild(trial, subset, pad=False):
        games = [[g for j, g in subset if j == i] for i in range(len(databases))]
        if any(not games[i] for i in wanted):
            return
        if pad:
            for i in wanted:
                if len(databases[i]) >= 128:
                    games[i].extend([padding] * (128 - len(games[i])))
        files = [create(trial, i, db) if db else paths[i] for i, db in enumerate(games)]
        replay(trial, cases, files, games)

    # Do not force 128 unrelated games to stay just to keep the index.
    def padded(trial, subset):
        rebuild(trial, subset, pad=True)

    reduced = isolate(t, records, padded)
    if reproduces(t, reduced, rebuild):
        reduced = isolate(t, reduced, rebuild)
    elif reproduces(t, reduced, padded):
        for i in sorted(wanted):
            if len(databases[i]) >= 128:
                n = 128 - sum(j == i for j, _ in reduced)
                if n > 0:
                    print(f"append {n} copies of {padding.pgn!r} to source {i}", flush=True)
    else:
        print("rebuilding lost the failure, repeat the seed with its original edits", flush=True)
    print("reduced questions", *(q.request() for q in cases[:8]), sep="\n", flush=True)
    for i, g in reduced[:12]:
        print("source", i, g.pgn.decode(), flush=True)
    print(f"retained {len(cases)} questions and {len(reduced)} games", flush=True)


def exercise(t, rng, stage, databases, paths):
    for i, (games, db) in enumerate(zip(databases, paths, strict=True)):
        label = f"{stage}-{i}"
        t.verify(label, db, b"".join(g.pgn for g in games), len(games), len(games) >= 128)
    for i in range(len(paths)):
        t.search(f"{stage}-{i}", verbose=False)

    for index in (0, 1, None):
        counts = Counter()
        queries = list(position_questions(rng, databases) if index is None else
                       game_questions(rng, index, databases[index]))
        checked = []
        try:
            lines = answers(t, paths, queries)
            for q, line in zip(queries, lines, strict=True):
                checked.append(q)
                hit = check_answer(q, line, databases)
                t.searches += 1
                if q.method != "games":
                    t.positions += 1
                if not hit:
                    continue
                counts[q.method] += 1
                if q.method == "games":
                    kinds = [s.split("|")[0] for s in q.conditions]
                    for kind in set(kinds):
                        if len(kinds) == 1:
                            counts[kind] += 1
                        if len(set(kinds)) > 1:
                            counts["mixed-" + kind] += 1
                        if kinds.count(kind) > 1:
                            counts["twice-" + kind] += 1
                else:
                    counts[f"sources-{len(q.sources)}"] += 1
                    counts["reused"] += len(set(q.sources)) < len(q.sources)
                    counts["selected"] += q.source != "-"
                    counts["continuation"] += q.san != "-"
                    counts["date"] += q.dates != "-"
                    counts["minimum"] += q.minimum != "-"
                    counts["with-years"] += any(y != "-" for y in q.years)
                    counts["all-limits"] += (q.minimum != "-" and q.dates != "-" and bool(q.years)
                                             and q.source != "-" and q.san != "-")
        except Difference:
            reduce_case(t, databases, checked or queries)
            raise
        print(stage, "positions" if index is None else ["scan", "index"][index], end=" ")
        if index is None:
            required = ("sources-1 sources-2 sources-3 sources-4 reused selected continuation date "
                        "minimum with-years all-limits compare order filtered by-source limits")
            minimum = dict.fromkeys(required.split(), 3)
        else:
            minimum = {prefix + k: 1 for k in KINDS for prefix in ("", "mixed-", "twice-")}
            minimum.update(dict.fromkeys(KINDS, 2))
        coverage(counts, minimum)


def setup(t, rng):
    records = list(collection(rng, 404, 1))
    # These four games have the same displayed row. Only the first two
    # should be paired. Notes are irrelevant, but the site and line matter.
    for site, moves in [("A", "e4 e5"), ("A", "e4 {note} e5"), ("B", "e4 e5"), ("A", "e4 c5")]:
        records.append((f'[Event "Equal"]\n[Site "{site}"]\n[Round "1"]\n[Date "2020.02.29"]\n'
                        f'[White "Ada"]\n[Black "Ben"]\n\n{moves} 1-0\n\n').encode())
    entries = list(map(Entry, read(t, records)))
    shared = entries[:20]
    databases, paths = [], []
    for i, (begin, n) in enumerate([(20, 72), (92, 161), (253, 110), (363, 33)]):
        games = entries[begin:begin+n] + shared + shared[:i+1] + [entries[404+i]]
        rng.shuffle(games)
        databases.append(games)
        paths.append(create(t, i, games))
    return entries, databases, paths


def questions(t, seed):
    rng = random.Random(seed)
    entries, databases, paths = setup(t, rng)
    exercise(t, rng, "original", databases, paths)
    change = t.path / "edit.pgn"
    for stage in ["append", "replace"]:
        for i, games in enumerate(databases):
            new = entries[396 + i + 4*(stage == "replace")]
            change.write_bytes(new.pgn)
            if stage == "append":
                t.save(stage, paths[i], change)
                games.append(new)
            else:
                n = rng.randrange(1, len(games))
                t.save(stage, paths[i], change, str(n))
                games[n-1] = new
        exercise(t, rng, stage, databases, paths)
    require(t.finished == {f"{stage}-{i}" for stage in ("original", "append", "replace")
                           for i in range(4)}, "missing question stage")
    game_counts(entries)
    predicate.cache_clear()

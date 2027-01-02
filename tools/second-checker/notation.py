"""Noncanonical inputs paired with hand-written PGN in the oracle's dialect."""
import math
from collections import Counter
from check import compare
from generated import coverage
from surface import observe, games


def examples():
    yield "notation", "1.e4! e5?! 2. Nf3!! Nc6?? 3.Bb5!? a6? *", "1. e4 $1 e5 $6 2. Nf3 $3 Nc6 $4 3. Bb5 $5 a6 $2 *"
    yield "notation", "e2-e4 e7e5 g1f3 Sb8–c6 ♗b5 a6 *", "1. e4 e5 2. Nf3 Nc6 3. Bb5 a6 *"
    yield "notation", "1. e4 ;line comment\r\n1... e5 *", "1. e4 {line comment} e5 *"
    yield "notation", "1. e4 $00014 $255 () e5 *", "1. e4 $14 $255 e5 *"
    yield "notation", "1. e4 () (1.d4 () d5 (1... Nf6 () 2.c4)) e5 *", "1. e4 (1. d4 d5 (1... Nf6 2. c4)) e5 *"
    yield "notation", "1. e4 (1. d4 (1. c4 c5) d5) 1... e5 *", "1. e4 (1. d4 (1. c4 c5) d5) 1... e5 *"
    yield "notation", "1. e4 {[%zobrist literal] [%zobrist before] text} e5 *", None
    yield "notation", "1. f3 e5 2. g4 Qh4++ 0-1", "1. f3 e5 2. g4 Qh4# 0-1"
    yield "tags", '[Event "contradiction"]\n[Result "1-0"]\n[PlyCount "200"]\n\n1. f3 e5 2. g4 Qh4# 0-1', None
    yield "tags", '[Site "local"]\n[White "a"]\n[White "b"]\n[Result "0-1"]\n\n1. c4 *', None
    tags = """WhiteTitle BlackTitle WhiteElo BlackElo WhiteUSCF BlackUSCF WhiteNA BlackNA WhiteType
              BlackType WhiteTeam BlackTeam EventDate EventSponsor Section Stage Board Opening
              Variation SubVariation ECO NIC Time UTCTime UTCDate TimeControl Termination Annotator Mode PlyCount"""
    yield "tags", "".join(f'[{key} "field {i}"]\n' for i,key in enumerate(tags.split())) + "\n1. d4 *", None
    yield "tags", '\ufeff[Event "Café"]\r\n\r\n1.\te4\te5\t*', '[Event "Café"]\n\n1. e4 e5 *'
    for fen, moves, expected in [
        ("r3k2r/8/8/8/8/8/8/R3K2R b Qk - 47 91", "91... 0-0 92. 0-0-0", "91... O-O 92. O-O-O"),
        ("4k3/8/8/8/8/8/8/4K1R1 w G - 0 1", "1. O-O", "1. O-O"),
        ("4k3/8/8/8/8/8/8/R1K5 w A - 0 1", "1. O-O-O", "1. O-O-O"),
        ("4k3/8/8/8/3P4/8/8/4K3 b - d3 0 7", "7... Kf7", "7... Kf7"),
        ("4k3/8/8/3pP3/8/8/8/4K3 w - d6 0 2", "2. exd6ep", "2. exd6"),
        ("4k3/8/8/8/8/8/8/R3K2R w KQ -", "1. O-O", "1. O-O"),
        ("1r2k3/P7/8/8/8/8/8/4K3 w - - 0 28", "28. axb8=Q+", "28. axb8=Q+"),
        ("4k3/8/8/8/8/8/8/1N2KN2 w - - 0 1", "1. Nbd2", "1. Nbd2"),
        ("4k3/8/8/8/8/1N6/8/1N2K3 w - - 0 1", "1. N1d2", "1. N1d2"),
        ("4k3/8/8/8/8/1N6/8/1N2KN2 w - - 0 1", "1. Nb1d2", "1. Nb1d2"),
    ]:
        head = f'[SetUp "1"]\n[FEN "{fen}"]\n\n'
        yield "fen", head+ moves+" *", head+ expected+" *"


def notation(t):
    tried=Counter()
    for area, source, expected in examples():
        for kind in ("single","complete","export","file"):
            observed = observe(t, "parse", kind, data=source.encode())
            if kind=="single":
                compare(observed.splitlines()[0],"true",source)
                observed = observed.partition("\n")[2]
            games(t, f"{kind} {source}", observed, [expected or source])
            tried[area]+=1
    single=observe(t,"parse","single",data=b"1. e4 note e5 *")
    accepted,report,game=single.split("\n",2)
    compare([accepted, report],["true",'left out skipped text "note"'],"single game with skipped text")
    games(t,"single game with skipped text",game,["1. e4 e5 *"])
    escaped=observe(t,"parse","file",data=b"% extra\n1. e4 {} *\n\n% ignored\n1. d4 *\n")
    compare(escaped.splitlines().count("escaped"),2,"escaped lines")
    games(t,"escaped and empty comment",escaped.replace("escaped\n",""),["1. e4 {} *","1. d4 *"])
    tried["escaped"]+=1
    for raw, expected in [
        (b'[Event "Caf\xe9"]\n\n1. e4 *', '[Event "Café"]\n\n1. e4 *'),
        (b'[Result "1-0"]\n\n1. e4 e5', '[Result "1-0"]\n\n1. e4 e5 1-0'),
    ]:
        games(t, "file", observe(t,"parse","file",data=raw),[expected])
        tried["file"]+=1
    for n in (49999,50000,50001,50111):
        line = ("Nf3 Nf6 Ng1 Ng8 " * (n//4) + " ".join(["Nf3","Nf6","Ng1"][:n%4])+" *")
        observed=observe(t,"parse","single",data=line.encode())
        if n>50000:
            compare(observed,"false\n",f"analysis limit {n}")
        else:
            compare(observed.splitlines()[0],"true",f"analysis length {n}")
            games(t,"single",observed.partition("\n")[2],[line])
        tried["limit"]+=1
    coverage(tried,{"escaped":1,"notation":32,"fen":40,"tags":16,"file":2,"limit":4})


def comments(t):
    shapes = "plan [%csl Ge4,Rd3] [%cal Yb1c3,Ba1a8]"
    commands = "[%clk 0:01:02.30] [%emt 1:02:03.125]"
    bad = "[%clk 0:61:00] [%custom x]"
    for value, score, parsed, cp in [
        ("0.31,23","+0.31","0.31",31),("-0.04","-0.04","-0.04",-4),
        ("#-6,9","#-6","#-6",-1000),("12.34","+12.34","12.34",1000),
    ]:
        note=f"now [%eval {value}]"
        comments=[shapes,commands,note,bad,"[%eval -9.99]"]
        result=observe(t,"readings",*comments).splitlines()
        compare(result,["plan","0 plan","2 now",f"3 {bad}",f"{score} 0:01:02.30 1:02:03.125",
                        f"{parsed} {cp} {math.tanh(0.00184104*cp):.8f}",
                        f"plan {commands} {note} {bad} [%eval -9.99] [%csl Ge4,Rd3] [%cal Yb1c3,Ba1a8]",
                        "Green e4","Red d3","Yellow b1 c3","Blue a1 a8",*comments], "recorded commands")
        row = "1. e4 "+" ".join("{"+s+"}" for s in comments)+" *"
        games(t,"commands",observe(t,"parse","complete",data=row.encode()),[row])
    built=observe(t,"builder","-").splitlines(keepends=True)
    expected="{before} 1. e4 $146 (1. d4) {reply} 1... c5 {[%zobrist before] plan} 2. c3 1-0"
    compare([s.strip() for s in built[:7]],["size 0",
        "rnbqkbnr/pp1ppppp/8/2p5/4P3/2P5/PP1P1PPP/RNBQKBNR b KQkq - 0 2",
        "B22 Sicilian Defense: Alapin Variation","B22 Sicilian Defense: Alapin Variation",
        "[%zobrist before] text [%zobrist literal] [%zobrist before] word","[%zobrist before] word",expected], "builder and opening")
    games(t,"builder","".join(built[7:]),[expected])
    text='[White "Martín, Jean"]\n[WhiteElo "2201"]\n[ECO "B90/03"]\n[Date "????.??.??"]\n[UTCDate "2014-12-01"]\n\n1. e4 *'
    compare(observe(t,"dates-core",text).splitlines(),[
        "2014-12-01 Some(2014) Some(2014) Some(190) Some(2201)",
        '27 Martín, Jean ? 2014-12-01 * ? Some("B90/03") Some("2201") None',
        "false false","true true","false true"],"row, date fallback and player search")


def rules(t):
    expect = ["268435456 255 6","w b 1 0 1","b w 2 7 6"]
    expect.extend(f"{p} {p[0] if p!='Knight' else 'N'} {p}" for p in "Pawn Knight Bishop Rook Queen King".split())
    files="abcdefgh"
    for i in range(64):
        rank,file = divmod(i,8)
        row = "".join(f+str(rank+1) for f in files)
        square = files[file]+str(rank+1)
        bits=255 << (8*rank)
        dark = str((rank+file)%2==0).lower()
        expect.append(f"{square} {square} {file} {rank} {i} {1<<i} {1<<i} {bits} a{rank+1} h{rank+1} 8 {dark} true {bits-(1<<i)} true 64 {row}")
    legal=sorted([f"{f}2{f}{r}" for f in files for r in (3,4)]+["b1a3","b1c3","g1f3","g1h3"])
    after="rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR"
    rooks = 129*(1+2**56)
    expect.extend(["8/8/8/8/8/8/8/8",f"7n/8/8/8/8/8/8/Q7 q7/8/8/8/8/8/8/7N {2**63+1} {2**63} 1 0 (White, Queen)",
                   "7n/8/8/8/8/8/8/8"," ".join(legal),
                   f"rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w {rooks} 0 1 None {2**20+2**28}",
                   f"{after} b {rooks} 0 1 {after} b KQkq - {after} w KQkq - 1 2",
                   "4k3/8/8/8/8/8/8/4K3 w - - 62 200","4k3/8/8/8/8/8/8/4K3 w - - 0 1",
                   "4k3/8/8/8/8/8/8/4K3 b - - 4 9",
                   "r3k2r/8/8/8/3P4/8/8/R3K2R b Qk d3 0 43 r3k2r/8/8/8/3P4/8/8/R3K2R b [false, true, true, false] d3",
                   "r3k2r/8/8/8/3P4/8/8/R3K2R w Kq - 0 1"])
    actual=observe(t,"rules","-").splitlines()
    compare(len(actual),len(expect),"board observations")
    for n,(got,want) in enumerate(zip(actual,expect,strict=True)):
        compare(got,want,f"board {n}")
    tried=Counter(squares=64)
    for fen,move,info in [
        ("4k3/8/8/8/8/8/8/R3K2R w KQ - 13 40","O-O","O-O O-O e1g1 e1g1 O-O King None false Some(KingSide) g1 -"),
        ("4k3/8/8/8/8/8/8/R3K2R w KQ - 13 40","O-O-O","O-O-O O-O-O e1c1 e1c1 O-O-O King None false Some(QueenSide) c1 -"),
        ("4k3/8/8/3pP3/8/8/8/4K3 w - d6 0 2","exd6","exd6 exd6 e5d6 e5d6 exd6 Pawn Some(Pawn) true None - d6"),
        ("1r2k3/P7/8/8/8/8/8/4K3 w - - 0 28","axb8=Q+","axb8=Q+ axb8=Q a7b8q a7b8q axb8=Q Pawn Some(Rook) false None - -"),
    ]:
        source=f'[FEN "{fen}"]\n\n{move} *'
        observed=observe(t,"position",source).splitlines()
        compare(observed,[info,"true false false false [+]" if move.endswith("+") else "false false false false []","None None *"],move)
        tried["special"]+=1
    for source, status, ending in [
        ("1. f3 e5 2. g4 Qh4# *","true true false false [#]","Checkmate { winner: Black }"),
        ('[FEN "7k/5Q2/6K1/8/8/8/8/8 b - - 0 1"]\n\n*',"false false true false []","Stalemate"),
        ('[FEN "4k3/8/8/8/8/8/8/4K3 w - - 0 1"]\n\n*',"false false false true []","InsufficientMaterial"),
        ('[FEN "4k3/8/8/8/8/8/8/R3K3 w - - 100 52"]\n\n*',"false false false false []","FiftyMoves"),
        ("Nf3 Nf6 Ng1 Ng8 Nf3 Nf6 Ng1 Ng8 *","false false false false []","Repetition"),
    ]:
        result="0-1" if ending.startswith("Checkmate") else "1/2-1/2"
        compare(observe(t,"position",source).splitlines()[-2:],[status,f"Some({ending}) Some({ending}) {result}"],ending)
        tried["endings"]+=1
    coverage(tried,{"squares":64,"special":4,"endings":5})

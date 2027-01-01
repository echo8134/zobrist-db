"""One small opening book with dated main lines, transpositions and analysis."""
from check import compare, require
from surface import observe


def studies(t):
    # Date intervals overlap. In particular late May need not follow a
    # game from an unknown day in May, or one from an unknown month.
    rows = [
        ("2019.??.??","A","B","1-0","1. e4 c5 (1... e5 2. Nf3) 2. c3"),
        ("2020.05.??","A","B","0-1","1. e4 c5 2. c3"),
        ("2020.05.05","A","C","1/2-1/2","1. e4 c5 2. Nc3"),
        ("2020.??.??","C","A","0-1","1. e4 c5 2. Nf3"),
        ("2021.01.01","C","A","1-0","1. e4 c5 2. Nf3"),
        ("????.??.??","A","D","1/2-1/2","1. e4 c5"),
        ("2022.??.??","A","B","1-0","1. e4 c5 2. c3"),
        *((f"2024.01.0{i}","A","B","1-0","1. e4 c5 2. c3") for i in range(1,8)),
        ("2025.10.10","B","D","1-0","1. Nf3 Nf6 2. Ng1 Ng8 3. d4"),
        ("2026.01.01","B","C","0-1","1. e4"),
    ]
    records=[]
    for i,(date,w,b,result,moves) in enumerate(rows,1):
        tags=dict(Event=f"Book {i}",White=w,Black=b,Date=date,Result=result,
                  GameURL=f"https://example.org/{i}",Source="generated",SourceURL="https://example.org",
                  License="CC0",LicenseURL="https://example.org/license")
        records.append(("".join(f'[{k} "{v}"]\n' for k,v in tags.items())+f"\n{moves} {result}\n\n").encode())
    a,b=t.path/"first.pgn",t.path/"second.pgn"
    a.write_bytes(b"".join(records[:9]))
    b.write_bytes(b"".join(records[7:]))
    path=t.path/"reference.zobrist"
    compare(observe(t,"reference-build",path,a,b),"(16, 2)\n","duplicate reference games")
    t.verify("reference",path,b"".join(records),16,False)
    t.search("reference",verbose=False)

    def latest(numbers):
        return [f"latest {n} {rows[n-1][0]} {rows[n-1][3]}" for n in numbers]

    black = ["side 2/1/0/1/2021",
             "opening Sicilian Defense 2/1/0/1/2021 2:1. e4 c5 3:1. e4 c5 2. Nf3",
             "variation - 2/1/0/1/2021 2:1. e4 c5",*latest([5,4])]
    expected = [
        "side 12/9/2/1/2024",
        "opening Sicilian Defense 12/9/2/1/2024 2:1. e4 c5 3:1. e4 c5 2. c3",
        "variation Alapin Variation 10/9/0/1/2024 3:1. e4 c5 2. c3",
        "variation Closed 1/0/1/0/2020 3:1. e4 c5 2. Nc3",
        "variation - 1/0/1/0/0 2:1. e4 c5",
        *latest([14,13,12,11,10,9,8,7,3,2]),*black,
        "side 3/1/1/1/2020",
        "opening Sicilian Defense 3/1/1/1/2020 2:1. e4 c5 3:1. e4 c5 2. c3",
        "variation Alapin Variation 2/1/0/1/2020 3:1. e4 c5 2. c3",
        "variation Closed 1/0/1/0/2020 3:1. e4 c5 2. Nc3",*latest([3,2,1]),*black,
        "NoEarlierGame","Known","new 2 2. Nc3 1 1 2019.??.??","new 2 2. Nf3 1 1 2019.??.??",
        "Known","Undated",*(["Known"]*8),"new 4 3. d4 13 14 2024.01.07","Known",
        "sets 4 7",
    ]
    for moves in ["Nf3,d4,e4","c5,e5","Nc3,Nf3,c3","","Nf3","","",None]:
        expected.append(f"repertoire {str(moves is not None).lower()} {moves or '-'} {moves or ''}")
    for count in (10,10,1,2,2):
        expected.extend(["reference 16 16 15","reference 15 14 14",f"reference 14 13 {count}"])
    actual=observe(t,"studies",path).splitlines()
    compare(len(actual),len(expected),"study observations")
    for n,(got,want) in enumerate(zip(actual,expected,strict=True)):
        compare(got,want,f"study row {n}")
    require(len(expected)==72,"short study checks")
    t.searches += 2+16+10+15
    print("preparations=2 novelties=16 repertoire=10 reference-counts=15",flush=True)

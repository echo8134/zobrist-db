"""Questions whose answers depend on order, runs and changes in material."""
from collections import Counter
import itertools
from struct import pack, pack_into, unpack_from
from zlib import crc32

from check import compare, require
from generated import coverage, read
from questions import COLUMNS, Entry, Question, answers, check_answer, create


def remove_index(path):
    # A v6 state ends in its optional index directory. Leave the old index
    # bytes unreachable, as after a write which drops an index.
    data = bytearray(path.read_bytes())
    at, size = unpack_from("<QI",data,12)
    require(unpack_from("<I",data,at+48)==(1,) and len(data)==at+size+32, "unexpected indexed fixture")
    pack_into("<I",data,at+48,0)
    size-=16
    place=pack("<QII",at,size,crc32(data[at:at+size]))
    data[12:28]=place
    path.write_bytes(data[:at+size]+bytes(16)+place)


def sequences(t):
    deck = [
        # A knight captured by a promoting pawn changes sides in one ply.
        ("4k3/8/8/8/8/8/4K1p1/7N b - - 0 1","gxh1=N Kf3 Kf7 Ke4"),
        ("4k3/8/8/8/8/8/4K1p1/7N b - - 0 1","gxh1=B Kd3 Kd7"),
        # The same material returns after one intervening ply or more.
        ("r3k3/1PP5/8/8/8/8/8/4K3 w - - 0 1","b8=N Rxb8 c8=N Rxc8 Kd2"),
        ("r3k3/1PP5/8/8/8/8/8/4K3 w - - 0 1","b8=N Ra7 c8=N Rc7"),
        ("r3k3/1PP5/8/8/8/8/8/4K3 w - - 0 1","b8=N Rxb8 Kd2 Rc8 Kd3"),
    ]
    records=[]
    for i in range(633):
        if i<480:
            fen=""
            moves=["e4 e5 Nf3","d4 d5 c4","Nf3 Nf6 Ng1 Ng8 c4"][i%3]
        else:
            start,moves=deck[i%len(deck)]
            fen=f'[FEN "{start}"]\n[SetUp "1"]\n'
        result=["1-0","0-1","1/2-1/2","*"][i%4]
        records.append((f'[Event "Event {i:03}"]\n[White "W{i:03}"]\n[Black "B{632-i:03}"]\n'
                        f'[Date "{1900+i//300}.{1+i//28%10:02}.{1+i%28:02}"]\n'
                        f'[WhiteElo "{1800+i}"]\n[BlackElo "{2550-i}"]\n[ECO "C{i%100:02}"]\n'
                        f'{fen}\n{moves} {{note {i}}} {result}\n\n').encode())
    games=list(map(Entry,read(t,records)))
    path=create(t,"runs",games)
    queries=[]
    for column,desc,page in itertools.product(COLUMNS,[False,True],range(1,6)):
        queries.append(("positions",Question("order",(0,),column,desc,page)))
        queries.append(("lists",Question("games",(0,),column,desc,page,("years|1900:1902",))))
    for white,black in [(1,0),(0,1),(2,0),(0,0)]:
        def material(run,reverse):
            return f"material|0:1,0:1,0:1,{white}:{white},0:2|0:1,0:1,0:1,{black}:{black},0:2|-|{reverse}|{run}"
        for run,reverse in itertools.product(range(1,7),(0,1)):
            for extra in [(),("results|0-1|1-0",),(material(1,1),"years|1901:1902")]:
                queries.append(("consecutive",Question("games",(0,),"number",False,1,(material(run,reverse),*extra))))
    tried=Counter()
    for mode in ("indexed","scan"):
        if mode=="scan":
            remove_index(path)
        t.verify(mode,path,b"".join(records),len(records),mode=="indexed",missing_index=mode=="scan")
        t.search(mode,verbose=False)
        lines=answers(t,[path],[q for _,q in queries])
        for (area,q),line in zip(queries,lines,strict=True):
            if check_answer(q,line,[games]):
                tried[f"{mode}-{area}"]+=1
                t.searches+=1
    coverage(tried,{f"{mode}-{area}":n for mode in ("indexed","scan") for area,n in
                    [("lists",70),("positions",70),("consecutive",48)]})

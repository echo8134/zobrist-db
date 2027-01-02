//! Translate the checker's tab-delimited requests. No source PGN or answers here.
use super::*;
use std::ops::RangeInclusive;
use std::str::FromStr;
use zobrist_store::{BishopSquares, PgnGameRow};

fn number<T: FromStr>(s: &str) -> T {
    s.parse().ok().expect("bad query field")
}

fn range<T: FromStr>(s: &str) -> RangeInclusive<T> {
    let (a, b) = s.split_once(':').unwrap();
    number(a)..=number(b)
}

fn name(s: &str) -> Name {
    match s.split_at(1) {
        ("=", text) => Name::Whole(text.into()),
        ("~", text) => Name::Part(text.into()),
        _ => panic!("name"),
    }
}

fn material(s: &str) -> SideMaterial {
    let mut fields = s.split(',').map(range);
    let mut next = || fields.next().unwrap();
    SideMaterial {
        queens: next(),
        rooks: next(),
        bishops: next(),
        knights: next(),
        pawns: next(),
    }
}

fn parse(s: &str) -> Condition {
    let f: Vec<_> = s.split('|').collect();
    match f[0] {
        "player" => Condition::Player(name(f[1])),
        "white" => Condition::White(name(f[1])),
        "black" => Condition::Black(name(f[1])),
        "pair" => Condition::Pair(name(f[1]), name(f[2])),
        "event" => Condition::Event(name(f[1])),
        "years" => Condition::Years(range(f[1])),
        "codes" => Condition::Codes(range(f[1])),
        "results" => Condition::Results(f[1..].iter().map(|s| s.to_string()).collect()),
        "both" | "one" | "average" => Condition::Ratings(
            match f[0] {
                "one" => RatedPlayers::One,
                "both" => RatedPlayers::Both,
                _ => RatedPlayers::Average,
            },
            range(f[1]),
        ),
        "annotations" => Condition::Annotations(AnnotationQuery {
            text: f[1].into(),
            kinds: f[2]
                .chars()
                .map(|k| match k {
                    'c' => AnnotationKind::Comment,
                    'v' => AnnotationKind::Variation,
                    's' => AnnotationKind::Shape,
                    'n' => AnnotationKind::Novelty,
                    _ => panic!("annotation"),
                })
                .collect(),
            symbols: f[3]
                .split_terminator(',')
                .map(|s| AnnotationSymbol(number(s)))
                .collect(),
        }),
        "placement" => Condition::Placement(PlacementQuery {
            pieces: number(f[1]),
            exact: f[2] == "1",
            reversed: f[3] == "1",
        }),
        "material" => Condition::Material(MaterialQuery {
            white: material(f[1]),
            black: material(f[2]),
            bishops: match f[3] {
                "same" => Some(BishopSquares::Same),
                "opposite" => Some(BishopSquares::Opposite),
                "-" => None,
                _ => panic!("bishops"),
            },
            reversed: f[4] == "1",
            positions: number(f[5]),
        }),
        _ => panic!("unknown condition {s}"),
    }
}

fn row(out: &mut impl Write, r: &PgnGameRow) {
    write!(
        out,
        "\t{}|{}|{}|{}|{}|{}|{}|{}|{}",
        r.number,
        r.white,
        r.black,
        r.result,
        r.date,
        r.event,
        r.eco.as_deref().unwrap_or("-"),
        r.white_elo.as_deref().unwrap_or("-"),
        r.black_elo.as_deref().unwrap_or("-")
    )
    .unwrap();
}

pub fn ask(paths: &[String]) {
    let db: Vec<_> = paths
        .iter()
        .map(|s| Database::open(Path::new(s)).unwrap())
        .collect();
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines().map(Result::unwrap) {
        let f: Vec<_> = line.split('\t').collect();
        let mut sources: Vec<_> = f[1]
            .split(',')
            .map(|i| db[number::<usize>(i)].clone())
            .collect();
        let sort = number(f[2]);
        let descending = f[3] == "1";
        let page = NonZeroUsize::new(number(f[4]));
        if f[0] == "games" {
            let conditions = f[5..].iter().map(|s| parse(s)).collect();
            let list = sources[0]
                .query(
                    &GameQuery {
                        conditions,
                        sort,
                        descending,
                    },
                    page,
                )
                .unwrap();
            write!(out, "{}", list.total).unwrap();
            for r in list.rows {
                row(&mut out, &r);
            }
        } else {
            let page = page.unwrap();
            let target = number::<WrittenPosition>(f[5])
                .check(CastlingRules::Standard, &[])
                .unwrap();
            let q = PositionQuery {
                target,
                source: (f[6] != "-").then(|| number(f[6])),
                san: (f[7] != "-").then(|| f[7].into()),
                years: f[8]
                    .split(',')
                    .map(|s| (s != "-").then(|| range(s)))
                    .collect(),
                dates: (f[9] != "-").then(|| range(f[9])),
                minimum_rating: (f[10] != "-").then(|| number(f[10])),
                order: GameOrder {
                    column: sort,
                    descending,
                },
            };
            let san = q.san.as_deref();
            let list = match f[0] {
                "order" => Database::position_games(&sources, &q, page),
                "compare" => Database::compare_position(&sources, &q.target, q.source, san, page),
                "filtered" => Database::compare_position_filtered(
                    &sources,
                    &q.target,
                    q.source,
                    san,
                    page,
                    q.years[0].as_ref(),
                ),
                "by-source" => Database::compare_position_by_source(
                    &sources,
                    &q.target,
                    q.source,
                    san,
                    page,
                    |i| q.years[i].as_ref(),
                ),
                "limits" => sources[0].compare_position_with_limits(
                    &q.target,
                    page,
                    q.dates.clone(),
                    q.minimum_rating,
                ),
                _ => panic!("position request"),
            }
            .unwrap();
            write!(out, "{}", list.total).unwrap();
            for m in list.moves {
                let word = match m.played {
                    Move::Null => u16::MAX,
                    Move::Legal(m) => {
                        u16::from(m.from().index())
                            + 64 * u16::from(m.to().index())
                            + 4096 * m.promotion().map_or(0, |p| p as u16)
                    }
                };
                write!(out, "\t{}:{word}", m.san).unwrap();
                for cell in m.cells {
                    if let Some(c) = cell {
                        write!(
                            out,
                            "|{}:{}:{}:{}:{}",
                            c.san, c.games, c.white_wins, c.draws, c.black_wins
                        )
                        .unwrap();
                    } else {
                        write!(out, "|-").unwrap();
                    }
                }
            }
            if f[0] == "order" {
                // Also ask for games the query may have excluded.
                for (i, db) in sources.iter().enumerate() {
                    for n in [1, db.game_count()] {
                        let found = Database::position_game_page(&sources, &q, (i, n)).unwrap();
                        write!(out, "\t{i}:{n}:{}", found.map_or(0, NonZeroUsize::get)).unwrap();
                    }
                }
            }
            for game in list.rows {
                row(&mut out, &game.row);
                write!(out, "|{}|{}", game.ply, game.san.as_deref().unwrap_or("-")).unwrap();
                for (i, n) in game.origins {
                    write!(out, "|{i}:{n}").unwrap();
                    if f[0] == "order" {
                        let found = Database::position_game_page(&sources, &q, (i, n)).unwrap();
                        write!(out, ":{}", found.map_or(0, NonZeroUsize::get)).unwrap();
                    }
                }
            }
        }
        writeln!(out).unwrap();
    }
    out.flush().unwrap();
}

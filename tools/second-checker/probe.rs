//! Built as an example in a disposable copy of the exact library revision.
//! Only emits observations. This process never receives the expected answers.
#[path = "probe/edit.rs"]
mod edit;
#[path = "probe/files.rs"]
mod files;
#[path = "probe/notation.rs"]
mod notation;
#[path = "probe/questions.rs"]
mod questions;
#[path = "probe/rules.rs"]
mod rules;
#[path = "probe/studies.rs"]
mod studies;

use std::io::{self, BufRead, Write};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::{env, fs::File};
use zobrist_core::game::{AnnotationSymbol, Game, Line, MainLine, Move};
use zobrist_core::pgn::{self, Entry};
use zobrist_core::rules::{CastlingRules, ChessPosition, Fault, WrittenMove, WrittenPosition};
use zobrist_store::{
    AnnotationKind, AnnotationQuery, Condition, Database, DatabaseWriter, GameColumn, GameKey,
    GameOrder, GameQuery, MaterialQuery, Name, NameColumn, NameKind, NameQuery, OpenError,
    PendingWrite, PgnBatch, PlacementQuery, PositionQuery, RatedPlayers, SideMaterial,
    add_pgn_game, append_database_game, back_up_database, copy_games, list_pgn_games,
    read_listed_pgn_games, replace_database_game, upgrade_database,
};

fn dump_line(out: &mut impl Write, line: &Line) -> io::Result<()> {
    let mut adjacent = false;
    for node in line.nodes() {
        for note in node.comments_before() {
            // Between adjacent moves, order alone cannot distinguish a
            // comment on this move from one after the preceding move.
            if adjacent {
                write!(out, "before ")?;
            }
            writeln!(out, "{note:?}")?;
        }
        adjacent = node.variations().is_empty();
        match node.played() {
            Move::Null => writeln!(out, "--")?,
            Move::Legal(m) => {
                write!(out, "{}{}", m.from(), m.to())?;
                if let Some(piece) = m.promotion() {
                    write!(out, "{}", piece.letter().to_ascii_lowercase())?;
                }
                writeln!(out)?;
            }
        }
        for symbol in node.annotation_symbols() {
            writeln!(out, "${}", symbol.0)?;
        }
        for note in node.comments_after() {
            writeln!(out, "{note:?}")?;
        }
        for branch in node.variations() {
            writeln!(out, "(")?;
            dump_line(out, branch)?;
            writeln!(out, ")")?;
        }
    }
    Ok(())
}

fn emit(game: &Game, mut out: impl Write) {
    let pos = game.start_position();
    writeln!(out, "{}", pos.castling_rules() == CastlingRules::Chess960).unwrap();
    writeln!(out, "{}", pos.written()).unwrap();
    let tags: Vec<_> = game.tags().iter().map(|t| (&t.name, &t.value)).collect();
    writeln!(out, "{tags:?}\n{}", game.result()).unwrap();
    match game.main_line() {
        MainLine::Empty { comments } => {
            for note in comments {
                writeln!(out, "{note:?}").unwrap();
            }
        }
        MainLine::Moves(line) => dump_line(&mut out, line).unwrap(),
    }
    writeln!(out, "end").unwrap();
}

fn dump(path: &Path, missing_index: bool) {
    let mut db = Database::open(path).unwrap();
    db.verify().unwrap();
    if missing_index {
        assert!(matches!(db.verify_index(), Err(OpenError::Damaged)));
    } else {
        db.verify_index().unwrap();
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut by_number = db.clone();
    let mut count = 0;
    for game in db.games().unwrap() {
        let game = game.unwrap();
        count += 1;
        let number = NonZeroU64::new(count).unwrap();
        assert_eq!(
            by_number.game(number).unwrap().as_ref(),
            Some(&game),
            "game {count} by number"
        );
        emit(&game, &mut out);
    }
    out.flush().unwrap();
    assert_eq!(count, db.game_count());
}

fn condition(q: &str) -> Condition {
    let any = SideMaterial {
        queens: 0..=64,
        rooks: 0..=64,
        bishops: 0..=64,
        knights: 0..=64,
        pawns: 0..=64,
    };
    match q {
        "player" => Condition::Player(Name::Whole("Ada".into())),
        "accent" => Condition::Player(Name::Part("muller".into())),
        "average" => Condition::Ratings(RatedPlayers::Average, 2000..=2400),
        "two-queens" => Condition::Material(MaterialQuery {
            white: SideMaterial {
                queens: 2..=64,
                ..any.clone()
            },
            black: any,
            bishops: None,
            reversed: false,
            positions: NonZeroUsize::MIN,
        }),
        "promoted" => Condition::Placement(PlacementQuery {
            pieces: "Q7/8/8/8/8/8/8/3Q4".parse().unwrap(),
            exact: false,
            reversed: false,
        }),
        "shape" | "novelty" => Condition::Annotations(AnnotationQuery {
            kinds: vec![if q == "shape" {
                AnnotationKind::Shape
            } else {
                AnnotationKind::Novelty
            }],
            ..Default::default()
        }),
        "year" => Condition::Years(2014..=2024),
        "rating" => Condition::Ratings(RatedPlayers::Both, 2000..=2400),
        "one" => Condition::Ratings(RatedPlayers::One, 2000..=2400),
        "result" => Condition::Results(vec!["1-0".into()]),
        "eco" => Condition::Codes(190..=302),
        "material" => Condition::Material(MaterialQuery {
            white: SideMaterial {
                queens: 0..=0,
                ..any.clone()
            },
            black: any,
            bishops: None,
            reversed: false,
            positions: NonZeroUsize::MIN,
        }),
        "placement" => Condition::Placement(PlacementQuery {
            pieces: "8/8/8/2p5/4P3/8/8/8".parse().unwrap(),
            exact: false,
            reversed: false,
        }),
        "note" => Condition::Annotations(AnnotationQuery {
            text: "clue".into(),
            ..Default::default()
        }),
        "variation" => Condition::Annotations(AnnotationQuery {
            kinds: vec![AnnotationKind::Variation],
            ..Default::default()
        }),
        "symbol" => Condition::Annotations(AnnotationQuery {
            symbols: vec![AnnotationSymbol(6)],
            ..Default::default()
        }),
        _ => panic!("unknown condition {q}"),
    }
}

fn search(path: &Path) {
    let mut db = Database::open(path).unwrap();
    for q in io::stdin().lock().lines().map(Result::unwrap) {
        let mut moves = Vec::new();
        let mut numbers = Vec::new();
        let total;
        if let Some((kind, fen)) = q.split_once(' ') {
            let mode = match kind {
                "std" => CastlingRules::Standard,
                "960" => CastlingRules::Chess960,
                _ => panic!("unknown variant"),
            };
            let pos = fen
                .parse::<WrittenPosition>()
                .unwrap()
                .check(mode, &[Fault::TooManyPieces])
                .unwrap();
            let first = db.search_position(&pos, None, NonZeroUsize::MIN).unwrap();
            total = first.games.total;
            assert!(total <= db.game_count() as usize);
            numbers.extend(first.games.rows.iter().map(|r| r.number));
            for page in 2..=total.div_ceil(100) {
                let more = db
                    .search_position(&pos, None, NonZeroUsize::new(page).unwrap())
                    .unwrap();
                assert_eq!(first.moves, more.moves);
                assert_eq!(more.games.total, total);
                numbers.extend(more.games.rows.iter().map(|r| r.number));
            }
            for m in first.moves {
                moves.push((m.san, [m.games, m.white_wins, m.draws, m.black_wins]));
            }
        } else {
            let conditions = if q == "combined" {
                ["player", "year", "note"].map(condition).to_vec()
            } else {
                vec![condition(&q)]
            };
            let list = db
                .query(
                    &GameQuery {
                        conditions,
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            total = list.total;
            numbers.extend(list.rows.iter().map(|r| r.number));
        }
        println!("{q}\t{total} {numbers:?} {moves:?}");
    }
}

fn one(pgn: &str) -> Game {
    pgn::read_single_game(&std::fs::read(pgn).unwrap())
        .unwrap()
        .game
}

// Read the entire list, then ask for all selected games in reverse order.
fn listed(path: &Path) {
    let (rows, problems, version) = list_pgn_games(path).unwrap();
    assert_eq!(problems, 0);
    let numbers: Vec<_> = (1..=rows.len() as u64)
        .rev()
        .map(|n| NonZeroU64::new(n).unwrap())
        .collect();
    let games = read_listed_pgn_games(path, &version, &numbers).unwrap();
    assert_eq!(rows.len(), games.len());
    let mut out = io::BufWriter::new(io::stdout().lock());
    for (row, selected) in rows.iter().zip(games.iter().rev()) {
        let game = selected.as_ref().unwrap();
        assert_eq!(game.tags().len(), 1);
        assert!(matches!(game.main_line(), MainLine::Empty { comments } if comments.is_empty()));
        assert_eq!(
            game.start_position().written().to_string(),
            WrittenPosition::start().to_string()
        );
        writeln!(
            out,
            "{} {} {} {}",
            row.number,
            row.event,
            game.tag("Event").unwrap(),
            game.result()
        )
        .unwrap();
    }
    out.flush().unwrap();
}

// The input for these pages has plain ASCII fields with no tabs.
fn pages(path: &Path, question: &str, page_count: usize) {
    let mut db = Database::open(path).unwrap();
    let comments = Condition::Annotations(AnnotationQuery {
        kinds: vec![AnnotationKind::Comment],
        ..Default::default()
    });
    let (conditions, sort, descending) = match question {
        "all" => (vec![], GameColumn::Number, false),
        "ties" => (vec![], GameColumn::White, false),
        "reverse" => (vec![comments], GameColumn::White, true),
        "year" => (
            vec![Condition::Years(2024..=2024), comments],
            GameColumn::Number,
            false,
        ),
        "comments" => (vec![comments], GameColumn::Number, false),
        _ => panic!("unknown page request"),
    };
    let query = GameQuery {
        conditions,
        sort,
        descending,
    };
    for i in 0..=page_count {
        let list = db.query(&query, NonZeroUsize::new(i)).unwrap();
        println!("page {i} {} {}", list.total, list.rows.len());
        for r in list.rows {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                r.number,
                r.white,
                r.black,
                r.result,
                r.date,
                r.event,
                r.eco.unwrap_or_default(),
                r.white_elo.unwrap_or_default(),
                r.black_elo.unwrap_or_default()
            );
        }
    }
}

fn report(path: &Path, tags: bool) {
    pgn::read_games(File::open(path).unwrap(), |entry| {
        let Entry::Game {
            number,
            problem,
            game,
            ..
        } = entry
        else {
            panic!("unexpected text")
        };
        println!(
            "{} {:?} {}",
            number,
            problem.map(|p| p.reason),
            game.counts().main_line_moves
        );
        if tags {
            for tag in game.tags() {
                assert!(tag.value.bytes().all(|b| b == b'x'));
                println!("{} {}", tag.name, tag.value.len());
            }
        }
    })
    .unwrap();
}

fn comparison(paths: &[String], target: ChessPosition) {
    let sources: Vec<_> = paths
        .iter()
        .map(|p| Database::open(Path::new(p)).unwrap())
        .collect();
    for page in 1.. {
        let found = Database::compare_position(
            &sources,
            &target,
            None,
            None,
            NonZeroUsize::new(page).unwrap(),
        )
        .unwrap();
        println!("page {page} {}", found.total);
        for game in found.rows {
            println!("{} {:?} {:?}", game.ply, game.origins, game.san);
        }
        if page * 100 >= found.total {
            break;
        }
    }
}

fn main() {
    let args: Vec<_> = env::args().collect();
    let command = args[1].as_str();
    if command == "identity" {
        println!("{}", env!("CHECKED_REVISION"));
        return;
    }
    let path = Path::new(&args[2]);
    match command {
        "edit" => return edit::run(&args[2..]),
        "studies" => return studies::run(path),
        "reference-build" => {
            println!(
                "{:?}",
                zobrist_store::build_reference(
                    &args[3..].iter().map(Into::into).collect::<Vec<_>>(),
                    path
                )
                .unwrap()
            );
            return;
        }
        "rules" => return rules::board(),
        "position" => return rules::state(&args[2]),
        "readings" => return notation::readings(&args[2..]),
        "parse" => return notation::parse(&args[2]),
        "builder" => return notation::build(),
        "dates-core" => return notation::dates(&args[2]),
        "file" => return files::change(path, &args[3..]),
        "keys" => return files::download(path, &args[3..]),
        "import-task" => return files::import(path, &args[3..]),
        "resume" => return files::resume(path, &args[3]),
        "navigate" => return edit::navigate(&args[2]),
        "questions" => return questions::ask(&args[2..]),
        "import" => {
            let report = zobrist_store::import_pgn(Path::new(&args[3]), path, |_| Ok(())).unwrap();
            println!(
                "{} {} {} {} {}",
                report.games,
                report.main_line_moves,
                report.variations,
                report.comments,
                report.problems
            );
            return;
        }
        "export-file" => {
            let mut db = Database::open(path).unwrap();
            let report =
                zobrist_store::export_pgn(&mut db, Path::new(&args[3]), &PendingWrite::default())
                    .unwrap();
            println!("{} {}", report.games, report.problems);
            return;
        }
        "pgn" => {
            let saved = add_pgn_game(path, &one(&args[3]), None).unwrap();
            assert_eq!(saved, (NonZeroU64::MIN, None));
        }
        "create" => {
            let mut writer = DatabaseWriter::create(path).unwrap();
            pgn::read_complete_games(File::open(&args[3]).unwrap(), |entry| {
                let Entry::Game {
                    number,
                    game,
                    problem,
                    left_out,
                    ..
                } = entry
                else {
                    panic!("unexpected PGN entry");
                };
                assert!(
                    problem.is_none() && left_out.is_empty(),
                    "game {number}: {problem:?} {left_out:?}"
                );
                writer.push(&game).unwrap();
            })
            .unwrap();
            writer.finish().unwrap();
        }
        "locked" => {
            let result = append_database_game(path, &one(&args[3]));
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
            println!("locked");
            return;
        }
        "append" | "replace" => {
            let mut db = Database::open(path).unwrap();
            let game = one(&args[3]);
            let (stored, expected) = if command == "append" {
                (
                    append_database_game(path, &game).unwrap(),
                    db.game_count() + 1,
                )
            } else {
                let n = args.get(4).map_or(NonZeroU64::MIN, |s| s.parse().unwrap());
                let held = db.game(n).unwrap().unwrap();
                (
                    replace_database_game(path, db.id(), n, &game, &held).unwrap(),
                    n.get(),
                )
            };
            assert_eq!(stored.database, db.id());
            assert_eq!(stored.number, expected);
            assert!(stored.sync_error.is_none(), "sync error");
        }
        "backup" | "upgrade" => {
            let task = PendingWrite::default();
            if command == "backup" {
                let n = back_up_database(path, Path::new(&args[3]), &task).unwrap();
                assert_eq!(Database::open(path).unwrap().game_count(), n);
            } else {
                upgrade_database(path, &task).unwrap();
            }
            task.finish();
        }
        "dump" => return dump(path, false),
        "scan-dump" => return dump(path, true),
        "history" => {
            let db = Database::open(path).unwrap();
            println!("{:x}", u128::from_le_bytes(db.id().0));
            for save in db.saves() {
                let (time, count) = save.unwrap();
                println!("{count}:{time}");
            }
            return;
        }
        "batch" => {
            let mut batch = PgnBatch::new().unwrap();
            pgn::read_complete_games(File::open(&args[3]).unwrap(), |entry| {
                let Entry::Game {
                    game,
                    problem: None,
                    ..
                } = entry
                else {
                    panic!("bad batch game")
                };
                batch.push_game(&game).unwrap();
            })
            .unwrap();
            let id = Database::open(path).unwrap().id();
            let report = batch
                .add_new_to_database(
                    path,
                    Some(id),
                    GameKey(&[("Event", |s| Some(s.into()))]),
                    |_| Ok(()),
                )
                .unwrap();
            println!("{} {} {}", report.added, report.skipped, report.left_out);
            return;
        }
        "copy" | "download" => {
            let report = if command == "copy" {
                let games: Vec<_> = Database::open(Path::new(&args[3]))
                    .unwrap()
                    .games()
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                copy_games(&games, path, &PendingWrite::default()).unwrap()
            } else {
                let mut batch = PgnBatch::new().unwrap();
                for pgn in &args[3..] {
                    batch.push(pgn).unwrap();
                }
                let id = Database::open(path).unwrap().id();
                batch
                    .add_new_to_database(
                        path,
                        Some(id),
                        GameKey(&[("Site", |s| Some(s.into()))]),
                        |_| Ok(()),
                    )
                    .unwrap()
            };
            println!("{} {} {}", report.added, report.skipped, report.left_out);
            return;
        }
        "players" => {
            let db = Database::open(path).unwrap();
            let query = NameQuery {
                kind: NameKind::Player,
                find: String::new(),
                sort: NameColumn::Name,
                descending: false,
            };
            let list = db.names(&query, NonZeroUsize::MIN, &[]).unwrap();
            println!("{}", list.total);
            for name in list.rows {
                println!("{} {} {:?}", name.name, name.games, name.years);
            }
            return;
        }
        "dates" => {
            let sources = [Database::open(path).unwrap()];
            for minimum_rating in [1000, 2000] {
                let query = PositionQuery {
                    minimum_rating: Some(minimum_rating),
                    order: GameOrder {
                        column: GameColumn::Date,
                        descending: false,
                    },
                    ..PositionQuery::default()
                };
                let list = Database::position_games(&sources, &query, NonZeroUsize::MIN).unwrap();
                let numbers: Vec<_> = list.rows.iter().map(|r| r.row.number).collect();
                println!("{} {numbers:?}", list.total);
            }
            return;
        }
        "novelties" => {
            let mut db = Database::open(path).unwrap();
            let game = db.game(NonZeroU64::MIN).unwrap().unwrap();
            println!(
                "{:?}",
                db.novelties(&[game], &Default::default()).unwrap().unwrap()
            );
            return;
        }
        "references" => {
            let db = Database::open(path).unwrap();
            let start = ChessPosition::default();
            let line = ["e4", "d4", "Nf3"].map(|s| {
                (
                    start.clone(),
                    s.parse::<WrittenMove>().unwrap().to_move(&start).unwrap(),
                )
            });
            for c in db.reference_counts(&line).unwrap() {
                println!("{} {} {}", c.reached, c.continued, c.played);
            }
            return;
        }
        "compare" => {
            let target = args[3]
                .parse::<WrittenPosition>()
                .unwrap()
                .check(CastlingRules::Standard, &[])
                .unwrap();
            return comparison(&[&args[2..3], &args[4..]].concat(), target);
        }
        "export" => {
            let mut db = Database::open(path).unwrap();
            let mut out = io::BufWriter::new(io::stdout().lock());
            for game in db.games().unwrap() {
                pgn::write_game(&game.unwrap(), &mut out).unwrap();
                writeln!(out).unwrap();
            }
            out.flush().unwrap();
            return;
        }
        "listed" => return listed(path),
        "pages" => return pages(path, &args[3], args[4].parse().unwrap()),
        "rejected" | "large" => return report(path, command == "large"),
        "analysis" => {
            let game = pgn::read_single_game(&std::fs::read(path).unwrap());
            println!("{:?}", game.map(|g| g.game.counts().main_line_moves));
            return;
        }
        "search" => return search(path),
        "indexed" => {
            let mut db = Database::open(path).unwrap();
            println!("query");
            io::stdout().flush().unwrap();
            let found = db
                .search_position(&Default::default(), None, NonZeroUsize::MIN)
                .unwrap();
            assert_eq!(found.games.rows.len(), 100);
            println!("{}", found.games.total);
            return;
        }
        "bad-index" | "verify-only" => {
            let read = Database::open(path).and_then(|db| {
                if command == "bad-index" {
                    db.verify_index()
                } else {
                    db.verify()
                }
            });
            assert!(
                matches!(read, Err(OpenError::Damaged)),
                "accepted damaged file"
            );
            println!("damaged");
            return;
        }
        "damaged" => {
            let read = Database::open(path).and_then(|mut db| db.game(NonZeroU64::MIN));
            assert!(
                matches!(read, Err(OpenError::Damaged)),
                "accepted damaged game: {read:?}"
            );
            println!("damaged");
            return;
        }
        _ => panic!("unknown command"),
    }
    println!("saved");
}

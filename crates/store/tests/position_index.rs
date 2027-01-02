//! The position indexes in a collection, as the callers that search it see them.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io::{Seek, SeekFrom, Write};
use std::num::{NonZeroU64, NonZeroUsize};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{array, env, fs, io, process, slice, thread};

use zobrist_core::game::{AnnotationSymbol, Game, GameBuilder, Move, Outcome, Tag};
use zobrist_core::pgn::{Entry, read_games};
use zobrist_core::rules::{
    Board, CastlingRules, ChessMove, ChessPosition, Color, Coordinates, Piece, Square, WrittenMove,
    WrittenPosition,
};
use zobrist_store::{
    AnnotationKind, AnnotationQuery, BishopSquares, Condition, Database, DatabaseMove,
    DatabaseWriter, GameColumn, GameOrder, GameQuery, MaterialQuery, Name, NameColumn, NameKind,
    NameQuery, NameRow, OpenError, PgnGameRow, PlacementQuery, PositionComparison, PositionQuery,
    RatedPlayers, ReferenceCount, SideMaterial, append_database_game, replace_database_game,
};

#[path = "shared/indexes.rs"]
mod indexes;
#[path = "shared/lists.rs"]
mod lists;
#[path = "shared/positions.rs"]
mod positions;
#[path = "../../core/tests/shared/random.rs"]
mod random;
#[path = "shared/rows.rs"]
mod rows;

use indexes::{indexes, without_index};
use lists::{list, matching, names, on_page};
use positions::{Collections, Occurrence, count_moves, occurrences};
use random::Random;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-index-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn store(path: &Path, games: &[Game]) -> Result<()> {
    let mut writer = DatabaseWriter::create(path)?;
    for game in games {
        writer.push(game)?;
    }
    writer.finish()?;
    Ok(())
}

/// Stores the first games at once and adds the others one by one.
fn grow(path: &Path, games: &[Game], first: usize) -> Result<()> {
    store(path, &games[..first])?;
    for game in &games[first..] {
        append_database_game(path, game)?;
    }
    Ok(())
}

fn write_at(mut file: &fs::File, bytes: &[u8], place: usize) -> io::Result<()> {
    file.seek(SeekFrom::Start(place as u64))?;
    file.write_all(bytes)
}

fn tag(name: &str, value: &str) -> Tag {
    Tag {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

fn after(moves: &str) -> Result<ChessPosition> {
    Ok(played(Vec::new(), moves)?.position().clone())
}

fn play(tags: &[(&str, &str)], moves: &str, result: Outcome) -> Result<Game> {
    let tags = tags.iter().map(|(name, value)| tag(name, value)).collect();
    Ok(played(tags, moves)?.finish(result))
}

fn played(tags: Vec<Tag>, moves: &str) -> Result<GameBuilder> {
    let mut game = GameBuilder::new(tags, ChessPosition::default());
    for san in moves.split_whitespace() {
        game.play(san.parse()?)
            .map_err(|error| format!("{san}: {error:?}"))?;
    }
    Ok(game)
}

fn position(fen: &str, rules: CastlingRules) -> Result<ChessPosition> {
    let checked = fen.parse::<WrittenPosition>()?.check(rules, &[]);
    Ok(checked.map_err(|faults| format!("{faults:?}"))?)
}

fn search(
    database: &Database,
    target: &ChessPosition,
    san: Option<&str>,
    page: usize,
    years: Option<&RangeInclusive<u16>>,
) -> Result<PositionComparison> {
    let page = NonZeroUsize::new(page).ok_or("Pages start at one")?;
    let sources = slice::from_ref(database);
    Ok(Database::compare_position_filtered(
        sources, target, None, san, page, years,
    )?)
}

fn numbers(found: &PositionComparison) -> Vec<u64> {
    found.rows.iter().map(|game| game.row.number).collect()
}

/// Games with shared openings, repetitions, null moves, comments, variations, set-up positions
/// from both castling modes, unusual dates and texts, and every result.
fn varied_games(count: usize) -> Result<Vec<Game>> {
    let mut random = Random(385);
    (0..count)
        .map(|index| varied_game(index, &mut random))
        .collect()
}

fn varied_game(index: usize, random: &mut Random) -> Result<Game> {
    const CASTLING: &str = "1rk1r3/pppppppp/8/8/8/8/PPPPPPPP/1RK1R3 w";
    let start = match index % 23 {
        4 => position(
            "4k3/8/8/3pP3/8/8/8/4K2R w K d6 0 2",
            CastlingRules::Standard,
        )?,
        9 | 17 => position(&format!("{CASTLING} EBeb - 0 1"), CastlingRules::Chess960)?,
        // The same squares, but other rights to castle.
        13 => position(&format!("{CASTLING} Eeb - 0 1"), CastlingRules::Chess960)?,
        _ => ChessPosition::default(),
    };
    let mut game = GameBuilder::new(varied_tags(random), start);
    let annotated = index % 11 == 3;
    if annotated {
        game.comment("Before the first move".to_owned());
    }
    if index % 23 == 2 {
        for san in ["Nf3", "Nf6", "Ng1", "Ng8"] {
            game.play(san.parse()?).map_err(|_| "Illegal move")?;
        }
    }
    for ply in 0..random.below(40) {
        if random.below(60) == 0 && game.play_uci(Coordinates::Pass).is_ok() {
            continue;
        }
        let mut moves = game.position().legal_moves();
        // The choice must not depend on the order in which the rules list the moves.
        moves.sort_by_cached_key(|played| {
            Coordinates::of(*played, CastlingRules::Chess960).to_string()
        });
        if moves.is_empty() {
            break;
        }
        // Prefer the same few moves early on, so that games share positions.
        let count = u16::try_from(moves.len())?;
        let mut choice = random.below(count);
        if ply < 8 {
            choice = choice.min(random.below(count)).min(random.below(4));
        }
        let play = |game: &mut GameBuilder, played| {
            game.play_uci(Coordinates::of(played, CastlingRules::Chess960))
                .map_err(|_| "Illegal move")
        };
        play(&mut game, moves[choice])?;
        if annotated && ply % 5 == 1 {
            game.annotate(AnnotationSymbol(1)).map_err(|_| "No move")?;
            game.comment(format!("Comment {ply}"));
            game.begin_variation().map_err(|_| "No variation")?;
            let other = moves[random.below(count)];
            play(&mut game, other)?;
            game.end_variation();
        }
    }
    Ok(game.finish(match random.below(4) {
        0 => Outcome::WhiteWin,
        1 => Outcome::BlackWin,
        2 => Outcome::Draw,
        _ => Outcome::Unknown,
    }))
}

fn varied_tags(random: &mut Random) -> Vec<Tag> {
    const DATES: [Option<&str>; 7] = [
        None,
        Some("????.??.??"),
        Some("1998.05.17"),
        Some("2003.??.??"),
        Some("2003.11.02"),
        Some("20\n03"),
        Some("0000.01.01"),
    ];
    const TEXTS: [&str; 6] = ["Åsa Ødegård", "?", "", "Line\r\nbreak\tand tab", "Bo", "Bo"];
    let mut tags = vec![
        tag("Event", TEXTS[random.below(6)]),
        tag("White", TEXTS[random.below(6)]),
        tag("Black", &format!("Player {}", random.below(9))),
    ];
    tags.extend(DATES[random.below(7)].map(|date| tag("Date", date)));
    if random.below(3) == 0 {
        tags.push(tag("ECO", "C42"));
        tags.push(tag("BlackElo", &(2000 + random.below(700)).to_string()));
    }
    if random.below(4) == 0 {
        tags.push(tag("WhiteElo", "2718"));
    }
    tags
}

fn assert_answer(
    database: &Database,
    target: &ChessPosition,
    occurrences: &[Occurrence],
    san: Option<&str>,
    page: usize,
    years: Option<&RangeInclusive<u16>>,
) {
    let within: Vec<_> = occurrences
        .iter()
        .filter(|game| {
            years.is_none_or(|years| game.year.is_some_and(|year| years.contains(&year)))
        })
        .collect();
    let matching: Vec<_> = within
        .iter()
        .filter(|game| san.is_none() || san == game.next.as_ref().map(|(_, san)| san.as_str()))
        .collect();
    let case = format!("{target:?} {san:?} {page} {years:?}");
    let found = search(database, target, san, page, years);
    assert!(found.is_ok(), "{case}");
    let Ok(found) = found else {
        return;
    };
    assert_eq!(found.total, matching.len(), "{case}");
    assert_eq!(found.moves, count_moves(&within), "{case}");
    let expected = matching.iter().skip((page - 1) * 100).take(100);
    assert_eq!(found.rows.len(), expected.len(), "{case}");
    for (row, game) in found.rows.iter().zip(expected) {
        assert_eq!(row.row, game.row, "{case}");
        assert_eq!(row.origins, [(0, game.row.number)], "{case}");
        assert_eq!(row.ply, game.ply, "{case}");
        let next = game.next.as_ref().map(|(_, san)| san);
        assert_eq!(row.san.as_ref(), next, "{case}");
    }
}

/// Asks for a position on several pages, with a move and in some years.
fn assert_answers(database: &Database, target: &ChessPosition, games: &[Occurrence]) {
    assert_answer(database, target, games, None, 1, None);
    if games.len() > 1 {
        let san = games[0].next.as_ref().map(|(_, san)| san.as_str());
        let pages = games.len().div_ceil(100);
        assert_answer(database, target, games, None, pages, None);
        assert_answer(database, target, games, None, pages + 1, None);
        assert_answer(database, target, games, san, 1, None);
        assert_answer(database, target, games, san, 1, Some(&(1990..=2003)));
        assert_answer(database, target, games, None, 1, Some(&(2003..=u16::MAX)));
        assert_answer(database, target, games, None, 2, Some(&(0..=1998)));
    }
}

#[test]
fn every_position_of_every_game_gets_the_answer_of_a_replay() {
    let directory = Directory::new("replay").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(450).unwrap();
    store(&path, &games).unwrap();
    assert_eq!(indexes(&fs::read(&path).unwrap()).len(), 1);
    let mut database = Database::open(&path).unwrap();
    let occurrences = occurrences(&games);
    assert!(occurrences.values().any(|games| games.len() > 100));
    for (target, games) in &occurrences {
        assert_answers(&database, target, games);
    }
    for absent in ["e4 e5 Nf3 Nf6 Nc3 Bb4 a3 a5 h4", "h4 h5 Rh3"] {
        assert_answer(&database, &after(absent).unwrap(), &[], None, 1, None);
    }
    for (number, game) in (1..).zip(&games) {
        let number = NonZeroU64::new(number).unwrap();
        assert_eq!(database.game(number).unwrap().as_ref(), Some(game));
    }
    assert!(database.game(NonZeroU64::MAX).unwrap().is_none());
}

#[test]
fn position_limits_apply_to_each_player_and_full_calendar_dates() -> Result<()> {
    let directory = Directory::new("position-limits")?;
    let path = directory.0.join("games");
    let game = |date, white, black, moves, result| {
        play(
            &[("Date", date), ("WhiteElo", white), ("BlackElo", black)],
            moves,
            result,
        )
    };
    let mut games = vec![
        game("2024.02.28", "2400", "2400", "e4 c5", Outcome::BlackWin)?,
        game("2024.02.29", "2300", "2400", "e4 c5", Outcome::Draw)?,
        game("2024.03.01", "2400", "2300", "e4 e5", Outcome::WhiteWin)?,
        game("2024.03.02", "2400", "2400", "e4 e5", Outcome::Draw)?,
        game("2024.03.01", "2299", "2400", "e4", Outcome::Draw)?,
        game("2024.03.01", "2400", "2299", "e4 e5", Outcome::Draw)?,
        game("2024.02.30", "2400", "2400", "e4 e5", Outcome::Draw)?,
        game("2024.03.??", "2400", "2400", "e4", Outcome::Unknown)?,
        game("2024.02.29", "?", "2400", "e4", Outcome::Unknown)?,
        play(
            &[("Date", "2024.03.01"), ("WhiteElo", "2400")],
            "e4",
            Outcome::Draw,
        )?,
        game("2024.03.01", " 2300 ", "2300", "e4", Outcome::Unknown)?,
        play(&[("Date", "2024-02.29")], "e4", Outcome::Draw)?,
        play(&[("Date", "2024-02-30")], "e4", Outcome::Draw)?,
    ];
    // Build an index but keep e4 rare enough to require replaying candidates.
    games.resize(128, play(&[], "d4", Outcome::Unknown)?);
    store(&path, &games)?;
    let target = after("e4")?;
    let dates = Some(20_240_229..=20_240_301);
    for database in [Database::open(&path)?, without_index(&path)?] {
        let query = |dates, rating| {
            database.compare_position_with_limits(&target, NonZeroUsize::MIN, dates, rating)
        };
        let found = query(dates.clone(), Some(2300))?;
        assert_eq!(found.total, 3);
        assert_eq!(numbers(&found), [2, 3, 11]);
        assert_eq!(found.rows[2].san, None);
        assert_eq!(found.rows[2].ply, 1);
        assert_eq!(found.rows[2].origins, [(0, 11)]);
        assert_eq!(found.moves.len(), 2);
        let counts = |index: usize| found.moves[index].cells[0].as_ref().unwrap();
        assert_eq!(
            (counts(0).san.as_str(), counts(0).games, counts(0).draws),
            ("c5", 1, 1)
        );
        assert_eq!(
            (
                counts(1).san.as_str(),
                counts(1).games,
                counts(1).white_wins
            ),
            ("e5", 1, 1)
        );
        assert_eq!(
            numbers(&query(dates.clone(), None)?),
            [2, 3, 5, 6, 9, 10, 11]
        );
        assert_eq!(numbers(&query(None, Some(2300))?), [1, 2, 3, 4, 7, 8, 11]);
        let none = query(dates.clone(), Some(2500))?;
        assert_eq!(none.total, 0);
        assert!(none.rows.is_empty() && none.moves.is_empty());
        let original = search(&database, &target, None, 1, None)?;
        let all = query(None, None)?;
        assert_eq!(numbers(&all), numbers(&original));
        assert_eq!(all.total, original.total);
        assert_eq!(all.moves, original.moves);
    }
    Ok(())
}

#[test]
fn position_limits_page_across_a_common_position_and_unindexed_games() -> Result<()> {
    let directory = Directory::new("limited-pages")?;
    let path = directory.0.join("games");
    let tags = [
        ("Date", "2025.05.01"),
        ("WhiteElo", "2350"),
        ("BlackElo", "2300"),
    ];
    let included = play(&tags, "e4 c5", Outcome::BlackWin)?;
    let excluded = play(&[("Date", "2025.05.01")], "e4 e5", Outcome::WhiteWin)?;
    let mut games: Vec<_> = [included, excluded].into_iter().cycle().take(202).collect();
    games.push(play(&tags, "e4", Outcome::Unknown)?);
    grow(&path, &games, 198)?;
    let target = after("e4")?;
    for database in [Database::open(&path)?, without_index(&path)?] {
        let query = |page| {
            database.compare_position_with_limits(
                &target,
                page,
                Some(20_250_501..=20_250_501),
                Some(2300),
            )
        };
        let first = query(NonZeroUsize::MIN)?;
        assert_eq!(numbers(&first), (1..=199).step_by(2).collect::<Vec<_>>());
        let second = query(NonZeroUsize::new(2).unwrap())?;
        assert_eq!(second.total, 102);
        assert_eq!(numbers(&second), [201, 203]);
        assert_eq!(second.rows[1].san, None);
        assert_eq!(second.moves, first.moves);
        assert_eq!(second.moves.len(), 1);
        let count = second.moves[0].cells[0].as_ref().unwrap();
        assert_eq!(
            (count.san.as_str(), count.games, count.black_wins),
            ("c5", 101, 101)
        );
    }
    Ok(())
}

#[test]
fn common_positions_page_across_many_groups_and_runs_of_games() {
    // An index is written in runs of 16384 games and lists games in groups of 512.
    const GAMES: u64 = 16384 + 700;
    let directory = Directory::new("common").unwrap();
    let path = directory.0.join("games");
    let old = [("White", "Ada"), ("Date", "1990.01.01")];
    let new = [("White", "Bob"), ("Date", "2020.01.01")];
    let usual = play(&old, "e4 e5", Outcome::WhiteWin).unwrap();
    let other = play(&new, "e4 c5", Outcome::Draw).unwrap();
    // It reaches the position after 1. e4 only after 256 knight moves.
    let late = "Nf3 Nf6 Ng1 Ng8 ".repeat(64) + "e4 a6";
    let late = play(&new, &late, Outcome::BlackWin).unwrap();
    let mut writer = DatabaseWriter::create(&path).unwrap();
    for number in 1..=GAMES {
        writer
            .push(match number {
                513 | 16384 | 16385 => &other,
                GAMES => &late,
                _ => &usual,
            })
            .unwrap();
    }
    writer.finish().unwrap();
    let database = Database::open(&path).unwrap();

    let e4 = after("e4").unwrap();
    let found = search(&database, &e4, None, 6, None).unwrap();
    assert_eq!(found.total, 17084);
    assert_eq!(numbers(&found), (501..=600).collect::<Vec<_>>());
    let counts: Vec<_> = found
        .moves
        .iter()
        .filter_map(|row| row.cells[0].clone())
        .collect();
    let row = |san: &str, games, white_wins, draws, black_wins| DatabaseMove {
        san: san.to_owned(),
        games,
        white_wins,
        draws,
        black_wins,
    };
    assert_eq!(
        counts,
        [
            row("e5", 17080, 17080, 0, 0),
            row("c5", 3, 0, 3, 0),
            row("a6", 1, 0, 0, 1),
        ]
    );
    let last = search(&database, &e4, None, 171, None).unwrap();
    assert_eq!(numbers(&last), (17001..=17084).collect::<Vec<_>>());
    assert_eq!(last.rows[82].ply, 1);
    assert_eq!(last.rows[83].ply, 257);
    assert_eq!(last.rows[83].san.as_deref(), Some("a6"));
    assert_eq!(
        numbers(&search(&database, &e4, None, 172, None).unwrap()),
        []
    );

    let rare = search(&database, &e4, Some("c5"), 1, None).unwrap();
    assert_eq!((rare.total, rare.moves.len()), (3, 3));
    assert_eq!(numbers(&rare), [513, 16384, 16385]);
    let usual = search(&database, &e4, Some("e5"), 6, None).unwrap();
    assert_eq!(
        numbers(&usual)[..13],
        (501..=513)
            .map(|number| number + u64::from(number == 513))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        search(&database, &e4, Some("d5"), 1, None).unwrap().total,
        0
    );

    let recent = search(&database, &e4, None, 1, Some(&(2020..=2020))).unwrap();
    assert_eq!(numbers(&recent), [513, 16384, 16385, 17084]);
    assert_eq!((recent.total, recent.moves.len()), (4, 2));
    let early = search(&database, &e4, Some("e5"), 171, Some(&(1980..=2000))).unwrap();
    assert_eq!(early.total, 17080);
    assert_eq!(numbers(&early), (17004..=17083).collect::<Vec<_>>());
}

#[test]
fn searches_across_collections_agree_with_and_without_an_index() {
    let directory = Directory::new("sources").unwrap();
    let paths = ["first", "second"].map(|name| directory.0.join(name));
    let games = varied_games(300).unwrap();
    let collections = [games[..200].to_vec(), games[120..].to_vec()];
    for (path, games) in paths.iter().zip(&collections) {
        store(path, games).unwrap();
    }
    let collections = Collections::new(&collections);
    let plain = paths.each_ref().map(|path| without_index(path).unwrap());
    let with_index = paths.each_ref().map(|path| Database::open(path).unwrap());
    let mixed = [with_index[0].clone(), plain[1].clone()];
    for (target, found) in occurrences(&games) {
        if found.len() < 2 {
            continue;
        }
        for source in [None, Some(1)] {
            let query = PositionQuery {
                target: target.clone(),
                source,
                ..PositionQuery::default()
            };
            let mut expected = collections.answer(&query, |_| true);
            expected.rows.truncate(100);
            for sources in [&plain, &with_index, &mixed] {
                let page = NonZeroUsize::MIN;
                let found = Database::compare_position(sources, &target, source, None, page);
                let found = format!("{:?}", found.unwrap());
                assert!(found == format!("{expected:?}"), "{target:?} {source:?}");
            }
        }
    }
}

fn legal(played: Move) -> Option<ChessMove> {
    match played {
        Move::Legal(played) => Some(played),
        Move::Null => None,
    }
}

#[test]
fn a_line_gets_the_same_evidence_with_and_without_an_index() {
    let directory = Directory::new("line").unwrap();
    let path = directory.0.join("games");
    let mut games = varied_games(400).unwrap();
    // The move after a repetition, which the first occurrence does not show.
    let repeated = "Nf3 Nf6 Ng1 Ng8 a4 a5 Nf3 Nf6 Ng1 Ng8 h4";
    games.push(play(&[], repeated, Outcome::WhiteWin).unwrap());
    games.extend(varied_games(140).unwrap());
    // No index lists the last games.
    games.push(play(&[], "a4 a5 h4 h5", Outcome::BlackWin).unwrap());
    grow(&path, &games, 401).unwrap();
    assert_eq!(indexes(&fs::read(&path).unwrap()).len(), 2);
    let plain = without_index(&path).unwrap();
    let database = Database::open(&path).unwrap();
    // Every legal move of every game, and the last position of each.
    let mut visits: HashMap<ChessPosition, Vec<(usize, Option<ChessMove>)>> = HashMap::new();
    for (number, game) in games.iter().enumerate() {
        for step in game.steps() {
            let visits = visits.entry(step.position_before().clone()).or_default();
            visits.push((number, legal(step.node().played())));
        }
        let last = game.steps().last().map(|step| step.position_after());
        let last = last.unwrap_or_else(|| game.start_position().clone());
        visits.entry(last).or_default().push((number, None));
    }
    for game in games.iter().rev().step_by(9) {
        let steps = game.steps();
        let line = steps.filter_map(|step| {
            Some((step.position_before().clone(), legal(step.node().played())?))
        });
        let line: Vec<_> = line.collect();
        let expected = line.iter().map(|(position, played)| {
            let count = |counts: &dyn Fn(Option<ChessMove>) -> bool| {
                let visits = visits[position].iter().filter(|(_, next)| counts(*next));
                visits.map(|(game, _)| game).collect::<HashSet<_>>().len()
            };
            ReferenceCount {
                reached: count(&|_| true),
                continued: count(&|next| next.is_some()),
                played: count(&|next| next == Some(*played)),
            }
        });
        let expected: Vec<_> = expected.collect();
        for database in [&plain, &database] {
            assert_eq!(database.reference_counts(&line).unwrap(), expected);
        }
    }

    let start = ChessPosition::default();
    let played = |san: &str| san.parse::<WrittenMove>().unwrap().to_move(&start).unwrap();
    let line = ["a4", "Nf3", "Na3"].map(|san| (start.clone(), played(san)));
    let counts = database.reference_counts(&line).unwrap();
    let games_with = |san: &str, visits: usize| {
        let chosen = |game: &&Game| {
            let mut visits = game
                .steps()
                .filter(|step| step.position_before() == &start)
                .take(visits);
            visits.any(|step| step.notation() == san)
        };
        games.iter().filter(chosen).count()
    };
    // Some games play 1. a4 only after a repetition.
    assert!(games_with("a4", 1) < games_with("a4", usize::MAX));
    for (count, san) in counts.iter().zip(["a4", "Nf3", "Na3"]) {
        assert_eq!(count.played, games_with(san, usize::MAX), "{san}");
    }
}

/// 440 games. In some, only the `FEN` tag says where they start.
fn games_with_start_tags() -> Result<Vec<Game>> {
    const KINDS: [(&str, &str); 12] = [
        ("", "1. e4 e5 2. Ke2 Ke7"),
        ("", "1. e4 e5 2. Ke2 Ke7 3. Ke1"),
        ("", "1. e4 e5 2. Ke2 Ke7"),
        ("", "1. e4 e5"),
        ("", "1. e3 e5"),
        ("", ""),
        // Both kings have moved, so nobody can castle. The games above share the position.
        (
            "rnbq1bnr/ppppkppp/8/4p3/4P3/8/PPPPKPPP/RNBQ1BNR w KQkq - 2 3",
            "",
        ),
        // No pawn has just passed e3. This is the position after 1. e3.
        (
            "rnbqkbnr/pppppppp/8/8/8/4P3/PPPP1PPP/RNBQKBNR b KQkq e3 0 1",
            "",
        ),
        // The usual start, but for the en passant square.
        (
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq e6 0 1",
            "",
        ),
        ("nowhere", ""),
        ("4k3/8/8/8/8/8/4P3/4K3 w - - 0 1", ""),
        ("", "1. Nf3 Nf6 2. Ng1 Ng8"),
    ];
    let texts = (0..440).map(|index| {
        let (fen, moves) = KINDS[index % 12];
        let fen = match fen {
            "" => String::new(),
            fen => format!("[FEN \"{fen}\"]\n"),
        };
        let year = 1998 + index % 9;
        let result = ["*", "1-0", "0-1", "1/2-1/2"][index % 7 % 4];
        format!(
            "[White \"Ada\"]\n[Black \"Ben\"]\n[Round \"{index}\"]\n[Date \"{year}\"]\n\
             {fen}\n{moves} {result}\n\n"
        )
    });
    let mut games = Vec::new();
    read_games(texts.collect::<String>().as_bytes(), |entry| {
        if let Entry::Game { game, .. } = entry {
            games.push(*game);
        }
    })?;
    Ok(games)
}

/// An earlier version wrote the fixture from the same games. Its reader refused the tags with
/// impossible castling rights or an impossible en passant square and gave these games the usual
/// start. The fixture has an index of the first 300 games and one of the next 130.
#[test]
fn a_game_whose_start_an_earlier_version_refused_is_found_where_its_tag_says() {
    let directory = Directory::new("refused-starts").unwrap();
    let paths = ["earlier", "rewritten", "now"].map(|name| directory.0.join(name));
    let [earlier, rewritten, now] = &paths;
    let games = games_with_start_tags().unwrap();
    let fixture = include_bytes!("fixtures/refused-starts.zobrist");
    fs::write(earlier, fixture).unwrap();
    assert_eq!(indexes(fixture).len(), 2);
    // Each change writes the indexes again, but leaves the other games as they are.
    fs::write(rewritten, fixture).unwrap();
    for [before, after] in [[0, 1], [1, 0]].map(|places| places.map(|place| &games[place])) {
        let id = Database::open(rewritten).unwrap().id();
        replace_database_game(rewritten, id, NonZeroU64::MIN, after, before).unwrap();
    }
    store(now, &games).unwrap();
    let mut databases = [
        Database::open(earlier).unwrap(),
        without_index(earlier).unwrap(),
        Database::open(now).unwrap(),
        without_index(now).unwrap(),
        Database::open(rewritten).unwrap(),
    ];

    let collections = Collections::new(&[games.clone(), games.clone()]);
    for (target, found) in &occurrences(&games) {
        let next = found.iter().find_map(|game| legal(game.next.as_ref()?.0));
        let played = next.unwrap_or_else(|| target.legal_moves()[0]);
        // No game goes on after it repeats a position.
        let count = |counts: &dyn Fn(Option<ChessMove>) -> bool| {
            let nexts = found.iter().map(|game| legal(game.next.as_ref()?.0));
            nexts.filter(|next| counts(*next)).count()
        };
        let evidence = ReferenceCount {
            reached: count(&|_| true),
            continued: count(&|next| next.is_some()),
            played: count(&|next| next == Some(played)),
        };
        for database in &databases {
            assert_answers(database, target, found);
            let line = [(target.clone(), played)];
            assert_eq!(database.reference_counts(&line).unwrap(), [evidence]);
        }

        let query = PositionQuery {
            target: target.clone(),
            order: GameOrder {
                column: GameColumn::Number,
                descending: true,
            },
            ..PositionQuery::default()
        };
        let mut expected = collections.answer(&query, |_| true);
        expected.rows.reverse();
        expected.rows.truncate(100);
        for sources in [&databases[..2], &databases[1..3], &databases[3..]] {
            let found = Database::position_games(sources, &query, NonZeroUsize::MIN).unwrap();
            assert_eq!(format!("{found:?}"), format!("{expected:?}"), "{target:?}");
        }
    }

    let kings_moved = after("e4 e5 Ke2 Ke7").unwrap();
    let placement = Condition::Placement(PlacementQuery {
        pieces: *kings_moved.board(),
        exact: true,
        reversed: false,
    });
    let reached = &occurrences(&games)[&kings_moved];
    let reached: Vec<_> = reached.iter().map(|game| game.row.number).collect();
    let prepared = databases[3].preparation("Ada", &[]).unwrap();
    for database in &mut databases {
        for (number, game) in (1..).zip(&games) {
            let number = NonZeroU64::new(number).unwrap();
            assert_eq!(database.game(number).unwrap().as_ref(), Some(game));
        }
        assert_eq!(
            listed(database, slice::from_ref(&placement)).unwrap(),
            reached
        );
        assert_eq!(database.preparation("Ada", &[]).unwrap(), prepared);
    }
}

#[test]
fn collections_that_share_games_are_answered_as_the_games_themselves_say() {
    let directory = Directory::new("shared").unwrap();
    let games = varied_games(330).unwrap();
    let mut second: Vec<_> = games[..210].iter().step_by(3).cloned().collect();
    second.extend_from_slice(&games[210..260]);
    // Some games are in a collection twice.
    second.extend_from_slice(&games[..40]);
    let mut third: Vec<_> = games[90..].iter().rev().cloned().collect();
    third.extend_from_slice(&games[..20]);
    third.extend_from_slice(&games[..20]);
    let collections = [games[..230].to_vec(), second, third];
    let paths = ["first", "second", "third"].map(|name| directory.0.join(name));
    for (path, games) in paths.iter().zip(&collections) {
        // No index lists the last game.
        grow(path, games, games.len() - 1).unwrap();
    }
    let plain = || paths.each_ref().map(|path| without_index(path).unwrap());
    let with_index = || paths.each_ref().map(|path| Database::open(path).unwrap());
    let mut mixed = plain();
    mixed[1] = with_index()[1].clone();
    let configurations = [plain(), with_index(), mixed];

    let collections = Collections::new(&collections);
    let mut targets: Vec<_> = occurrences(&games).into_iter().collect();
    targets.sort_by_key(|(_, games)| std::cmp::Reverse(games.len()));
    assert!(targets.len() > 1000);
    let by_source = vec![Some(1990..=2003), Some(2003..=2010), None];
    let mut random = Random(9);
    for (rank, (target, games)) in targets.iter().enumerate() {
        // Every common position and a sample of those in a game or two.
        if rank > 60 && rank % 50 != 0 {
            continue;
        }
        let next = &games[random.below(u16::try_from(games.len()).unwrap())].next;
        let next = next.as_ref().map(|(_, san)| san.as_str());
        for (source, san, by_year) in [
            (None, None, false),
            (None, next, false),
            (None, None, true),
            (Some(random.below(3)), None, false),
            (Some(random.below(3)), next, true),
        ] {
            let query = PositionQuery {
                target: target.clone(),
                source,
                san: san.map(str::to_owned),
                years: if by_year { by_source.clone() } else { vec![] },
                ..PositionQuery::default()
            };
            let all = collections.answer(&query, |_| true);
            let years = |source: usize| query.years.get(source)?.as_ref();
            for number in 1..=games.len() / 100 + 1 {
                let number = NonZeroUsize::new(number).unwrap();
                let expected = PositionComparison {
                    rows: on_page(&all.rows, Some(number)).to_vec(),
                    ..all.clone()
                };
                for sources in &configurations {
                    let found = Database::compare_position_by_source(
                        sources, target, source, san, number, years,
                    );
                    assert_eq!(
                        format!("{:?}", found.unwrap()),
                        format!("{expected:?}"),
                        "{target:?} {source:?} {san:?} {number} {by_year}"
                    );
                }
            }
        }
    }
}

#[test]
fn game_lists_agree_with_and_without_an_index() {
    let directory = Directory::new("lists").unwrap();
    let (path, more) = (directory.0.join("games"), directory.0.join("more"));
    let games = varied_games(450).unwrap();
    store(&path, &games[..317]).unwrap();
    // Two indexes, and some games behind them.
    grow(&more, &games, 317).unwrap();
    for (path, count) in [(&path, 317), (&more, 450)] {
        let rows = rows::of(&games[..count]);
        let mut plain = without_index(path).unwrap();
        let mut database = Database::open(path).unwrap();
        let sorts = [
            GameColumn::Number,
            GameColumn::White,
            GameColumn::Black,
            GameColumn::Result,
            GameColumn::Date,
            GameColumn::Event,
        ];
        let filters = [
            vec![],
            vec![Condition::Player(part("ødeg"))],
            vec![
                Condition::Player(part("player 3")),
                Condition::Event(part("BO")),
            ],
            vec![Condition::Years(2003..=2003)],
            vec![of_results(&["1/2-1/2"])],
            vec![Condition::Player(part("nobody"))],
        ];
        for ((sort, descending), conditions) in sorts
            .into_iter()
            .flat_map(|sort| [(sort, false), (sort, true)])
            .flat_map(|order| filters.clone().map(|filter| (order, filter)))
        {
            let query = GameQuery {
                conditions,
                sort,
                descending,
            };
            let expected = list(&rows, &query);
            for page in [None, Some(1), Some(2), Some(4), Some(6)] {
                assert_page(&mut [&mut plain, &mut database], &query, page, &expected).unwrap();
            }
        }
        for (number, game) in (1..).zip(&games[..count]) {
            let found = database.game(NonZeroU64::new(number).unwrap()).unwrap();
            assert!(found.as_ref() == Some(game), "game {number}");
        }
        let numbered = (1..).zip(&games[..count]);
        let coded = numbered.filter(|(_, game)| game.tag("ECO").is_some());
        let with_code: Vec<u64> = coded.map(|(number, _)| number).collect();
        // The tables of an index know the codes, but only the games know their comments.
        let comment = AnnotationQuery {
            text: "before the first".to_owned(),
            ..AnnotationQuery::default()
        };
        assert_lists(path, &rows, &Condition::Codes(242..=242), &with_code).unwrap();
        let with_comment: Vec<u64> = (4..=count as u64).step_by(11).collect();
        assert_lists(path, &rows, &Condition::Annotations(comment), &with_comment).unwrap();
    }
}

/// Compares a page with its part of the whole list and returns the number of its games.
fn assert_page(
    databases: &mut [&mut Database],
    query: &GameQuery,
    page: Option<usize>,
    expected: &[PgnGameRow],
) -> Result<usize> {
    let page = page.and_then(NonZeroUsize::new);
    for (index, database) in databases.iter_mut().enumerate() {
        let found = database.query(query, page)?;
        let case = format!("database {index}, {query:?} {page:?}");
        assert_eq!(found.total, expected.len(), "{case}");
        assert_eq!(found.rows, on_page(expected, page), "{case}");
    }
    Ok(on_page(expected, page).len())
}

/// Checks the pages, the names and the games of each name with and without an index.
fn assert_lists(
    path: &Path,
    rows: &[PgnGameRow],
    condition: &Condition,
    expected: &[u64],
) -> Result<()> {
    let condition = slice::from_ref(condition);
    let plain = without_index(path)?;
    let mut database = Database::open(path)?;
    assert_eq!(listed(&mut database, condition)?, expected);
    let query = GameQuery {
        conditions: condition.to_vec(),
        ..GameQuery::default()
    };
    let second = database.query(&query, NonZeroUsize::new(2))?;
    let numbers: Vec<_> = second.rows.iter().map(|row| row.number).collect();
    assert_eq!(second.total, expected.len());
    assert_eq!(numbers, expected[expected.len().min(100)..]);
    let rows = rows.iter().filter(|row| expected.contains(&row.number));
    let rows: Vec<_> = rows.cloned().collect();
    for kind in [NameKind::Player, NameKind::Event] {
        let expected = names(&rows, &by_games(kind));
        assert_ne!(expected, []);
        for database in [&plain, &database] {
            let found = database.names(&by_games(kind), NonZeroUsize::MIN, condition)?;
            assert_eq!(found.total, expected.len());
            assert_eq!(found.rows, on_page(&expected, Some(NonZeroUsize::MIN)));
        }
        for row in expected.iter().take(100) {
            let of_name = match kind {
                NameKind::Player => Condition::Player(whole(&row.name)),
                NameKind::Event => Condition::Event(whole(&row.name)),
            };
            let games = listed(&mut database, &[condition, &[of_name]].concat())?;
            assert_eq!(row.games, games.len(), "{row:?}");
        }
    }
    Ok(())
}

/// 120 rounds of four games. The first 320 games and most of the others have an index each.
fn named_games(directory: &Directory) -> Result<(PathBuf, Vec<Game>)> {
    let game = |[event, white, black, date, white_elo, black_elo]: [&str; 6], result| {
        let tags = vec![
            tag("Event", event),
            tag("White", white),
            tag("Black", black),
            tag("Date", date),
            tag("WhiteElo", white_elo),
            tag("BlackElo", black_elo),
        ];
        GameBuilder::new(tags, ChessPosition::default()).finish(result)
    };
    let four = [
        game(
            ["Harbor", "Ada", "Ben", "1990.??.??", "2600", "2501"],
            Outcome::WhiteWin,
        ),
        game(
            ["Harbor", "Ben", "Ada", "2001.05.01", "2400", "2650"],
            Outcome::Draw,
        ),
        game(
            ["?", "Ada", "Ada", "????.??.??", "", "2100"],
            Outcome::BlackWin,
        ),
        game(["Cup", "?", "Çy", "0000.01.01", "0", "x"], Outcome::Unknown),
    ];
    let games: Vec<_> = four.iter().cycle().take(480).cloned().collect();
    let path = directory.0.join("games");
    grow(&path, &games, 320)?;
    assert_eq!(indexes(&fs::read(&path)?).len(), 2);
    Ok((path, games))
}

/// The numbers of all games that meet the conditions.
fn listed(database: &mut Database, conditions: &[Condition]) -> Result<Vec<u64>> {
    let query = GameQuery {
        conditions: conditions.to_vec(),
        ..GameQuery::default()
    };
    let list = database.query(&query, None)?;
    assert_eq!(list.total, list.rows.len());
    Ok(list.rows.iter().map(|row| row.number).collect())
}

fn part(name: &str) -> Name {
    Name::Part(name.to_owned())
}

fn whole(name: &str) -> Name {
    Name::Whole(name.to_owned())
}

fn by_games(kind: NameKind) -> NameQuery {
    NameQuery {
        kind,
        find: String::new(),
        sort: NameColumn::Games,
        descending: true,
    }
}

fn of_results(results: &[&str]) -> Condition {
    Condition::Results(results.iter().map(|&result| result.to_owned()).collect())
}

#[test]
fn names_are_found_in_part_or_whole_for_either_side() {
    let directory = Directory::new("named").unwrap();
    let (path, _) = named_games(&directory).unwrap();
    let white = |name| Condition::White(name);
    let black = |name| Condition::Black(name);
    let pair = |one, other| Condition::Pair(one, other);
    // The numbers stand for the four games of a round.
    for (conditions, expected) in [
        (vec![Condition::Player(whole("Ben"))], &[1, 2][..]),
        (vec![Condition::Player(whole("ben"))], &[]),
        (vec![Condition::Player(whole("Be"))], &[]),
        (vec![Condition::Player(part("be"))], &[1, 2]),
        (vec![white(whole("Ada"))], &[1, 3]),
        (vec![white(part("ada"))], &[1, 3]),
        (vec![black(whole("Ada"))], &[2, 3]),
        (vec![black(whole("Cy"))], &[]),
        (vec![black(part("cy"))], &[4]),
        (vec![white(whole("Ada")), black(part("ben"))], &[1]),
        (vec![pair(whole("Ada"), part("ben"))], &[1, 2]),
        (vec![pair(part("ben"), whole("Ada"))], &[1, 2]),
        // Ada plays both sides of the third game. Nobody else plays against themselves.
        (vec![pair(part("ada"), whole("Ada"))], &[3]),
        (vec![pair(whole("Ben"), whole("Ben"))], &[]),
        (vec![pair(whole("Ada"), part(""))], &[1, 2, 3]),
        (vec![Condition::Event(whole("Harbor"))], &[1, 2]),
        (vec![Condition::Event(whole("harbor"))], &[]),
        (vec![Condition::Event(part("arb"))], &[1, 2]),
        (vec![Condition::Years(0..=1990)], &[1, 4]),
        (
            vec![Condition::Years(0..=1990), Condition::Years(1990..=2001)],
            &[1],
        ),
        (
            vec![of_results(&["1-0", "*"]), of_results(&["*", "0-1"])],
            &[4],
        ),
        (vec![of_results(&[])], &[1, 2, 3, 4]),
        (
            vec![
                Condition::Ratings(RatedPlayers::One, 2600..=2700),
                black(whole("Ada")),
            ],
            &[2],
        ),
    ] {
        let rounds = (0..480).step_by(4);
        let expected = rounds.flat_map(|round| expected.iter().map(move |game| round + game));
        let expected: Vec<u64> = expected.collect();
        for mut database in [
            Database::open(&path).unwrap(),
            without_index(&path).unwrap(),
        ] {
            assert_eq!(
                listed(&mut database, &conditions).unwrap(),
                expected,
                "{conditions:?}"
            );
        }
    }
}

#[test]
fn a_name_list_adds_up_the_games_of_each_name() {
    let directory = Directory::new("name-tallies").unwrap();
    let (path, _) = named_games(&directory).unwrap();
    let database = Database::open(&path).unwrap();
    let plain = without_index(&path).unwrap();
    let row = |name: &str, games, half_points, finished, elo, years| NameRow {
        name: name.to_owned(),
        games,
        half_points,
        finished,
        elo,
        years,
    };
    // Ada plays both sides of 120 games, which count once and add the points of both.
    for (kind, games, expected) in [
        (
            NameKind::Player,
            vec![],
            vec![
                row("Ada", 360, 600, 480, Some(2650), Some((1990, 2001))),
                row("Ben", 240, 120, 240, Some(2501), Some((1990, 2001))),
                row("Çy", 120, 0, 0, None, None),
            ],
        ),
        (
            NameKind::Player,
            vec![of_results(&["1-0"])],
            vec![
                row("Ada", 120, 240, 120, Some(2600), Some((1990, 1990))),
                row("Ben", 120, 0, 120, Some(2501), Some((1990, 1990))),
            ],
        ),
        (
            NameKind::Event,
            vec![],
            vec![
                row("Harbor", 240, 360, 240, Some(2538), Some((1990, 2001))),
                row("Cup", 120, 0, 0, None, None),
            ],
        ),
    ] {
        for database in [&database, &plain] {
            let found = database.names(&by_games(kind), NonZeroUsize::MIN, &games);
            let found = found.unwrap();
            assert_eq!(
                (found.total, found.rows),
                (expected.len(), expected.clone())
            );
        }
    }
}

/// Games of a few names that come up often and many that seldom do, so that each has its own
/// years, ratings and results.
fn games_of_many_names(count: usize) -> Vec<Game> {
    let mut random = Random(5);
    let players = ["Ada", "Ben", "Çy", "?"];
    let dates = ["", "1990?", "0000.01.01", "2001.05.01"];
    let ratings = ["", "0", "x", "2600"];
    let mut games = Vec::new();
    for _ in 0..count {
        let tags = [
            ("Event", ["Harbor", "Cup", "?", ""], "Open ", 0..120),
            ("White", players, "Cora C", 0..150),
            ("Black", players, "Cora C", 0..150),
            ("Date", dates, "", 1985..2015),
            ("UTCDate", dates, "", 1985..2015),
            ("WhiteElo", ratings, "", 2400..2700),
            ("BlackElo", ratings, "", 2400..2700),
        ];
        let tags = tags.map(|(name, often, seldom, numbers)| {
            if random.below(2) == 0 {
                return tag(name, often[random.below(4)]);
            }
            let number = usize::from(numbers.start) + random.below(numbers.end - numbers.start);
            tag(name, &format!("{seldom}{number}"))
        });
        let result = [
            Outcome::WhiteWin,
            Outcome::BlackWin,
            Outcome::Draw,
            Outcome::Unknown,
        ][random.below(4)];
        games.push(GameBuilder::new(tags.to_vec(), ChessPosition::default()).finish(result));
    }
    games
}

#[test]
fn name_lists_agree_with_and_without_an_index() {
    let directory = Directory::new("names").unwrap();
    let path = directory.0.join("games");
    let games = games_of_many_names(560);
    grow(&path, &games, 420).unwrap();
    assert_eq!(indexes(&fs::read(&path).unwrap()).len(), 2);
    let rows = rows::of(&games);
    let database = Database::open(&path).unwrap();
    let plain = without_index(&path).unwrap();
    let rated = Condition::Ratings(RatedPlayers::One, 2600..=2700);
    let named = [
        Condition::Player(part("ben")),
        Condition::Event(part("harb")),
        Condition::Years(2000..=2003),
    ];
    let mut compared = 0;
    for games in [
        vec![],
        vec![of_results(&["0-1", "*"])],
        vec![rated],
        named.to_vec(),
    ] {
        let with_white = [&games[..], &[Condition::White(whole("Ada"))]].concat();
        for kind in [NameKind::Player, NameKind::Event] {
            for sort in [
                NameColumn::Name,
                NameColumn::Games,
                NameColumn::Score,
                NameColumn::Elo,
                NameColumn::Years,
            ] {
                // Only one word of "Cora C12" begins with "cora", so "c" has to take the other.
                for (find, descending) in [("", false), ("", true), ("c", false), ("c cora", true)]
                {
                    let query = NameQuery {
                        find: find.to_owned(),
                        sort,
                        descending,
                        ..by_games(kind)
                    };
                    for conditions in [&games, &with_white] {
                        let expected = names(&matching(&rows, conditions), &query);
                        compared += expected.len();
                        for database in [&plain, &database] {
                            for page in [1, 2].map(NonZeroUsize::new) {
                                let found = database.names(&query, page.unwrap(), conditions);
                                let found = found.unwrap();
                                assert_eq!(found.total, expected.len());
                                let expected = on_page(&expected, page);
                                assert_eq!(found.rows, expected, "{query:?} {conditions:?}");
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(compared > 10_000, "{compared}");
}

#[test]
fn every_page_agrees_with_and_without_an_index() {
    const TEXTS: [&str; 12] = [
        "",
        "?",
        "A",
        "Aa, B",
        "Aab",
        "Åsa",
        "Open 1",
        "Open 12",
        "Open 2",
        "Zoë",
        "a",
        "\u{10ffff}",
    ];
    const DATES: [&str; 12] = [
        "",
        "1",
        "18??.??.??",
        "199?.??.??",
        "1999",
        "1999.12.31",
        "2000-01-01",
        "2000.01.01",
        "2000.??.??",
        "2001.02.03",
        "????.??.??",
        "x",
    ];
    let directory = Directory::new("pages").unwrap();
    let path = directory.0.join("games");
    let mut random = Random(77);
    let mut games = Vec::new();
    for _ in 0..2050 {
        let mut text = |texts: [&'static str; 12]| texts[random.below(12)];
        let tags = vec![
            tag("White", text(TEXTS)),
            tag("Black", text(TEXTS)),
            tag("Event", text(TEXTS)),
            tag("Date", text(DATES)),
        ];
        games.push(GameBuilder::new(tags, ChessPosition::default()).finish(Outcome::Unknown));
    }
    grow(&path, &games, 2000).unwrap();
    let rows = rows::of(&games);
    let mut plain = without_index(&path).unwrap();
    let mut database = Database::open(&path).unwrap();
    for sort in [
        GameColumn::White,
        GameColumn::Black,
        GameColumn::Date,
        GameColumn::Event,
    ] {
        for (descending, years) in [
            (false, None),
            (true, None),
            (false, Some(1999..=2000)),
            (true, Some(1999..=2000)),
        ] {
            let query = GameQuery {
                conditions: years.map(Condition::Years).into_iter().collect(),
                sort,
                descending,
            };
            let expected = list(&rows, &query);
            assert!(expected.len() > 600, "{}", expected.len());
            assert_page(&mut [&mut plain], &query, None, &expected).unwrap();
            for page in 1..=22 {
                assert_page(&mut [&mut database], &query, Some(page), &expected).unwrap();
            }
        }
    }
}

#[test]
fn ratings_and_codes_agree_with_and_without_an_index() {
    let directory = Directory::new("ratings").unwrap();
    let path = directory.0.join("games");
    let mut games = varied_games(700).unwrap();
    for (index, game) in games.iter_mut().enumerate() {
        let tags = vec![
            tag("White", ["Åsa", "Bo", "Cy"][index % 3]),
            tag("Date", ["1999.01.01", "2003.??.??"][index / 2 % 2]),
            tag("ECO", ["A04", "b90/05", "E99", "F04", "?"][index % 5]),
            tag("WhiteElo", ["2500", " 2600 ", "0", "x"][index / 2 % 4]),
            tag("BlackElo", ["2700", "2400", "2600"][index % 3]),
        ];
        *game = GameBuilder::new(tags, ChessPosition::default()).finish(game.result());
    }
    grow(&path, &games, 650).unwrap();
    let rows = rows::of(&games);
    let mut plain = without_index(&path).unwrap();
    let mut database = Database::open(&path).unwrap();
    for (ranges, total) in [
        (
            vec![Condition::Ratings(RatedPlayers::Both, 2500..=2700)],
            235,
        ),
        (
            vec![Condition::Ratings(RatedPlayers::One, 2700..=3000)],
            234,
        ),
        (
            vec![Condition::Ratings(RatedPlayers::Average, 2550..=2600)],
            176,
        ),
        (vec![Condition::Codes(100..=199)], 140),
        (vec![Condition::Codes(400..=u16::MAX)], 140),
        (
            vec![
                Condition::Ratings(RatedPlayers::Both, 2500..=2600),
                Condition::Codes(0..=199),
            ],
            48,
        ),
    ] {
        assert_eq!(matching(&rows, &ranges).len(), total, "{ranges:?}");
        for years in [None, Some(Condition::Years(2000..=2003))] {
            for player in [None, Some(Condition::Player(part("o")))] {
                for sort in [GameColumn::Number, GameColumn::White] {
                    let others = [&player, &years].into_iter().flatten();
                    let query = GameQuery {
                        conditions: ranges.iter().chain(others).cloned().collect(),
                        sort,
                        descending: true,
                    };
                    let expected = list(&rows, &query);
                    assert_page(&mut [&mut plain, &mut database], &query, Some(1), &expected)
                        .unwrap();
                }
            }
        }
    }
}

#[test]
fn combined_filters_agree_with_and_without_an_index() {
    let directory = Directory::new("filters").unwrap();
    let path = directory.0.join("games");
    let mut games = varied_games(700).unwrap();
    // Known years, and unknown ones that sort before, between and behind them.
    let dates = [
        "1997",
        "2004.01.09",
        "2003.02.??",
        "1",
        "2000-01-01",
        "x",
        "199?.??.??",
        "9999",
    ];
    for (index, game) in games
        .iter_mut()
        .enumerate()
        .filter(|(index, _)| index % 2 == 0)
    {
        let tags = vec![
            tag(
                "White",
                ["\u{212a}arpov", "KARPOV", "\u{130}var", "Karp"][index / 2 % 4],
            ),
            tag("Black", "Åsa"),
            tag("Date", dates[index / 8 % 8]),
        ];
        *game = GameBuilder::new(tags, ChessPosition::default()).finish(game.result());
    }
    grow(&path, &games, 650).unwrap();
    let rows = rows::of(&games);
    let mut plain = without_index(&path).unwrap();
    let mut database = Database::open(&path).unwrap();
    let commented = Condition::Annotations(AnnotationQuery {
        kinds: vec![AnnotationKind::Comment],
        ..AnnotationQuery::default()
    });
    let mut matches = 0;
    let mut with_comment = 0;
    // The other games with a comment have lost it above.
    let has_comment = |row: &&PgnGameRow| row.number % 11 == 4 && row.number.is_multiple_of(2);
    let rows_with_comment: Vec<_> = rows.iter().filter(has_comment).cloned().collect();
    for players in [
        &[][..],
        &["karpov"],
        &["KARP", "åsa"],
        &["asa", "i"],
        &["player 3", "bo"],
    ] {
        for events in [&[][..], &["and", "BREAK"]] {
            for years in [None, Some(1998..=2003), Some(2003..=9999)] {
                for results in [&[][..], &["1-0", "*"], &["won"]] {
                    let players = players.iter().map(|name| Condition::Player(part(name)));
                    let events = events.iter().map(|name| Condition::Event(part(name)));
                    let conditions: Vec<_> = players
                        .chain(events)
                        .chain(years.clone().map(Condition::Years))
                        .chain([of_results(results)])
                        .collect();
                    let all = matching(&rows, &conditions);
                    let commented_ones = matching(&rows_with_comment, &conditions);
                    for (sort, descending) in [
                        GameColumn::Number,
                        GameColumn::White,
                        GameColumn::Result,
                        GameColumn::Date,
                    ]
                    .into_iter()
                    .flat_map(|sort| [(sort, false), (sort, true)])
                    {
                        let mut query = GameQuery {
                            conditions: Vec::new(),
                            sort,
                            descending,
                        };
                        let all = list(&all, &query);
                        let commented_ones = list(&commented_ones, &query);
                        query.conditions.clone_from(&conditions);
                        for page in [None, Some(1), Some(3)] {
                            let databases = &mut [&mut plain, &mut database];
                            matches += assert_page(databases, &query, page, &all).unwrap();
                        }
                        query.conditions.push(commented.clone());
                        assert_page(&mut [&mut plain], &query, None, &commented_ones).unwrap();
                        for page in [None, Some(1), Some(3)] {
                            let databases = &mut [&mut database];
                            let games = assert_page(databases, &query, page, &commented_ones);
                            with_comment += games.unwrap();
                        }
                    }
                }
            }
        }
    }
    assert!(matches > 10_000, "{matches}");
    assert!(with_comment > 1_000, "{with_comment}");
    // The Kelvin sign is a K for a search that ignores case.
    let karpov = [Condition::Player(part("karpov"))];
    assert_eq!(listed(&mut database, &karpov).unwrap().len(), 176);
}

#[test]
fn a_game_has_to_meet_every_condition_about_its_moves() -> Result<()> {
    let directory = Directory::new("every-condition")?;
    let path = directory.0.join("games");
    let games = [
        "1. e4 d6 2. d4 e5 3. dxe5 dxe5 4. Qxd8+ {No queens} Kxd8 *",
        "1. e4 e5 2. d4 exd4 3. Qxd4 Qf6 4. Qxf6 {No queens} Nxf6 *",
        "1. e4 d5 2. e5 {Space} *",
        "1. e4 d6 2. d4 e5 3. dxe5 dxe5 4. Qxd8+ Kxd8 *",
    ]
    .map(|pgn| {
        zobrist_core::pgn::read_single_game(pgn.as_bytes())
            .unwrap()
            .game
    });
    store(&path, &games)?;
    let mut database = Database::open(&path)?;
    let no_queens = || SideMaterial {
        queens: 0..=0,
        ..any()
    };
    // Each condition alone leaves out one game.
    let wanted = [
        (
            Condition::Annotations(AnnotationQuery {
                kinds: vec![AnnotationKind::Comment],
                ..AnnotationQuery::default()
            }),
            [1, 2, 3],
        ),
        (
            Condition::Material(MaterialQuery {
                white: no_queens(),
                black: no_queens(),
                bishops: None,
                reversed: false,
                positions: NonZeroUsize::MIN,
            }),
            [1, 2, 4],
        ),
        (
            Condition::Placement(PlacementQuery {
                pieces: "8/8/8/4P3/8/8/8/8".parse().unwrap(),
                exact: false,
                reversed: false,
            }),
            [1, 3, 4],
        ),
    ];
    for (first, with_first) in &wanted {
        assert_eq!(listed(&mut database, slice::from_ref(first))?, with_first);
        for (second, with_second) in &wanted {
            let mut both = with_first.to_vec();
            both.retain(|number| with_second.contains(number));
            let conditions = [first.clone(), second.clone()];
            let found = listed(&mut database, &conditions)?;
            assert_eq!(found, both, "{conditions:?}");
        }
    }
    let all = wanted.map(|(condition, _)| condition);
    assert_eq!(listed(&mut database, &all)?, [1]);
    Ok(())
}

#[test]
fn a_stopped_search_gives_no_answer_and_the_next_one_a_whole_one() {
    let directory = Directory::new("stop").unwrap();
    let path = directory.0.join("games");
    grow(&path, &varied_games(700).unwrap(), 650).unwrap();
    let start = Condition::Placement(PlacementQuery {
        pieces: *ChessPosition::default().board(),
        exact: true,
        reversed: false,
    });
    let commented = Condition::Annotations(AnnotationQuery {
        kinds: vec![AnnotationKind::Comment],
        ..AnnotationQuery::default()
    });
    let players = NameQuery {
        kind: NameKind::Player,
        find: String::new(),
        sort: NameColumn::Name,
        descending: false,
    };
    for database in [
        without_index(&path).unwrap(),
        Database::open(&path).unwrap(),
    ] {
        for condition in [&start, &commented] {
            let query = GameQuery {
                conditions: vec![condition.clone()],
                ..GameQuery::default()
            };
            let stop = Arc::new(AtomicBool::new(true));
            let mut stopped = database.stopped_by(Arc::clone(&stop));
            let list = stopped.query(&query, None);
            assert!(matches!(list, Err(OpenError::Stopped)), "{list:?}");
            let names = stopped.names(&players, NonZeroUsize::MIN, &query.conditions);
            assert!(matches!(names, Err(OpenError::Stopped)), "{names:?}");
            let prepared = stopped.preparation("Player 3", &query.conditions);
            assert!(matches!(prepared, Err(OpenError::Stopped)), "{prepared:?}");

            // The clone and the database share what earlier searches found.
            let whole = Database::open(&path).unwrap().query(&query, None).unwrap();
            assert!(whole.total > 0);
            let after = database.clone().query(&query, None).unwrap();
            assert_eq!(after.rows, whole.rows);
            stop.store(false, Ordering::Relaxed);
            assert_eq!(stopped.query(&query, None).unwrap().rows, whole.rows);
        }
    }
}

/// Checks that a collection holds exactly these games and finds them by their positions.
fn assert_holds(path: &Path, games: &[Game]) -> Result<()> {
    let mut database = Database::open(path)?;
    assert_eq!(database.game_count(), games.len() as u64);
    for (target, games) in &occurrences(games) {
        // Every shared position and a sample of those in one game.
        if games.len() == 1 && games[0].row.number % 7 != 1 {
            continue;
        }
        let san = games[0].next.as_ref().map(|(_, san)| san.as_str());
        assert_answer(&database, target, games, None, 1, None);
        assert_answer(&database, target, games, san, 1, Some(&(1990..=2003)));
        assert_answer(&database, target, games, None, 2, None);
    }
    let read: Vec<_> = database.games()?.collect::<std::result::Result<_, _>>()?;
    assert_eq!(read, games);
    Ok(())
}

#[test]
fn games_added_one_by_one_are_found_like_games_stored_at_once() {
    let directory = Directory::new("added").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(420).unwrap();
    store(&path, &games[..0]).unwrap();
    for (count, game) in (1..).zip(&games) {
        let number = u64::try_from(count).unwrap();
        assert_eq!(append_database_game(&path, game).unwrap().number, number);
        if ![127, 128, 420].contains(&count) {
            continue;
        }
        assert_holds(&path, &games[..count]).unwrap();
    }
}

#[test]
fn a_replaced_game_is_found_like_one_that_was_stored_there_at_once() {
    let directory = Directory::new("replaced").unwrap();
    let path = directory.0.join("games");
    let mut games = varied_games(604).unwrap();
    let others = games.split_off(600);
    // Two indexes and a few games without one.
    grow(&path, &games, 400).unwrap();
    assert_eq!(indexes(&fs::read(&path).unwrap()).len(), 2);
    let mut snapshot = Database::open(&path).unwrap();
    let before = games.clone();
    for (place, other) in [599, 400, 399, 1].into_iter().zip(others) {
        let number = NonZeroU64::new(place as u64 + 1).unwrap();
        let id = Database::open(&path).unwrap().id();
        let replaced = replace_database_game(&path, id, number, &other, &games[place]).unwrap();
        assert_eq!(replaced.number, number.get());
        assert!(replaced.sync_error.is_none());
        games[place] = other;
        assert_holds(&path, &games).unwrap();
        assert_ne!(indexes(&fs::read(&path).unwrap()), []);
        let database = Database::open(&path).unwrap();
        database.verify().unwrap();
        let from: Vec<_> = database
            .games_starting_at(number)
            .unwrap()
            .map(|game| game.unwrap())
            .collect();
        assert_eq!(from, games[place..]);
    }
    let kept: Vec<_> = snapshot
        .games()
        .unwrap()
        .map(|game| game.unwrap())
        .collect();
    assert_eq!(kept, before);
}

#[test]
fn an_append_leaves_the_bytes_of_the_other_games_alone() {
    let directory = Directory::new("in-place").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(700).unwrap();
    store(&path, &games[..600]).unwrap();
    let before = fs::read(&path).unwrap();
    let mut snapshot = Database::open(&path).unwrap();
    let opened = snapshot.clone();
    for game in &games[600..] {
        append_database_game(&path, game).unwrap();
    }
    let after = fs::read(&path).unwrap();
    // Only the place of the newest state changes in the bytes that were there.
    assert!(after[..12] == before[..12]);
    assert!(after[28..before.len()] == before[28..]);
    assert!(after.len() < 3 * before.len());

    // What was open before still shows the collection as it was.
    let occurrences = occurrences(&games[..600]);
    for (target, games) in occurrences.iter().take(2000) {
        assert_answer(&opened, target, games, None, 1, None);
    }
    let kept: Vec<_> = snapshot
        .games()
        .unwrap()
        .map(|game| game.unwrap())
        .collect();
    assert_eq!(kept, games[..600]);
    for number in [1, 2, 128, 130, 599, 600, 601, 900] {
        let first = NonZeroU64::new(number).unwrap();
        let read: Vec<_> = snapshot
            .games_starting_at(first)
            .unwrap()
            .map(|game| game.unwrap())
            .collect();
        let start = usize::try_from(number - 1).unwrap().min(600);
        assert_eq!(read, games[start..600]);
    }
    let current = Database::open(&path).unwrap();
    assert_eq!(current.game_count(), 700);
    assert_eq!(
        snapshot.file_identity().unwrap(),
        current.file_identity().unwrap()
    );
}

#[test]
fn damage_never_changes_an_answer() {
    let directory = Directory::new("damaged").unwrap();
    let path = directory.0.join("games");
    let games: Vec<_> = (0..140)
        .map(|number| {
            let moves = if number < 136 { "e4 e5" } else { "d4 d5" };
            let white = format!("Player {}", number / 21);
            play(
                &[("White", white.as_str()), ("Date", "2001.01.01")],
                moves,
                Outcome::WhiteWin,
            )
            .unwrap()
        })
        .collect();
    store(&path, &games).unwrap();
    let targets = ["e4", "d4", "d4 d5", "e4 e5 Nf3"].map(|moves| after(moves).unwrap());
    let years = 2000..=2002;
    let by_name = GameQuery {
        conditions: vec![Condition::Player(part("er 5"))],
        ..GameQuery::default()
    };
    let answers = |database: &Database| {
        let mut list = database.clone();
        let games = list.query(&by_name, None).unwrap();
        let page = list.query(&GameQuery::default(), Some(NonZeroUsize::MIN));
        let names = [NameKind::Player, NameKind::Event].map(|kind| {
            let query = NameQuery {
                kind,
                find: String::new(),
                sort: NameColumn::Elo,
                descending: true,
            };
            let found = database.names(&query, NonZeroUsize::MIN, &[]);
            found.unwrap()
        });
        let positions = targets.each_ref().map(|target| {
            let all = search(database, target, None, 1, None).unwrap();
            format!(
                "{all:?} {:?}",
                search(database, target, None, 1, Some(&years)).unwrap()
            )
        });
        format!("{games:?} {:?} {names:?} {positions:?}", page.unwrap())
    };
    let expected = answers(&without_index(&path).unwrap());
    let bytes = fs::read(&path).unwrap();
    let index = indexes(&bytes)[0].clone();
    let mut changed = bytes.clone();
    // Every byte would take a minute. Seven meets each byte of the numbers in turn.
    for offset in index.step_by(7) {
        changed[offset] ^= 1;
        fs::write(&path, &changed).unwrap();
        let mut database = Database::open(&path).unwrap();
        assert!(answers(&database) == expected, "changed byte {offset}");
        let game = database.game(NonZeroU64::new(137).unwrap()).unwrap();
        assert_eq!(game.as_ref(), Some(&games[136]), "changed byte {offset}");
        changed[offset] ^= 1;
    }
}

#[test]
fn damage_never_joins_other_games_of_two_collections() {
    let directory = Directory::new("damaged-shared").unwrap();
    let paths = ["first", "second"].map(|name| directory.0.join(name));
    let games: Vec<_> = (0..180)
        .map(|number| {
            let moves = if number % 9 == 0 { "d4 d5" } else { "e4 e5" };
            let white = format!("Player {}", number % 11);
            let tags = [("White", white.as_str()), ("Black", "Bea")];
            play(&tags, moves, Outcome::WhiteWin).unwrap()
        })
        .collect();
    store(&paths[0], &games[..135]).unwrap();
    store(&paths[1], &games[24..]).unwrap();
    let targets = ["e4", "d4 d5"].map(|moves| after(moves).unwrap());
    let answers = |sources: &[Database]| {
        targets.each_ref().map(|target| {
            let page = NonZeroUsize::MIN;
            let found = Database::compare_position(sources, target, None, None, page);
            format!("{:?}", found.unwrap())
        })
    };
    let expected = answers(&paths.each_ref().map(|path| without_index(path).unwrap()));
    for path in &paths {
        let bytes = fs::read(path).unwrap();
        let index = indexes(&bytes)[0].clone();
        let mut changed = bytes.clone();
        for offset in index.step_by(29) {
            changed[offset] ^= 1;
            fs::write(path, &changed).unwrap();
            let sources = paths.each_ref().map(|path| Database::open(path).unwrap());
            assert!(answers(&sources) == expected, "changed byte {offset}");
            changed[offset] ^= 1;
        }
        fs::write(path, &bytes).unwrap();
    }
}

#[test]
fn many_callers_share_one_index() {
    let directory = Directory::new("callers").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(400).unwrap();
    store(&path, &games).unwrap();
    let database = Database::open(&path).unwrap();
    let occurrences = occurrences(&games);
    thread::scope(|scope| {
        for caller in 0..8 {
            let (database, occurrences) = (database.clone(), &occurrences);
            scope.spawn(move || {
                for (target, games) in occurrences.iter().skip(caller).step_by(8) {
                    assert_answer(&database, target, games, None, 1, None);
                    let years = Some(&(1998..=1998));
                    assert_answer(&database, target, games, None, 1, years);
                }
            });
        }
    });
}

/// No system grants a stack of 2^47 bytes, so in this process no thread can be started.
#[cfg(unix)]
#[test]
fn answers_stay_the_same_when_no_more_threads_can_be_started() -> Result<()> {
    let output = process::Command::new(env::current_exe()?)
        .args([
            "--exact",
            "every_position_of_every_game_gets_the_answer_of_a_replay",
            "searches_across_collections_agree_with_and_without_an_index",
        ])
        .env("RUST_MIN_STACK", (1_u64 << 47).to_string())
        .output()?;
    let report = String::from_utf8(output.stdout)?;
    assert!(output.status.success(), "{report}");
    assert!(report.contains("2 passed"), "{report}");
    Ok(())
}

#[test]
fn a_collection_has_the_documented_layout() {
    let directory = Directory::new("layout").unwrap();
    let path = directory.0.join("games");
    store(&path, &varied_games(128).unwrap()).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(bytes[..12], *b"ZOBRIST\0\x06\0\0\0");
    let state = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
    let state = usize::try_from(state).unwrap();
    let end = state + 68 + 68 + 16;
    assert_eq!(bytes.len(), end + 32);
    // Leave out the ID, the time and name of the save, its checksum and that of the state.
    bytes[24..28].fill(0);
    bytes[end + 28..].fill(0);
    bytes[state + 8..state + 16].fill(0);
    bytes[state + 24..state + 36].fill(0);
    bytes[state + 52..state + 68].fill(0);
    // Raise the format version whenever this changes, unless the program before the change reads and
    // extends the new files too.
    assert_eq!(
        (bytes.len(), crc32fast::hash(&bytes)),
        (16841, 3_056_368_113)
    );
}

#[test]
fn annotated_games_are_found_with_and_without_an_index() {
    let directory = Directory::new("annotated").unwrap();
    let path = directory.0.join("games");
    let mut games = varied_games(700).unwrap();
    for (index, game) in games.iter_mut().enumerate() {
        if index % 7 == 3 {
            let mut annotated =
                GameBuilder::new(vec![tag("White", "Bo")], ChessPosition::default());
            annotated.play("e4".parse().unwrap()).unwrap();
            annotated.annotate(AnnotationSymbol(4)).unwrap();
            annotated.comment("[%cal Ge2e4] A rare\nblunder".to_owned());
            annotated.play("e5".parse().unwrap()).unwrap();
            annotated.begin_variation().unwrap();
            annotated.play("c5".parse().unwrap()).unwrap();
            annotated.annotate(AnnotationSymbol::NOVELTY).unwrap();
            annotated.end_variation();
            // The file marks this comment, because it stands before its move.
            annotated.comment("[%zobrist literal] quoted".to_owned());
            *game = annotated.finish(Outcome::WhiteWin);
        }
    }
    grow(&path, &games, 650).unwrap();
    let every = |number: u64| number % 7 == 4;
    let none = |_| false;
    for (query, expected) in [
        (
            AnnotationQuery {
                text: "a RARE blunder".to_owned(),
                ..AnnotationQuery::default()
            },
            &every as &dyn Fn(u64) -> bool,
        ),
        (
            AnnotationQuery {
                text: "cal".to_owned(),
                ..AnnotationQuery::default()
            },
            &none,
        ),
        (
            AnnotationQuery {
                text: "zobrist literal".to_owned(),
                ..AnnotationQuery::default()
            },
            &every,
        ),
        (
            AnnotationQuery {
                kinds: vec![
                    AnnotationKind::Comment,
                    AnnotationKind::Variation,
                    AnnotationKind::Shape,
                    AnnotationKind::Novelty,
                ],
                symbols: vec![AnnotationSymbol(2), AnnotationSymbol(4)],
                ..AnnotationQuery::default()
            },
            &every,
        ),
        (
            AnnotationQuery {
                symbols: vec![AnnotationSymbol(2)],
                ..AnnotationQuery::default()
            },
            &none,
        ),
    ] {
        let query = Condition::Annotations(query);
        for mut database in [
            Database::open(&path).unwrap(),
            without_index(&path).unwrap(),
        ] {
            // The second and third question add games to what the first one read. The last one is
            // about fewer games again.
            for player in [
                Some("Player 3"),
                Some("Bo"),
                None,
                Some("Player 3"),
                Some("Bo"),
            ] {
                let among = player.map(|player| Condition::Player(whole(player)));
                let conditions: Vec<_> = among.into_iter().chain([query.clone()]).collect();
                let has_player = |game: &Game| {
                    let plays = |side| game.tag(side) == player;
                    player.is_none() || plays("White") || plays("Black")
                };
                let matching = (1..)
                    .zip(&games)
                    .filter(|(number, game)| has_player(game) && expected(*number));
                let matching: Vec<_> = matching.map(|(number, _)| number).collect();
                assert_eq!(
                    listed(&mut database, &conditions).unwrap(),
                    matching,
                    "{conditions:?}"
                );
            }
        }
    }
}

/// Asks among the games of some years, then among all and among the few again, with and without an
/// index.
/// Returns the fewest games that one of its searches had to find.
fn assert_finds_among_few_and_all(
    path: &Path,
    games: &[Game],
    condition: &Condition,
    expected: &[bool],
) -> Result<usize> {
    let years = 1998..=2003;
    let is_known = |game: &Game| {
        let year = game.tag("Date").and_then(|date| date.get(..4));
        matches!(year, Some("1998" | "2003"))
    };
    let of_these_years: Vec<_> = games.iter().map(is_known).collect();
    assert!((200..500).contains(&of_these_years.iter().filter(|known| **known).count()));
    let mut fewest = usize::MAX;
    for mut database in [Database::open(path)?, without_index(path)?] {
        for few in [true, false, true] {
            let years = few.then(|| Condition::Years(years.clone()));
            let conditions: Vec<_> = years.into_iter().chain([condition.clone()]).collect();
            let matching = (1..).zip(expected).zip(&of_these_years);
            let matching = matching.filter(|((_, matches), known)| **matches && (!few || **known));
            let matching: Vec<_> = matching.map(|((number, _), _)| number).collect();
            fewest = fewest.min(matching.len());
            assert_eq!(listed(&mut database, &conditions)?, matching);
        }
    }
    Ok(fewest)
}

/// A side with any pieces.
fn any() -> SideMaterial {
    SideMaterial {
        queens: 0..=9,
        rooks: 0..=9,
        bishops: 0..=9,
        knights: 0..=9,
        pawns: 0..=9,
    }
}

#[test]
fn games_with_a_material_are_found_with_and_without_an_index() {
    let directory = Directory::new("material").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(700).unwrap();
    grow(&path, &games, 650).unwrap();
    let query = |positions| MaterialQuery {
        white: SideMaterial {
            pawns: 7..=7,
            ..any()
        },
        black: SideMaterial {
            knights: 0..=1,
            ..any()
        },
        bishops: None,
        reversed: true,
        positions: NonZeroUsize::new(positions).unwrap(),
    };
    let mut matches = 0;
    for positions in [1, 4] {
        let expected = games.iter().map(|game| {
            let start = game.start_position().clone();
            let after = game.steps().map(|step| step.position_after());
            let mut in_a_row = 0;
            std::iter::once(start).chain(after).any(|position| {
                let count = |side: Color| {
                    let count = |piece| position.board().pieces(side, piece).count();
                    (count(Piece::Pawn), count(Piece::Knight))
                };
                let [white, black] = [count(Color::White), count(Color::Black)];
                let fits = white.0 == 7 && black.1 < 2 || black.0 == 7 && white.1 < 2;
                in_a_row = if fits { in_a_row + 1 } else { 0 };
                in_a_row == positions
            })
        });
        let expected: Vec<bool> = expected.collect();
        matches += expected.iter().filter(|matches| **matches).count();
        let material = Condition::Material(query(positions));
        assert_finds_among_few_and_all(&path, &games, &material, &expected).unwrap();
    }
    assert!((50..1350).contains(&matches), "{matches}");
}

#[test]
fn a_material_search_counts_every_kind_of_piece() -> Result<()> {
    let directory = Directory::new("kinds")?;
    let path = directory.0.join("games");
    // In each game White has one piece besides the king, each time of another kind.
    let games = ["Q", "R", "B", "N", "P"].map(|piece| {
        let fen = format!("4k3/8/8/8/8/8/{piece}7/4K3 w - - 0 1");
        let start = position(&fen, CastlingRules::Standard).unwrap();
        GameBuilder::new(Vec::new(), start).finish(Outcome::Unknown)
    });
    store(&path, &games)?;
    let mut database = Database::open(&path)?;
    for (kind, number) in (1..=5).enumerate() {
        let mut white = any();
        let counts = [
            &mut white.queens,
            &mut white.rooks,
            &mut white.bishops,
            &mut white.knights,
            &mut white.pawns,
        ];
        *counts[kind] = 1..=1;
        let material = Condition::Material(MaterialQuery {
            white,
            black: any(),
            bishops: None,
            reversed: false,
            positions: NonZeroUsize::MIN,
        });
        let found = listed(&mut database, slice::from_ref(&material))?;
        assert_eq!(found, [number], "{material:?}");
    }
    Ok(())
}

#[test]
fn a_material_that_comes_back_has_to_last_long_enough_again() -> Result<()> {
    let directory = Directory::new("comes-back")?;
    let path = directory.0.join("games");
    // White has a queen in the first position. Black takes it, and White promotes to a new one,
    // which the first game shows in two positions and the second game in three.
    let moves = ["Rxa1+", "Kd2", "Kd7", "h8=Q", "Ke7", "Qxa1"];
    let games = [&moves[..5], &moves].map(|moves| {
        let start = position("4k3/7P/8/8/8/8/r7/Q3K3 b - - 0 1", CastlingRules::Standard);
        let mut game = GameBuilder::new(Vec::new(), start.unwrap());
        for san in moves {
            game.play(san.parse().unwrap()).unwrap();
        }
        game.finish(Outcome::Unknown)
    });
    store(&path, &games)?;
    let mut database = Database::open(&path)?;
    for (positions, expected) in [(2, &[1, 2][..]), (3, &[2]), (4, &[])] {
        let material = Condition::Material(MaterialQuery {
            white: SideMaterial {
                queens: 1..=1,
                ..any()
            },
            black: any(),
            bishops: None,
            reversed: false,
            positions: NonZeroUsize::new(positions).unwrap(),
        });
        let found = listed(&mut database, &[material])?;
        assert_eq!(found, expected, "{positions} in a row");
    }
    Ok(())
}

#[test]
fn games_with_one_bishop_each_are_found_by_the_colours_of_their_squares() {
    let directory = Directory::new("bishops").unwrap();
    let path = directory.0.join("games");
    // Random games seldom come down to one bishop each. These do, or only nearly.
    let certain = [
        "4kb2/8/8/8/8/8/8/4KB2 w - - 0 1",
        "2b1k3/8/8/8/8/8/8/4KB2 w - - 0 1",
        "4kb2/8/8/8/8/8/8/2B1KB2 w - - 0 1",
        "2b1k3/8/8/8/8/8/8/2B1KB2 w - - 0 1",
        "4k3/8/8/8/8/8/8/4KB2 w - - 0 1",
    ];
    let certain = |date: Option<&str>| {
        certain.map(|fen| {
            let start = position(fen, CastlingRules::Standard).unwrap();
            let tags = date.map(|date| tag("Date", date)).into_iter().collect();
            let mut game = GameBuilder::new(tags, start);
            game.play("Ke2".parse().unwrap()).unwrap();
            game.finish(Outcome::Unknown)
        })
    };
    // They come first, so that the index holds them, and again at the end, where it does not.
    // Each time once from a year that the search for a few years takes and once without a date.
    let mut games = Vec::new();
    games.extend(certain(Some("1998.05.17")));
    games.extend(certain(None));
    games.extend(varied_games(700).unwrap());
    games.extend(certain(Some("2003.11.02")));
    games.extend(certain(None));
    grow(&path, &games, 650).unwrap();
    // Like a1, a square is dark if its file and its rank are both even or both odd.
    let is_dark = |square: Square| (square.file() + square.rank()).is_multiple_of(2);
    for squares in [BishopSquares::Same, BishopSquares::Opposite] {
        let expected = games.iter().map(|game| {
            let start = game.start_position().clone();
            let after = game.steps().map(|step| step.position_after());
            std::iter::once(start).chain(after).any(|position| {
                let bishops = |side| position.board().pieces(side, Piece::Bishop);
                let [white, black] = [bishops(Color::White), bishops(Color::Black)];
                let (Some(first), Some(second)) = (white.first(), black.first()) else {
                    return false;
                };
                let differ = is_dark(first) != is_dark(second);
                white.count() == 1
                    && black.count() == 1
                    && differ == (squares == BishopSquares::Opposite)
            })
        });
        let expected: Vec<bool> = expected.collect();
        let matches = expected.iter().filter(|matches| **matches).count();
        assert!((6..100).contains(&matches), "{squares:?}: {matches}");
        let material = Condition::Material(MaterialQuery {
            white: any(),
            black: any(),
            bishops: Some(squares),
            reversed: false,
            positions: NonZeroUsize::MIN,
        });
        let fewest = assert_finds_among_few_and_all(&path, &games, &material, &expected).unwrap();
        assert!(fewest >= 2, "{squares:?}: {fewest}");
    }
}

#[test]
fn games_with_pieces_on_their_squares_are_found_with_and_without_an_index() {
    let directory = Directory::new("placement").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(700).unwrap();
    grow(&path, &games, 650).unwrap();
    let boards: Vec<Vec<Board>> = games
        .iter()
        .map(|game| {
            let after = game.steps().map(|step| step.position_after());
            std::iter::once(game.start_position().clone())
                .chain(after)
                .map(|position| *position.board())
                .collect()
        })
        .collect();
    let late = *boards[99].last().unwrap();
    let few = {
        let mut pieces = Board::empty();
        for square in late.occupied().into_iter().step_by(5) {
            let (color, piece) = late.at(square).unwrap();
            pieces.put(square, color, piece);
        }
        pieces
    };
    for (pieces, exact) in [(few, false), (late, true)] {
        for reversed in [false, true] {
            let mut wanted = vec![pieces];
            if reversed {
                wanted.push(pieces.mirrored());
            }
            let expected: Vec<bool> = boards
                .iter()
                .map(|boards| {
                    boards.iter().any(|board| {
                        wanted.iter().any(|wanted| {
                            let stands = |square| board.at(square) == wanted.at(square);
                            wanted.occupied().into_iter().all(stands) && (!exact || wanted == board)
                        })
                    })
                })
                .collect();
            assert!(expected[99]);
            assert!(expected.contains(&false));
            let query = PlacementQuery {
                pieces,
                exact,
                reversed,
            };
            let placement = Condition::Placement(query);
            assert_finds_among_few_and_all(&path, &games, &placement, &expected).unwrap();
        }
    }
}

#[test]
fn a_reversed_placement_also_finds_the_other_side_with_the_same_pieces() -> Result<()> {
    let directory = Directory::new("reversed-placement")?;
    let path = directory.0.join("games");
    // White reaches e5 with a pawn, then Black reaches e4. In the last game both stop one short.
    let games = ["e4 d5 e5", "a3 e5 b3 e4", "e4 e5"]
        .map(|moves| play(&[], moves, Outcome::Unknown).unwrap());
    store(&path, &games)?;
    let mut database = Database::open(&path)?;
    for (reversed, expected) in [(false, &[1][..]), (true, &[1, 2])] {
        let placement = Condition::Placement(PlacementQuery {
            pieces: "8/8/8/4P3/8/8/8/8".parse().unwrap(),
            exact: false,
            reversed,
        });
        let found = listed(&mut database, &[placement])?;
        assert_eq!(found, expected, "reversed: {reversed}");
    }
    Ok(())
}

#[test]
fn a_changed_byte_of_an_index_is_reported_wherever_it_lies() {
    let directory = Directory::new("verified").unwrap();
    let path = directory.0.join("games");
    let games = varied_games(604).unwrap();
    grow(&path, &games, 400).unwrap();
    let bytes = fs::read(&path).unwrap();
    let ranges = indexes(&bytes);
    assert_eq!(ranges.len(), 2);
    assert!(Database::open(&path).unwrap().verify_index().is_ok());
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    // Every byte would take minutes. The step is a prime, so that it meets all kinds of regions.
    for place in ranges.into_iter().flat_map(|range| range.step_by(97)) {
        write_at(&file, &[bytes[place] ^ 1], place).unwrap();
        let database = Database::open(&path).unwrap();
        let checked = database.verify_index();
        assert!(matches!(checked, Err(OpenError::Damaged)), "byte {place}");
        write_at(&file, &[bytes[place]], place).unwrap();
    }
    let database = Database::open(&path).unwrap();
    assert!(database.verify_index().is_ok());
    assert!(database.verify().is_ok());
}

#[test]
fn a_missing_index_is_reported_only_for_many_games() {
    let directory = Directory::new("missing").unwrap();
    for (count, is_sound) in [(127, true), (128, false)] {
        let path = directory.0.join(count.to_string());
        store(&path, &varied_games(count).unwrap()).unwrap();
        assert!(Database::open(&path).unwrap().verify_index().is_ok());
        let mut bytes = fs::read(&path).unwrap();
        let state = usize::from_le_bytes(array::from_fn(|index| bytes[12 + index]));
        let stored = indexes(&bytes).len();
        // The newest state names no index any more.
        bytes[state + 48..state + 52].fill(0);
        bytes.truncate(bytes.len() - 32 - 16 * stored);
        let length = u32::try_from(bytes.len() - state).unwrap();
        bytes[20..24].copy_from_slice(&length.to_le_bytes());
        let checksum = crc32fast::hash(&bytes[state..]);
        bytes[24..28].copy_from_slice(&checksum.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        let database = Database::open(&path).unwrap();
        assert!(database.verify().is_ok());
        assert_eq!(database.verify_index().is_ok(), is_sound);
    }
}

/// The `dated_games` as they were stored before a date with dashes
/// had a year and before `UTCDate` counted.
const EARLIER_DATES: &[u8] = include_bytes!("fixtures/earlier-dates.zobrist");

/// 200 games whose tags name their day in five ways. Only some reach the second move.
fn dated_games() -> Result<Vec<Game>> {
    let ways: [&[(&str, &str)]; 5] = [
        &[("Event", "Dashes"), ("Date", "2024-03-01")],
        &[("Event", "Dots"), ("Date", "2024.05.02")],
        &[("Event", "UTC"), ("UTCDate", "2013.01.01")],
        &[("Event", "None")],
        &[
            ("Event", "Unknown"),
            ("Date", "????.??.??"),
            ("UTCDate", "2016.05.04"),
        ],
    ];
    let games = ways.iter().cycle().take(200).enumerate();
    games
        .map(|(index, tags)| {
            let moves = if index % 50 < 5 { "e4 e5" } else { "e4" };
            let players = [("White", "Ada"), ("Black", "Ben")];
            play(&[&players, *tags].concat(), moves, Outcome::WhiteWin)
        })
        .collect()
}

/// The numbers of the dated games whose place in each group of five is one of these.
fn every_fifth(places: &[u64]) -> Vec<u64> {
    let numbers = 1..=200;
    numbers
        .filter(|number| places.contains(&((number - 1) % 5)))
        .collect()
}

/// The dated games with an index that an earlier version wrote, and with a new one.
fn dated_collections(directory: &Directory) -> Result<[PathBuf; 2]> {
    let paths = ["earlier", "new"].map(|name| directory.0.join(name));
    fs::write(&paths[0], EARLIER_DATES)?;
    store(&paths[1], &dated_games()?)?;
    Ok(paths)
}

#[test]
fn position_limits_find_dashed_and_utc_dates_in_earlier_indexes_and_on_replay() -> Result<()> {
    let directory = Directory::new("date-limits")?;
    for path in dated_collections(&directory)? {
        for database in [Database::open(&path)?, without_index(&path)?] {
            for (day, date, place, terminal) in [
                (20_240_301, "2024-03-01", 0, [1, 51, 101, 151]),
                (20_130_101, "2013.01.01", 2, [3, 53, 103, 153]),
                (20_160_504, "2016.05.04", 4, [5, 55, 105, 155]),
            ] {
                let query = |target: &ChessPosition| {
                    database.compare_position_with_limits(
                        target,
                        NonZeroUsize::MIN,
                        Some(day..=day),
                        None,
                    )
                };
                let common = query(&after("e4")?)?;
                assert_eq!(common.total, 40);
                assert_eq!(numbers(&common), every_fifth(&[place]));
                assert_eq!(common.moves[0].cells[0].as_ref().unwrap().games, 4);
                assert!(common.rows.iter().all(|game| game.row.date == date));
                let rare = query(&after("e4 e5")?)?;
                assert_eq!(numbers(&rare), terminal);
                assert_eq!(rare.moves, []);
            }
        }
    }
    Ok(())
}

#[test]
fn a_date_with_dashes_has_a_year_also_in_an_earlier_index() {
    let directory = Directory::new("dashes").unwrap();
    for path in dated_collections(&directory).unwrap() {
        let years = 2024..=2024;
        let rows = rows::of(&dated_games().unwrap());
        let condition = Condition::Years(years.clone());
        assert_lists(&path, &rows, &condition, &every_fifth(&[0, 1])).unwrap();
        let mut database = Database::open(&path).unwrap();
        assert!(database.verify_index().is_ok());
        let events = by_games(NameKind::Event);
        let events = database.names(&events, NonZeroUsize::MIN, &[]).unwrap();
        let dashes = events.rows.iter().find(|row| row.name == "Dashes").unwrap();
        assert_eq!((dashes.games, dashes.years), (40, Some((2024, 2024))));
        let first = database.game(NonZeroU64::MIN).unwrap().unwrap();
        assert_eq!(first, dated_games().unwrap()[0]);
        // All games share the first position, and too few for a list share the second.
        for (moves, total) in [("e4", 80), ("e4 e5", 8)] {
            let found = search(&database, &after(moves).unwrap(), None, 1, Some(&years)).unwrap();
            assert_eq!(found.total, total, "{moves}");
            assert_eq!(numbers(&found)[..2], [1, 2], "{moves}");
        }
    }
}

#[test]
fn a_game_with_only_a_utc_date_shows_it_also_in_an_earlier_index() {
    let directory = Directory::new("utc").unwrap();
    let by_date = |path: &Path, descending, page| {
        let query = GameQuery {
            conditions: Vec::new(),
            sort: GameColumn::Date,
            descending,
        };
        let list = Database::open(path)?.query(&query, page)?;
        let dates = list.rows.into_iter().map(|row| (row.date, row.number));
        Ok::<_, Box<dyn Error>>(dates.collect::<Vec<_>>())
    };
    for path in dated_collections(&directory).unwrap() {
        for behind in [0, 1] {
            let mut database = Database::open(&path).unwrap();
            assert!(database.verify_index().is_ok());
            let rows = database.query(&GameQuery::default(), Some(NonZeroUsize::MIN));
            let dates: Vec<_> = rows.unwrap().rows.into_iter().map(|row| row.date).collect();
            let five = ["2024-03-01", "2024.05.02", "2013.01.01", "?", "2016.05.04"];
            assert_eq!(dates, five.repeat(20));

            // The order by date and its pages.
            let mut ordered: Vec<_> = (1..=200)
                .map(|number| (five[(number - 1) % 5].to_owned(), number as u64))
                .collect();
            ordered.extend((0..behind).map(|_| ("2013.01.01".to_owned(), 201)));
            ordered.sort();
            assert_eq!(by_date(&path, false, None).unwrap(), ordered);
            let page = by_date(&path, false, NonZeroUsize::new(2)).unwrap();
            assert_eq!(page, ordered[100..200]);
            ordered.sort_by(|(left, _), (right, _)| right.cmp(left));
            assert_eq!(by_date(&path, true, None).unwrap(), ordered);

            // The filter, the names and the page behind the first hundred games.
            let mut expected = every_fifth(&[2]);
            expected.extend((0..behind).map(|_| 201));
            let mut games = dated_games().unwrap();
            games.extend_from_within(2..2 + behind);
            let shown = rows::of(&games);
            for (year, expected) in [(2013, &expected), (2016, &every_fifth(&[4]))] {
                assert_lists(&path, &shown, &Condition::Years(year..=year), expected).unwrap();
            }
            let events = by_games(NameKind::Event);
            let events = database.names(&events, NonZeroUsize::MIN, &[]).unwrap();
            let years = |name| {
                events
                    .rows
                    .iter()
                    .find(|row| row.name == name)
                    .unwrap()
                    .years
            };
            assert_eq!(years("UTC"), Some((2013, 2013)));
            assert_eq!(years("Unknown"), Some((2016, 2016)));
            assert_eq!(years("None"), None);

            // All games share the first position, and too few for a list share the second.
            for (moves, total) in [("e4", 40 + behind), ("e4 e5", 4 + behind)] {
                let target = after(moves).unwrap();
                let years = 2013..=2013;
                let found = search(&database, &target, None, 1, Some(&years)).unwrap();
                assert_eq!(found.total, total, "{moves}");
                assert!(found.rows.iter().all(|game| game.row.date == "2013.01.01"));
                let plain = without_index(&path).unwrap();
                let without = search(&plain, &target, None, 1, Some(&years)).unwrap();
                let is_short = |number: &u64| moves == "e4" || (number - 1) % 50 < 5;
                let with_position = expected.iter().copied().filter(is_short);
                let with_position: Vec<_> = with_position.collect();
                assert_eq!(numbers(&found), with_position, "{moves}");
                assert_eq!(numbers(&without), with_position, "{moves}");
            }
            if behind == 0 {
                append_database_game(&path, &dated_games().unwrap()[2]).unwrap();
            }
        }
    }
}

#[test]
fn copies_with_only_a_utc_date_count_once_across_an_earlier_and_a_new_index() {
    let directory = Directory::new("utc-copies").unwrap();
    let paths = dated_collections(&directory).unwrap();
    let sources = paths.map(|path| Database::open(&path).unwrap());
    let years = 2013..=2013;
    let target = after("e4").unwrap();
    let found = Database::compare_position_filtered(
        &sources,
        &target,
        None,
        None,
        NonZeroUsize::MIN,
        Some(&years),
    )
    .unwrap();
    assert_eq!(found.total, 40);
    assert_eq!(found.rows[0].origins, [(0, 3), (1, 3)]);
}

fn every_game_matches(test: &str, pgn: &[u8], condition: Condition) -> Result<()> {
    let directory = Directory::new(test)?;
    let path = directory.0.join("games");
    let game = zobrist_core::pgn::read_single_game(pgn)
        .ok_or("invalid game fixture")?
        .game;
    let query = GameQuery {
        conditions: vec![condition],
        ..GameQuery::default()
    };
    for count in [1, 128] {
        let file = path.with_extension(count.to_string());
        store(&file, &vec![game.clone(); count])?;
        let found = Database::open(&file)?.query(&query, None)?;
        assert_eq!(found.total, count);
    }
    Ok(())
}

#[test]
fn a_second_queen_can_come_from_a_promotion() -> Result<()> {
    every_game_matches(
        "promotion-placement",
        b"1. e4 d5 2. exd5 c6 3. dxc6 a6 4. cxb7 a5 5. bxa8=Q *",
        Condition::Placement(PlacementQuery {
            pieces: "Q7/8/8/8/8/8/8/3Q4".parse().unwrap(),
            exact: false,
            reversed: false,
        }),
    )
}

#[test]
fn a_coloured_square_alone_is_a_shape() -> Result<()> {
    every_game_matches(
        "square-alone",
        b"1. e4 {[%csl Ge4]} *",
        Condition::Annotations(AnnotationQuery {
            kinds: vec![AnnotationKind::Shape],
            ..AnnotationQuery::default()
        }),
    )
}

#[test]
fn an_average_half_a_point_below_the_limit_does_not_qualify() -> Result<()> {
    let directory = Directory::new("average-threshold")?;
    let path = directory.0.join("games");
    let games = [1999, 2000].map(|rating| {
        let pgn = format!("[WhiteElo \"{rating}\"]\n[BlackElo \"2000\"]\n\n1. e4 *");
        zobrist_core::pgn::read_single_game(pgn.as_bytes())
            .unwrap()
            .game
    });
    store(&path, &games)?;
    let query = GameQuery {
        conditions: vec![Condition::Ratings(RatedPlayers::Average, 2000..=2000)],
        ..GameQuery::default()
    };
    let found = Database::open(&path)?.query(&query, None)?;
    assert_eq!(found.total, 1);
    assert_eq!(found.rows[0].number, 2);
    Ok(())
}

#[test]
fn a_higher_minimum_rating_changes_an_already_ordered_page() -> Result<()> {
    use zobrist_store::GameOrder;
    let directory = Directory::new("new-minimum")?;
    let path = directory.0.join("games");
    let games = [1500, 2500].map(|rating| {
        let pgn = format!("[WhiteElo \"{rating}\"]\n[BlackElo \"{rating}\"]\n\n1. e4 *");
        zobrist_core::pgn::read_single_game(pgn.as_bytes())
            .unwrap()
            .game
    });
    store(&path, &games)?;
    let sources = [Database::open(&path)?];
    let mut query = PositionQuery {
        minimum_rating: Some(1000),
        order: GameOrder {
            column: GameColumn::Date,
            descending: true,
        },
        ..PositionQuery::default()
    };
    assert_eq!(
        Database::position_games(&sources, &query, NonZeroUsize::MIN)?.total,
        2
    );
    query.minimum_rating = Some(2000);
    let found = Database::position_games(&sources, &query, NonZeroUsize::MIN)?;
    assert_eq!(found.total, 1);
    assert_eq!(found.rows[0].row.number, 2);
    Ok(())
}

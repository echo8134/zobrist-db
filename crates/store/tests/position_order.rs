//! The games with a position in the order of any column, compared with one sort of all of them.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::error::Error;
use std::fmt::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::{array, env, fs, process, slice};

use zobrist_core::game::{Game, GameBuilder, Outcome, Tag};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{
    ComparisonGame, Database, DatabaseWriter, GameColumn, GameOrder, GameQuery, OpenError,
    PgnGameRow, PositionComparison, PositionQuery, append_database_game, import_pgn,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const PAGE: usize = 100;
const COLUMNS: [GameColumn; 7] = [
    GameColumn::Number,
    GameColumn::Players,
    GameColumn::White,
    GameColumn::Black,
    GameColumn::Result,
    GameColumn::Date,
    GameColumn::Event,
];

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-order-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn after(moves: &str) -> Result<ChessPosition> {
    Ok(played(&[], moves)?.position().clone())
}

fn played(tags: &[(&str, &str)], moves: &str) -> Result<GameBuilder> {
    let tags = tags.iter().map(|(name, value)| Tag {
        name: (*name).to_owned(),
        value: (*value).to_owned(),
    });
    let mut game = GameBuilder::new(tags.collect(), ChessPosition::default());
    for san in moves.split_whitespace() {
        game.play(san.parse()?)
            .map_err(|error| format!("{san}: {error:?}"))?;
    }
    Ok(game)
}

/// Few names, dates and events, so that most games share theirs with others. Each game has its own
/// round, so that only a game stored twice is a copy.
fn varied_game(index: usize) -> Result<Game> {
    const NAMES: [&str; 6] = ["Bo", "Åsa", "Bo Li", "?", "adam", "Ada"];
    const DATES: [&str; 17] = [
        "2003.11.02",
        "1998.05.17",
        "????.??.??",
        "2003.??.??",
        "",
        "1998-05-18",
        "2011.01.30",
        "2003.11.01",
        "?",
        "19??.??.??",
        "????.05.01",
        "1998.05.18",
        "2003-11-01",
        "2003-11-??",
        "1998.??.??",
        "0000.05.01",
        "2003-12-01",
    ];
    // One line in 311 games leaves few matches among many games.
    let line = if index % 311 == 5 {
        "a4 h5 Ra3"
    } else {
        ["e4 e5 Nf3", "e4 c5", "e4 e5", "d4 d5", "e4"][index * 7 % 5]
    };
    let [round, elo] = [index, 1900 + index * 31 % 700].map(|number| number.to_string());
    let mut tags = vec![
        ("White", NAMES[index * 13 % 17 % 6]),
        ("Black", NAMES[index * 5 % 23 % 6]),
        ("Event", ["Open", "Final", "open"][index * 11 % 7 % 3]),
        ("Round", &round),
        ("WhiteElo", &elo),
        ("BlackElo", "2200"),
    ];
    match index % 9 {
        8 => tags.push(("UTCDate", "2004.02.29")),
        7 => {}
        date => tags.push(("Date", DATES[(date + index / 9) % DATES.len()])),
    }
    let results = [
        Outcome::WhiteWin,
        Outcome::Unknown,
        Outcome::Draw,
        Outcome::BlackWin,
        Outcome::Draw,
    ];
    Ok(played(&tags, line)?.finish(results[index * 3 % 11 % 5]))
}

/// Stores all games but the last ones at once, so that no index lists these.
fn store(path: &Path, games: &[Game]) -> Result<()> {
    let (first, last) = games.split_at(games.len() - 3);
    let mut writer = DatabaseWriter::create(path)?;
    for game in first {
        writer.push(game)?;
    }
    writer.finish()?;
    for game in last {
        append_database_game(path, game)?;
    }
    Ok(())
}

/// Where the newest state of a collection says that its first index lies.
fn index(bytes: &[u8]) -> std::ops::Range<usize> {
    let number = |start| usize::from_le_bytes(array::from_fn(|index| bytes[start + index]));
    let state = number(12);
    let segments = number(state + 44) & 0xffff_ffff;
    let entry = state + 68 + 68 * segments;
    number(entry)..number(entry) + number(entry + 8)
}

/// Opens a copy of a collection whose index is damaged, so that every search reads its games.
fn without_index(path: &Path) -> Result<Database> {
    let mut bytes = fs::read(path)?;
    let index = index(&bytes);
    bytes[index.end - 1] ^= 1;
    let copy = path.with_extension("without-index");
    fs::write(&copy, bytes)?;
    Ok(Database::open(&copy)?)
}

fn page(number: usize) -> NonZeroUsize {
    NonZeroUsize::MIN.saturating_add(number - 1)
}

/// Compares by the column alone, which can leave a tie.
fn by_column(order: GameOrder, left: &PgnGameRow, right: &PgnGameRow) -> Ordering {
    let key = |row: &PgnGameRow| match order.column {
        GameColumn::Number | GameColumn::Date => Vec::new(),
        GameColumn::Players => vec![row.white.clone(), row.black.clone()],
        GameColumn::White => vec![row.white.clone()],
        GameColumn::Black => vec![row.black.clone()],
        GameColumn::Result => vec![row.result.clone()],
        GameColumn::Event => vec![row.event.clone()],
    };
    let by_value = key(left).cmp(&key(right));
    if order.column == GameColumn::Date {
        by_date(order.descending, &left.date, &right.date)
    } else if order.descending {
        by_value.reverse()
    } else {
        by_value
    }
}

/// Compares years, then months, then days. An unknown one follows all known ones in both
/// directions.
fn by_date(descending: bool, left: &str, right: &str) -> Ordering {
    let [left, right] = [left, right].map(known_parts);
    let parts = left.into_iter().zip(right).map(|parts| match parts {
        (Some(left), Some(right)) if descending => right.cmp(&left),
        (Some(left), Some(right)) => left.cmp(&right),
        (left, right) => right.is_some().cmp(&left.is_some()),
    });
    parts.fold(Ordering::Equal, Ordering::then)
}

/// The year, the month and the day of a date up to the first unknown one.
fn known_parts(date: &str) -> [Option<u32>; 3] {
    let mut parts = date
        .split(['.', '-'])
        .map_while(|part| part.parse().ok().filter(|number| *number > 0))
        .fuse();
    array::from_fn(|_| parts.next())
}

/// Sorts all games, which are in their original order. Equal ones keep that order.
fn sorted(original: &[ComparisonGame], order: GameOrder) -> Vec<ComparisonGame> {
    let mut games = original.to_vec();
    if order.column == GameColumn::Number && order.descending {
        games.reverse();
    }
    games.sort_by(|a, b| by_column(order, &a.row, &b.row));
    games
}

fn orders() -> impl Iterator<Item = GameOrder> {
    COLUMNS
        .into_iter()
        .flat_map(|column| [false, true].map(|descending| GameOrder { column, descending }))
}

/// All pages in the original order as the search without an order gives them.
fn in_original_order(sources: &[Database], query: &PositionQuery) -> Result<PositionComparison> {
    let mut all = PositionComparison::default();
    for number in 1.. {
        let found = Database::compare_position_by_source(
            sources,
            &query.target,
            query.source,
            query.san.as_deref(),
            page(number),
            |source| query.years.get(source)?.as_ref(),
        )?;
        all.moves = found.moves;
        all.total = found.total;
        if found.rows.is_empty() {
            break;
        }
        all.rows.extend(found.rows);
    }
    assert_eq!(all.rows.len(), all.total);
    Ok(all)
}

/// Asks for every page and compares it with its part of the sorted games.
fn assert_pages(
    sources: &[Database],
    query: &PositionQuery,
    expected: &PositionComparison,
) -> Result<()> {
    let games = sorted(&expected.rows, query.order);
    for number in 1..=games.len() / PAGE + 2 {
        let found = Database::position_games(sources, query, page(number))?;
        let start = games.len().min((number - 1) * PAGE);
        let expected = PositionComparison {
            moves: expected.moves.clone(),
            rows: games[start..games.len().min(start + PAGE)].to_vec(),
            total: expected.total,
        };
        assert!(
            format!("{found:?}") == format!("{expected:?}"),
            "page {number} of {query:?}"
        );
    }
    Ok(())
}

#[test]
fn every_page_is_a_part_of_one_sort_of_all_matching_games() {
    let directory = Directory::new("pages").unwrap();
    let games: Vec<_> = (0..2900).map(|index| varied_game(index).unwrap()).collect();
    let mut second = games[2200..].to_vec();
    // Some games are in this collection twice.
    second.extend_from_slice(&games[2300..2420]);
    second.extend((2900..3100).map(|index| varied_game(index).unwrap()));
    let mut third = games[2350..2700].iter().rev().cloned().collect::<Vec<_>>();
    third.extend_from_slice(&games[2380..2400]);
    let paths = ["first", "second", "third"].map(|name| directory.0.join(name));
    for (path, games) in paths.iter().zip([&games, &second, &third]) {
        store(path, games).unwrap();
    }
    let indexed = paths.each_ref().map(|path| Database::open(path).unwrap());
    let plain = paths.each_ref().map(|path| without_index(path).unwrap());
    let mixed = [indexed[0].clone(), plain[1].clone(), indexed[2].clone()];

    let e4 = PositionQuery {
        target: after("e4").unwrap(),
        ..PositionQuery::default()
    };
    let by_year = vec![Some(1998..=2003), None, Some(2003..=2011)];
    let queries = [
        PositionQuery::default(),
        e4.clone(),
        PositionQuery {
            san: Some("e5".to_owned()),
            ..e4.clone()
        },
        PositionQuery {
            source: Some(1),
            ..e4.clone()
        },
        PositionQuery {
            years: by_year.clone(),
            ..e4.clone()
        },
        PositionQuery {
            source: Some(2),
            san: Some("e5".to_owned()),
            years: by_year,
            ..e4.clone()
        },
        PositionQuery {
            target: after("a4 h5").unwrap(),
            ..PositionQuery::default()
        },
        PositionQuery {
            target: after("h4").unwrap(),
            ..PositionQuery::default()
        },
    ];
    for query in &queries {
        let alone = query.source.is_none();
        let expected = in_original_order(&plain, query).unwrap();
        let expected_alone = in_original_order(
            &plain[..1],
            &PositionQuery {
                source: None,
                ..query.clone()
            },
        );
        let expected_alone = expected_alone.unwrap();
        for order in orders() {
            let query = PositionQuery {
                order,
                ..query.clone()
            };
            // Without an index every order sorts the same rows, so one of each kind is enough.
            let is_sample = order.descending
                && [GameColumn::Number, GameColumn::Players, GameColumn::Date]
                    .contains(&order.column);
            let others = [&plain, &mixed].into_iter().filter(|_| is_sample);
            for sources in std::iter::once(&indexed).chain(others) {
                assert_pages(sources, &query, &expected).unwrap();
                if alone {
                    assert_pages(&sources[..1], &query, &expected_alone).unwrap();
                }
            }
        }
        // Each order was kept or evicted by now, and still belongs to its own question.
        for order in orders().step_by(3) {
            let query = PositionQuery {
                order,
                ..query.clone()
            };
            assert_pages(&indexed, &query, &expected).unwrap();
        }
    }
    let unknown = PositionQuery {
        source: Some(3),
        ..e4
    };
    assert!(Database::position_games(&indexed, &unknown, page(1)).is_err());
}

#[test]
fn a_year_counts_for_each_copy_before_copies_are_joined() {
    let directory = Directory::new("year-copies").unwrap();
    let game = |year: u16| {
        let date = format!("{year}.06.01");
        let tags = [("White", "Ada"), ("Black", "Ben"), ("UTCDate", &date)];
        played(&tags, "e4 c5").unwrap().finish(Outcome::Unknown)
    };
    let only_2025 = Some(2025..=2025);
    // The years of the games in each collection, the years that count, and the copies of each
    // game that is shown.
    let cases = [
        (
            [vec![2024, 2025], vec![2024, 2025]],
            [only_2025.clone(), only_2025.clone()],
            vec![vec![(0, 2), (1, 2)]],
        ),
        (
            [vec![2024, 2025], vec![2025, 2024]],
            [only_2025.clone(), only_2025.clone()],
            vec![vec![(0, 2), (1, 1)]],
        ),
        (
            [vec![2024, 2025], vec![2025]],
            [only_2025.clone(), only_2025.clone()],
            vec![vec![(0, 2), (1, 1)]],
        ),
        (
            [vec![2025, 2024, 2025], vec![2024, 2025]],
            [only_2025.clone(), only_2025.clone()],
            vec![vec![(0, 1), (1, 2)], vec![(0, 3)]],
        ),
        (
            [vec![2024, 2025], vec![2024, 2025]],
            [only_2025, None],
            vec![vec![(0, 2), (1, 1)], vec![(1, 2)]],
        ),
    ];
    for (case, (years, limits, shown)) in cases.into_iter().enumerate() {
        // Written at once, or with all but the first game added later.
        let [written, extended] = ["written", "extended"].map(|kind| {
            [0, 1].map(|source| {
                let path = directory.0.join(format!("{case}-{source}-{kind}"));
                let games: Vec<_> = years[source].iter().map(|year| game(*year)).collect();
                let at_once = if kind == "written" { games.len() } else { 1 };
                let mut writer = DatabaseWriter::create(&path).unwrap();
                for game in &games[..at_once] {
                    writer.push(game).unwrap();
                }
                writer.finish().unwrap();
                for game in &games[at_once..] {
                    append_database_game(&path, game).unwrap();
                }
                Database::open(&path).unwrap()
            })
        });
        let counted = [0, 1].map(|source| {
            let counts = |year: &&u16| {
                limits[source]
                    .as_ref()
                    .is_none_or(|all| all.contains(*year))
            };
            Some(years[source].iter().filter(counts).count())
        });
        for (sources, column) in [&written, &extended]
            .into_iter()
            .flat_map(|sources| [GameColumn::Number, GameColumn::Date].map(|by| (sources, by)))
        {
            let query = PositionQuery {
                target: after("e4").unwrap(),
                years: limits.to_vec(),
                order: GameOrder {
                    column,
                    descending: false,
                },
                ..PositionQuery::default()
            };
            let found = Database::position_games(sources, &query, page(1)).unwrap();
            let origins: Vec<_> = found.rows.iter().map(|game| game.origins.clone()).collect();
            assert_eq!(origins, shown, "case {case} by {column:?}");
            assert_eq!(found.total, shown.len());
            let replies = found.moves[0].cells.iter();
            let replies: Vec<_> = replies.map(|cell| Some(cell.as_ref()?.games)).collect();
            assert_eq!((found.moves.len(), replies), (1, counted.to_vec()));
            for (source, years) in years.iter().enumerate() {
                for number in (1..).take(years.len()) {
                    let game = (source, number);
                    let on_page = Database::position_game_page(sources, &query, game).unwrap();
                    let is_shown = shown.iter().flatten().any(|origin| *origin == game);
                    assert_eq!(on_page, is_shown.then(|| page(1)), "case {case}, {game:?}");
                }
            }
        }
    }
}

#[test]
fn full_dates_and_ratings_limit_every_order() {
    let directory = Directory::new("limits").unwrap();
    let games: Vec<_> = (0..700).map(|index| varied_game(index).unwrap()).collect();
    let paths = ["first", "second"].map(|name| directory.0.join(name));
    store(&paths[0], &games[..500]).unwrap();
    store(&paths[1], &games[300..]).unwrap();
    let sources = paths.each_ref().map(|path| Database::open(path).unwrap());
    let plain = paths.each_ref().map(|path| without_index(path).unwrap());
    let target = after("e4").unwrap();
    let query = PositionQuery {
        target: target.clone(),
        dates: Some(19_980_518..=20_031_101),
        minimum_rating: Some(2000),
        ..PositionQuery::default()
    };
    let admits = |game: &ComparisonGame| {
        let elo = game.row.white_elo.as_deref().unwrap().parse::<u16>();
        let dates = ["1998-05-18", "1998.05.18", "2003.11.01", "2003-11-01"];
        dates.contains(&game.row.date.as_str()) && elo.unwrap() >= 2000
    };
    // Copies have the same tags, so the limits leave out all of them or none.
    let unlimited = PositionQuery {
        target: target.clone(),
        ..PositionQuery::default()
    };
    let limited = |count: usize| {
        let mut all = in_original_order(&plain[..count], &unlimited).unwrap();
        all.rows.retain(admits);
        all.total = all.rows.len();
        all
    };
    let alone = sources[0]
        .compare_position_with_limits(&target, page(1), query.dates.clone(), Some(2000))
        .unwrap();
    let expected = PositionComparison {
        moves: alone.moves,
        ..limited(1)
    };
    assert_eq!(alone.total, expected.total);
    let mut together = limited(2);
    assert!(together.total > expected.total);
    assert!(together.rows.iter().any(|game| game.origins.len() == 2));
    for order in orders() {
        let query = PositionQuery {
            order,
            ..query.clone()
        };
        assert_pages(&sources[..1], &query, &expected).unwrap();
        assert_pages(&plain[..1], &query, &expected).unwrap();
        together.moves = Database::position_games(&plain, &query, page(1))
            .unwrap()
            .moves;
        let counted = together.moves.iter().flat_map(|row| &row.cells[..1]);
        let counted = counted.flatten().map(|cell| cell.games).sum::<usize>();
        assert_eq!(counted + ends_here(&expected), expected.total);
        assert_pages(&sources, &query, &together).unwrap();
    }
}

/// How many of these games end with the position.
fn ends_here(found: &PositionComparison) -> usize {
    found.rows.iter().filter(|game| game.san.is_none()).count()
}

#[test]
fn a_selected_game_is_found_on_its_page_in_every_order() {
    let directory = Directory::new("selected").unwrap();
    let games: Vec<_> = (0..640).map(|index| varied_game(index).unwrap()).collect();
    let paths = ["first", "second"].map(|name| directory.0.join(name));
    store(&paths[0], &games[..400]).unwrap();
    store(&paths[1], &games[250..]).unwrap();
    let sources = paths.map(|path| Database::open(&path).unwrap());
    let mut pages = HashSet::new();
    for order in orders() {
        for source in [None, Some(1)] {
            let query = PositionQuery {
                target: after("e4").unwrap(),
                source,
                order,
                ..PositionQuery::default()
            };
            let find = |game| Database::position_game_page(&sources, &query, game).unwrap();
            let mut shown = HashSet::new();
            let total = Database::position_games(&sources, &query, page(1))
                .unwrap()
                .total;
            for number in (1..=total.div_ceil(PAGE)).map(page) {
                let found = Database::position_games(&sources, &query, number).unwrap();
                for (row, game) in found.rows.iter().enumerate() {
                    for &origin in &game.origins {
                        assert_eq!(find(origin), Some(number), "{origin:?} {query:?}");
                        shown.insert(origin);
                    }
                    if game.origins[0] == (1, 386) {
                        pages.insert((number, row));
                    }
                }
            }
            // The other games lack the position, or are not in the selected source.
            for number in 1..=400 {
                let game = (0, number);
                assert_eq!(find(game).is_some(), shown.contains(&game), "{game:?}");
            }
            for game in [(0, 0), (0, 401), (1, 391), (1, u64::MAX), (2, 1)] {
                assert_eq!(find(game), None, "{game:?}");
            }
        }
    }
    let on_pages: HashSet<_> = pages.iter().map(|(page, _)| page).collect();
    assert!(on_pages.len() > 2, "one game on several pages: {pages:?}");
}

#[test]
fn the_newest_of_many_imported_games_comes_first() {
    const UNDATED: [u64; 7] = [40, 80, 120, 160, 200, 240, 280];
    let directory = Directory::new("import").unwrap();
    let pgn = directory.0.join("games.pgn");
    let mut text = String::new();
    for number in 1..=320 {
        let date = match number {
            40 => String::new(),
            80 => "[Date \"?\"]\n".to_owned(),
            120 | 280 => "[Date \"????.??.??\"]\n".to_owned(),
            160 => "[Date \"\"]\n".to_owned(),
            200 => "[Date \"????.05.01\"]\n".to_owned(),
            240 => "[Date \"19??.??.??\"]\n".to_owned(),
            59 => "[Date \"2019.??.??\"]\n".to_owned(),
            320 => "[Date \"2026.12.29\"]\n".to_owned(),
            _ if number % 4 == 1 => format!("[Date \"{}-01-02\"]\n", 1990 + number % 30),
            _ => format!("[Date \"{}.01.02\"]\n", 1990 + number % 30),
        };
        write!(
            text,
            "[White \"W{number}\"]\n[Black \"B\"]\n{date}[Result \"1-0\"]\n\n1. e4 e5 1-0\n\n"
        )
        .unwrap();
    }
    fs::write(&pgn, text).unwrap();
    let path = directory.0.join("games.zobrist");
    import_pgn(&pgn, &path, |_| Ok(())).unwrap();
    for database in [
        Database::open(&path).unwrap(),
        without_index(&path).unwrap(),
    ] {
        let sources = slice::from_ref(&database);
        let ordered = |order| PositionQuery {
            target: after("e4").unwrap(),
            order,
            ..PositionQuery::default()
        };
        let numbers = |order, number| {
            let found = Database::position_games(sources, &ordered(order), page(number)).unwrap();
            assert_eq!(found.total, 320);
            let numbers = found.rows.iter().map(|game| game.row.number);
            numbers.collect::<Vec<_>>()
        };
        let page_of = |order, number| {
            Database::position_game_page(sources, &ordered(order), (0, number)).unwrap()
        };
        let by_number = GameOrder::default();
        assert_eq!(numbers(by_number, 1), (1..=100).collect::<Vec<_>>());
        assert_eq!(page_of(by_number, 320), Some(page(4)));

        let by_date = |descending| GameOrder {
            column: GameColumn::Date,
            descending,
        };
        // The games of the same day keep their original order, with dots or dashes. The game of
        // that year without a month follows them.
        assert_eq!(
            numbers(by_date(true), 1)[..11],
            [320, 29, 89, 119, 149, 179, 209, 239, 269, 299, 59]
        );
        assert_eq!(page_of(by_date(true), 320), Some(page(1)));
        assert_eq!(numbers(by_date(false), 1)[..4], [30, 60, 90, 150]);
        assert_eq!(numbers(by_date(false), 4)[11..13], [59, 320]);
        for descending in [false, true] {
            assert_eq!(numbers(by_date(descending), 4)[13..], UNDATED);
            for number in UNDATED {
                assert_eq!(page_of(by_date(descending), number), Some(page(4)));
            }
        }
        assert_eq!(numbers(by_number, 1), (1..=100).collect::<Vec<_>>());
        assert_eq!(numbers(by_number, 4), (301..=320).collect::<Vec<_>>());
    }
}

#[test]
fn dates_with_dots_and_dashes_share_one_calendar() {
    const FIRST: [&str; 10] = [
        "2026.01.05",
        "2025-12-31",
        "????.??.??",
        "2026-??-??",
        "2026.11.??",
        "2026-11-30",
        "2026.11.02",
        "0000.00.00",
        "2026-01-05",
        "1999.12.31",
    ];
    const SECOND: [&str; 6] = [
        "2026-12-29",
        // The sixth game of the first collection again.
        "2026-11-30",
        "2026.01.05",
        "2025.12.??",
        "0000-05-01",
        "2026.11.30",
    ];
    // Sources and numbers.
    const DESCENDING: [(usize, u64); 15] = [
        (1, 1),
        (0, 6),
        (1, 6),
        (0, 7),
        (0, 5),
        (0, 1),
        (0, 9),
        (1, 3),
        (0, 4),
        (0, 2),
        (1, 4),
        (0, 10),
        (0, 3),
        (0, 8),
        (1, 5),
    ];
    const ASCENDING: [(usize, u64); 15] = [
        (0, 10),
        (0, 2),
        (1, 4),
        (0, 1),
        (0, 9),
        (1, 3),
        (0, 7),
        (0, 6),
        (1, 6),
        (0, 5),
        (1, 1),
        (0, 4),
        (0, 3),
        (0, 8),
        (1, 5),
    ];
    let directory = Directory::new("calendar").unwrap();
    // Few matches among many games are ordered by their rows instead of the index.
    for others in [500, 5000] {
        let paths = [("first", &FIRST[..]), ("second", &SECOND)].map(|(name, dates)| {
            let mut text = String::new();
            for (number, date) in (1..).zip(dates) {
                let white = match (name, number) {
                    ("second", 2) => "first 6".to_owned(),
                    _ => format!("{name} {number}"),
                };
                write!(
                    text,
                    "[White \"{white}\"]\n[Black \"B\"]\n[Date \"{date}\"]\n\n1. e4 *\n\n"
                )
                .unwrap();
            }
            text.push_str(&"[Date \"2027.01.01\"]\n\n1. d4 *\n\n".repeat(others));
            let pgn = directory.0.join("games.pgn");
            fs::write(&pgn, text).unwrap();
            let path = directory.0.join(format!("{name}-{others}"));
            import_pgn(&pgn, &path, |_| Ok(())).unwrap();
            path
        });
        let indexed = paths.each_ref().map(|path| Database::open(path).unwrap());
        let plain = paths.each_ref().map(|path| without_index(path).unwrap());
        for sources in [&indexed, &plain] {
            for (descending, expected) in [(true, DESCENDING), (false, ASCENDING)] {
                let query = PositionQuery {
                    target: after("e4").unwrap(),
                    order: GameOrder {
                        column: GameColumn::Date,
                        descending,
                    },
                    ..PositionQuery::default()
                };
                let rows = Database::position_games(sources, &query, page(1))
                    .unwrap()
                    .rows;
                let shown: Vec<_> = rows.iter().map(|game| game.origins[0]).collect();
                assert_eq!(shown, expected, "{others} other games, {descending}");
                let twice = rows.iter().filter(|game| game.origins.len() > 1);
                let twice: Vec<_> = twice.map(|game| game.origins.as_slice()).collect();
                assert_eq!(twice, [[(0, 6), (1, 2)]]);
            }
        }
    }
}

#[test]
fn a_game_list_can_be_ordered_by_both_players() {
    let directory = Directory::new("list").unwrap();
    let path = directory.0.join("games");
    let games: Vec<_> = (0..450).map(|index| varied_game(index).unwrap()).collect();
    store(&path, &games).unwrap();
    for mut database in [
        Database::open(&path),
        without_index(&path).map_err(|_| OpenError::Damaged),
    ]
    .map(std::result::Result::unwrap)
    {
        for descending in [false, true] {
            let order = GameOrder {
                column: GameColumn::Players,
                descending,
            };
            let query = GameQuery {
                sort: "players".parse().unwrap(),
                descending,
                ..GameQuery::default()
            };
            let mut expected: Vec<_> = (1..)
                .zip(&games)
                .map(|(n, g)| PgnGameRow::new(n, g))
                .collect();
            expected.sort_by(|a, b| by_column(order, a, b));
            assert_eq!(database.query(&query, None).unwrap().rows, expected);
            for (number, expected) in (1..).zip(expected.chunks(PAGE)) {
                let found = database.query(&query, Some(page(number))).unwrap();
                assert_eq!(found.rows, expected);
            }
        }
    }
}

#[test]
fn damage_and_stopped_searches_never_change_an_order() {
    let directory = Directory::new("damaged").unwrap();
    let path = directory.0.join("games");
    let games: Vec<_> = (0..180).map(|index| varied_game(index).unwrap()).collect();
    store(&path, &games).unwrap();
    // One order for each way to read the tables of an index.
    let sample = [
        GameColumn::Players,
        GameColumn::Result,
        GameColumn::Date,
        GameColumn::Event,
    ];
    let answers = |database: &Database| {
        orders()
            .filter(|order| order.descending && sample.contains(&order.column))
            .map(|order| {
                let query = PositionQuery {
                    target: after("e4").unwrap(),
                    order,
                    ..PositionQuery::default()
                };
                let sources = slice::from_ref(database);
                format!("{:?}", Database::position_games(sources, &query, page(1)))
            })
            .collect::<Vec<_>>()
    };
    let expected = answers(&without_index(&path).unwrap());
    let database = Database::open(&path).unwrap();
    let stopped = database.stopped_by(Arc::new(AtomicBool::new(true)));
    let query = PositionQuery {
        order: GameOrder {
            column: GameColumn::Players,
            descending: true,
        },
        ..PositionQuery::default()
    };
    let found = Database::position_games(slice::from_ref(&stopped), &query, page(1));
    assert!(matches!(found, Err(OpenError::Stopped)), "{found:?}");
    assert_eq!(answers(&database), expected);

    let mut bytes = fs::read(&path).unwrap();
    for offset in index(&bytes).step_by(31) {
        bytes[offset] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let database = Database::open(&path).unwrap();
        assert!(answers(&database) == expected, "changed byte {offset}");
        bytes[offset] ^= 1;
    }
}

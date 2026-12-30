//! Times pages of the games with a position in several orders. Run with
//! `cargo run --release --locked -p zobrist-store --example position_pages -- DATABASE [SAMPLES]`.
//!
//! Every sample opens a fresh handle, asks an unrelated question and then times the first page of
//! an order, its last page, and finding the page of the last game. Another fresh handle asks for
//! the last page at once. The first, middle and last pages are compared with one sort of all
//! matching games. The OS file cache is warm. Statistics are written as CSV in milliseconds.

use std::cmp::Ordering;
use std::error::Error;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Instant;
use std::{env, slice};

use zobrist_core::rules::{ChessPosition, WrittenMove};
use zobrist_store::{
    Database, GameColumn, GameOrder, GameQuery, PgnGameRow, PositionComparison, PositionQuery,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const PAGE_SIZE: usize = 100;
const LINES: [(&str, &str); 5] = [
    ("start", ""),
    ("e4", "e4"),
    ("nc6", "e4 e5 Nf3 Nc6"),
    ("uncommon", "d4 d5 c4 e6 Nc3"),
    ("rare", "a3 h6 a4 h5 a5 h4 a6 h3"),
];
const ORDERS: [(&str, GameColumn, bool); 7] = [
    ("default", GameColumn::Number, false),
    ("number_descending", GameColumn::Number, true),
    ("players", GameColumn::Players, false),
    ("result", GameColumn::Result, false),
    ("date", GameColumn::Date, false),
    ("date_descending", GameColumn::Date, true),
    ("event", GameColumn::Event, false),
];
const STEPS: [&str; 4] = ["first", "last_after_first", "find_last", "last_at_once"];

fn position(line: &str) -> Result<ChessPosition> {
    let mut position = ChessPosition::default();
    for san in line.split_whitespace() {
        position.play(san.parse::<WrittenMove>()?.to_move(&position)?);
    }
    Ok(position)
}

fn read(database: &Database, query: &PositionQuery, page: usize) -> Result<PositionComparison> {
    let page = NonZeroUsize::new(page).ok_or("Pages start at one")?;
    let sources = slice::from_ref(database);
    Ok(Database::position_games(sources, query, page)?)
}

fn compare(order: GameOrder, left: &PgnGameRow, right: &PgnGameRow) -> Ordering {
    if order.column == GameColumn::Date {
        return compare_dates(order.descending, &left.date, &right.date);
    }
    let by_value = match order.column {
        GameColumn::Number | GameColumn::Date => left.number.cmp(&right.number),
        GameColumn::Players => (&left.white, &left.black).cmp(&(&right.white, &right.black)),
        GameColumn::White => left.white.cmp(&right.white),
        GameColumn::Black => left.black.cmp(&right.black),
        GameColumn::Result => left.result.cmp(&right.result),
        GameColumn::Event => left.event.cmp(&right.event),
    };
    if order.descending {
        by_value.reverse()
    } else {
        by_value
    }
}

/// Compares years, then months, then days. An unknown one follows all known ones in both
/// directions.
fn compare_dates(descending: bool, left: &str, right: &str) -> Ordering {
    let [left, right] = [left, right].map(|date| {
        let mut parts = date
            .split(['.', '-'])
            .map_while(|part| part.parse::<u32>().ok().filter(|number| *number > 0))
            .fuse();
        [(); 3].map(|()| parts.next())
    });
    let parts = left.into_iter().zip(right).map(|parts| match parts {
        (Some(left), Some(right)) if descending => right.cmp(&left),
        (Some(left), Some(right)) => left.cmp(&right),
        (left, right) => right.is_some().cmp(&left.is_some()),
    });
    parts.fold(Ordering::Equal, Ordering::then)
}

/// Opens a handle that has read its tag names, as after any earlier question.
fn open(path: &Path) -> Result<Database> {
    let database = Database::open(path)?;
    let query = PositionQuery {
        target: position("h4 a5 h5 a4 h6 a3")?,
        ..PositionQuery::default()
    };
    read(&database, &query, 1)?;
    Ok(database)
}

fn main() -> Result<()> {
    let mut arguments = env::args_os().skip(1);
    let path = arguments.next().ok_or("Name a database")?;
    let path = Path::new(&path);
    let samples = arguments.next();
    let samples = samples.map_or(Ok(7), |samples| {
        samples.to_str().unwrap_or_default().parse::<usize>()
    })?;

    let mut database = Database::open(path)?;
    let every_row = database.query(&GameQuery::default(), None)?.rows;
    let mut output = io::stdout().lock();
    writeln!(output, "position,matches,order,step,samples,min,median,max")?;
    for (name, line) in LINES {
        let mut query = PositionQuery {
            target: position(line)?,
            ..PositionQuery::default()
        };
        let mut matches = Vec::new();
        for page in 1.. {
            let found = read(&database, &query, page)?;
            if found.rows.is_empty() {
                break;
            }
            for game in found.rows {
                matches.push(&every_row[usize::try_from(game.row.number - 1)?]);
            }
        }
        let final_page = matches.len().div_ceil(PAGE_SIZE).max(1);
        for (label, column, descending) in ORDERS {
            query.order = GameOrder { column, descending };
            let mut expected = matches.clone();
            expected.sort_by(|a, b| compare(query.order, a, b));
            for page in [1, final_page.div_ceil(2), final_page] {
                let found = read(&database, &query, page)?;
                let rows = found.rows.iter().map(|game| &game.row);
                let expected = expected.iter().skip((page - 1) * PAGE_SIZE);
                if found.total != matches.len() || !rows.eq(expected.take(PAGE_SIZE).copied()) {
                    return Err(format!("Page {page} of {name} by {label} is wrong").into());
                }
            }
            let mut times = [const { Vec::new() }; 4];
            for _ in 0..samples {
                let database = open(path)?;
                let start = Instant::now();
                read(&database, &query, 1)?;
                times[0].push(start.elapsed());
                let start = Instant::now();
                let found = read(&database, &query, final_page)?;
                times[1].push(start.elapsed());
                if let Some(game) = found.rows.last() {
                    let start = Instant::now();
                    let sources = slice::from_ref(&database);
                    let page = Database::position_game_page(sources, &query, game.origins[0])?;
                    times[2].push(start.elapsed());
                    if page != NonZeroUsize::new(final_page) {
                        return Err("The last game is not on the last page".into());
                    }
                }
                let database = open(path)?;
                let start = Instant::now();
                read(&database, &query, final_page)?;
                times[3].push(start.elapsed());
            }
            for (step, mut times) in STEPS.into_iter().zip(times) {
                times.sort_unstable();
                let Some((least, most)) = times.first().zip(times.last()) else {
                    continue;
                };
                let [least, median, most] = [least, &times[times.len() / 2], most]
                    .map(|time| format!("{:.2}", time.as_secs_f64() * 1000.0));
                writeln!(
                    output,
                    "{name},{},{label},{step},{},{least},{median},{most}",
                    matches.len(),
                    times.len(),
                )?;
            }
        }
    }
    Ok(())
}

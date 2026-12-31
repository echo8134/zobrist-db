//! The parts of an index that filter and order game lists without reading the cards.
//!
//! The first two have a fixed width for each game, in groups of 16,384 games that are each
//! followed by their checksum.
//!
//! | Region | Content |
//! | --- | --- |
//! | Ratings | The ratings of White and Black as two `u16`, zero for a missing or unreadable one. |
//! | Codes | The place of the ECO code between A00 and E99 as a `u16`, or `0xffff`. |
//!
//! Then come White, Black, the date and the event. Each has three regions:
//!
//! | Region | Content |
//! | --- | --- |
//! | Texts | The distinct texts in ascending order of their bytes. For each the number of its games, the number of first bytes that it shares with the text before it, the number of its other bytes, and these. |
//! | Order | The games in the order of their texts and then of their numbers, in groups of 4,096 that are each followed by their checksum. A game is its distance from the game before it in the group, or from zero. The distance `d` is stored as the number `2d`, or `-2d - 1` if it is negative. |
//! | Groups | The `u64` offset of each group of the order, and of the end of the last one. |

use std::array;
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io;
use std::iter;
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use crate::codec::{Decoder, Dictionary, Location, damaged, read_number, write_number};
use crate::conditions::{NameTest, Test};
use crate::index_file::{
    Card, IndexPiece, add_year, in_order, known_year, packed_year, seal, too_large, unseal,
    write_table,
};
use crate::pgn_file::row_text;
use crate::pgn_year;
use crate::query::{RESULTS, pgn_date, pgn_eco, pgn_rating};
use crate::writer::Output;
use crate::{Database, OpenError, PgnGameRow, read_bytes};

/// White, Black, the date and the event.
pub(super) const COLUMNS: usize = 4;
pub(super) const WHITE: usize = 0;
pub(super) const BLACK: usize = 1;
pub(super) const DATE: usize = 2;
pub(super) const EVENT: usize = 3;

const NO_CODE: u16 = u16::MAX;
/// The games of a group of ratings or codes. Their bits fill whole words.
const GROUP_GAMES: usize = 16 * 1024;
const GROUP_WORDS: usize = GROUP_GAMES / 64;
/// The games of a group of an order.
const GROUP_RANKS: usize = 4096;

/// The distinct texts of a column, and which of them each game has.
#[derive(Default)]
struct Texts {
    known: HashMap<String, u32>,
    games: Vec<u32>,
}

/// The distinct texts of a column in ascending order, and which of them each game has.
#[derive(Debug)]
pub(super) struct SortedTexts {
    texts: Vec<String>,
    games: Vec<u32>,
    /// The texts as their region holds them.
    rows: Vec<u8>,
    /// The games in the order of their texts and then of their numbers.
    order: Vec<u32>,
}

impl SortedTexts {
    pub(super) fn of_game(&self, game: usize) -> &str {
        &self.texts[self.games[game] as usize]
    }
}

impl Texts {
    fn place(&mut self, text: &str) -> io::Result<u32> {
        if let Some(place) = self.known.get(text) {
            return Ok(*place);
        }
        let place = u32::try_from(self.known.len()).map_err(|_| too_large())?;
        self.known.insert(text.to_owned(), place);
        Ok(place)
    }

    fn add(&mut self, text: &str) -> io::Result<()> {
        let place = self.place(text)?;
        self.games.push(place);
        Ok(())
    }

    fn append(&mut self, later: Self) -> io::Result<()> {
        let mut places = vec![0; later.known.len()];
        for (text, place) in later.known {
            let next = u32::try_from(self.known.len()).map_err(|_| too_large())?;
            places[place as usize] = *self.known.entry(text).or_insert(next);
        }
        let games = later.games.iter().map(|place| places[*place as usize]);
        self.games.extend(games);
        Ok(())
    }

    fn sorted(self) -> SortedTexts {
        let mut texts = self.known.into_iter().collect::<Vec<_>>();
        texts.sort_unstable();
        let (texts, places): (Vec<_>, Vec<_>) = texts.into_iter().unzip();
        let mut sorted = vec![0; places.len()];
        for (text, place) in (0..).zip(places) {
            sorted[place as usize] = text;
        }
        let mut games = self.games;
        let mut counts = vec![0_usize; texts.len()];
        for text in &mut games {
            *text = sorted[*text as usize];
            counts[*text as usize] += 1;
        }
        let mut next = 0;
        let mut ranks = Vec::with_capacity(texts.len());
        let mut rows = Vec::new();
        let mut before = "";
        for (text, count) in texts.iter().zip(counts) {
            ranks.push(next);
            next += count;
            let pairs = text.bytes().zip(before.bytes());
            let shared = pairs.take_while(|(byte, other)| byte == other).count();
            before = text;
            write_number(&mut rows, count as u64);
            write_number(&mut rows, shared as u64);
            write_number(&mut rows, (text.len() - shared) as u64);
            rows.extend_from_slice(&text.as_bytes()[shared..]);
        }
        let mut order = vec![0; games.len()];
        for (game, text) in (0..).zip(&games) {
            let rank = &mut ranks[*text as usize];
            order[*rank] = game;
            *rank += 1;
        }
        SortedTexts {
            texts,
            games,
            rows,
            order,
        }
    }

    /// Writes the three regions. The offsets count from the start of the index.
    fn write(self, output: &mut Output, index_start: u64) -> io::Result<Column> {
        let SortedTexts { rows, order, .. } = self.sorted();
        let texts_offset = output.offset - index_start;
        let texts_checksum = write_table(output, iter::once(rows))?;
        let order_offset = output.offset - index_start;
        let mut groups = Vec::with_capacity(order.len() / GROUP_RANKS + 2);
        let mut bytes = Vec::new();
        for games in order.chunks(GROUP_RANKS) {
            groups.push(output.offset - index_start);
            let mut before = 0;
            for game in games {
                let distance = i64::from(*game) - before;
                before = i64::from(*game);
                write_number(&mut bytes, (distance << 1 ^ distance >> 63).cast_unsigned());
            }
            seal(&mut bytes, 0);
            output.write(&bytes)?;
            bytes.clear();
        }
        groups.push(output.offset - index_start);
        let groups_offset = output.offset - index_start;
        let groups_checksum = write_table(output, groups.iter().map(|group| group.to_le_bytes()))?;
        Ok(Column {
            offsets: [texts_offset, order_offset, groups_offset],
            checksums: [texts_checksum, groups_checksum],
        })
    }
}

/// What the tables say about a game beside its texts, side by side in memory.
#[derive(Clone, Copy)]
pub(super) struct GameFacts {
    /// With the result, as [`packed_year`] gives it.
    pub year: u16,
    /// Of White and Black, zero for a missing or unreadable one.
    pub ratings: [u16; 2],
}

impl GameFacts {
    pub(super) fn of_row(row: &PgnGameRow) -> Self {
        let result = (0..).zip(RESULTS).find(|(_, marker)| *marker == row.result);
        Self {
            year: packed_year(&row.date, result.map_or(0, |(code, _)| code)),
            ratings: ratings(row),
        }
    }

    /// The stored code of the result.
    pub(super) fn result(self) -> usize {
        usize::from(self.year >> 14)
    }
}

fn ratings(row: &PgnGameRow) -> [u16; 2] {
    [&row.white_elo, &row.black_elo]
        .map(|elo| elo.as_deref().and_then(pgn_rating).unwrap_or_default())
}

/// What the tables say about a run of games, before it is written.
#[derive(Default)]
pub(super) struct ListFields {
    ratings: Vec<[u16; 2]>,
    codes: Vec<u16>,
    columns: [Texts; COLUMNS],
}

impl ListFields {
    pub(super) fn add(&mut self, row: &PgnGameRow) -> io::Result<()> {
        self.ratings.push(ratings(row));
        let code = row.eco.as_deref().and_then(pgn_eco);
        self.codes.push(code.unwrap_or(NO_CODE));
        let texts = [&row.white, &row.black, &row.date, &row.event];
        let mut columns = self.columns.iter_mut().zip(texts);
        columns.try_for_each(|(column, text)| column.add(text))
    }

    /// Adds the games that follow these.
    pub(super) fn append(&mut self, later: Self) -> io::Result<()> {
        self.ratings.extend(later.ratings);
        self.codes.extend(later.codes);
        let mut columns = self.columns.iter_mut().zip(later.columns);
        columns.try_for_each(|(column, later)| column.append(later))
    }

    pub(super) fn write(self, output: &mut Output, index_start: u64) -> io::Result<ListTables> {
        let mut tables = ListTables {
            ratings: output.offset - index_start,
            ..ListTables::default()
        };
        let ratings = self.ratings.iter().map(|[white, black]| {
            let ([a, b], [c, d]) = (white.to_le_bytes(), black.to_le_bytes());
            [a, b, c, d]
        });
        write_groups(output, ratings)?;
        tables.codes = output.offset - index_start;
        write_groups(output, self.codes.iter().map(|code| code.to_le_bytes()))?;
        for (stored, column) in tables.columns.iter_mut().zip(self.columns) {
            *stored = column.write(output, index_start)?;
        }
        Ok(tables)
    }
}

fn write_groups<const N: usize>(
    output: &mut Output,
    rows: impl Iterator<Item = [u8; N]>,
) -> io::Result<()> {
    let mut group = Vec::with_capacity(GROUP_GAMES * N + 4);
    for row in rows {
        group.extend_from_slice(&row);
        if group.len() == GROUP_GAMES * N {
            seal(&mut group, 0);
            output.write(&group)?;
            group.clear();
        }
    }
    if !group.is_empty() {
        seal(&mut group, 0);
        output.write(&group)?;
    }
    Ok(())
}

/// Where the texts, the order and the groups of a column lie. Each group of the order has its own
/// checksum, and the texts and the groups have one each.
#[derive(Clone, Copy, Debug, Default)]
struct Column {
    offsets: [u64; 3],
    checksums: [u32; 2],
}

/// Where the tables lie in an index.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ListTables {
    ratings: u64,
    codes: u64,
    columns: [Column; COLUMNS],
}

impl ListTables {
    /// The bytes that the footer of an index holds for them.
    pub(super) const BYTES: usize = 2 * 8 + COLUMNS * (3 * 8 + 2 * 4);

    pub(super) fn write_to(&self, footer: &mut Vec<u8>) {
        for offset in [self.ratings, self.codes] {
            footer.extend_from_slice(&offset.to_le_bytes());
        }
        for column in &self.columns {
            for offset in column.offsets {
                footer.extend_from_slice(&offset.to_le_bytes());
            }
            for checksum in column.checksums {
                footer.extend_from_slice(&checksum.to_le_bytes());
            }
        }
    }

    pub(super) fn read(footer: &mut &[u8]) -> io::Result<Self> {
        let mut tables = Self {
            ratings: u64::from_le_bytes(read_bytes(footer)?),
            codes: u64::from_le_bytes(read_bytes(footer)?),
            ..Self::default()
        };
        for column in &mut tables.columns {
            for offset in &mut column.offsets {
                *offset = u64::from_le_bytes(read_bytes(footer)?);
            }
            for checksum in &mut column.checksums {
                *checksum = u32::from_le_bytes(read_bytes(footer)?);
            }
        }
        Ok(tables)
    }
}

/// Some of the games of an index, with a bit for each. They count from its first game.
pub(super) struct Selection {
    words: Vec<u64>,
    games: usize,
    pub count: usize,
}

impl Selection {
    pub(super) fn none(games: usize) -> Self {
        Self {
            words: vec![0; games.div_ceil(64)],
            games,
            count: 0,
        }
    }

    pub(super) fn contains(&self, game: usize) -> bool {
        let word = self.words.get(game / 64);
        word.is_some_and(|word| word >> (game % 64) & 1 == 1)
    }

    /// Whether any of the 32 games from this one on is selected. It is the first of a block.
    pub(super) fn has_block(&self, first: usize) -> bool {
        let word = self.words.get(first / 64);
        word.is_some_and(|word| word >> (first % 64) & 0xffff_ffff != 0)
    }

    pub(super) fn insert(&mut self, game: usize) {
        self.words[game / 64] |= 1 << (game % 64);
    }

    pub(super) fn remove(&mut self, game: usize) {
        self.words[game / 64] &= !(1 << (game % 64));
    }

    fn is_every_game(&self) -> bool {
        self.count == self.games
    }

    /// The selected games in ascending order.
    pub(super) fn games(&self) -> impl DoubleEndedIterator<Item = usize> + Clone + '_ {
        let words = self.words.iter().enumerate();
        words
            .filter(|(_, word)| **word != 0)
            .flat_map(|(index, word)| {
                let bits = (0..64).filter(move |bit| word >> bit & 1 == 1);
                bits.map(move |bit| index * 64 + bit)
            })
    }

    fn keep(&mut self, others: &Self) {
        for (word, other) in self.words.iter_mut().zip(&others.words) {
            *word &= other;
        }
    }

    fn add(&mut self, others: &Self) {
        for (word, other) in self.words.iter_mut().zip(&others.words) {
            *word |= other;
        }
    }

    pub(super) fn counted(mut self) -> Self {
        let ones = self.words.iter().map(|word| word.count_ones() as usize);
        self.count = ones.sum();
        self
    }

    /// The games whose place in the list passes the test.
    fn of<T>(items: &[T], admits: impl Fn(&T) -> bool) -> Self {
        let words = items.chunks(64).map(|items| {
            let bits = items.iter().enumerate();
            bits.fold(0, |word, (bit, item)| word | u64::from(admits(item)) << bit)
        });
        Self {
            words: words.collect(),
            games: items.len(),
            count: 0,
        }
        .counted()
    }
}

impl IndexPiece {
    pub(super) fn every_game(&self) -> io::Result<Selection> {
        let mut every = Selection::none(usize::try_from(self.games()).map_err(|_| damaged())?);
        every.words.fill(u64::MAX);
        if let Some(last) = every.words.last_mut() {
            *last >>= every.games.next_multiple_of(64) - every.games;
        }
        Ok(every)
    }

    /// The games that pass every test of a year or a result. One table holds both, so that a
    /// single pass over it answers all of these tests.
    fn select_years_and_results(
        &self,
        database: &Database,
        tests: &[Test],
    ) -> io::Result<Selection> {
        let mut wanted_years: Option<RangeInclusive<u16>> = None;
        let mut wanted_results = [true; 4];
        for test in tests {
            if let Test::Years(years) = test {
                wanted_years = Some(wanted_years.map_or_else(
                    || years.clone(),
                    |wanted| *wanted.start().max(years.start())..=*wanted.end().min(years.end()),
                ));
            } else if let Test::Results(results) = test {
                wanted_results = array::from_fn(|code| wanted_results[code] && results[code]);
            }
        }
        if wanted_years.is_none() && wanted_results == [true; 4] {
            return self.every_game();
        }
        Ok(Selection::of(self.years(database)?, |packed| {
            wanted_results[usize::from(packed >> 14)]
                && wanted_years.as_ref().is_none_or(|years| {
                    known_year(*packed).is_some_and(|year| years.contains(&year))
                })
        }))
    }

    /// The games that pass every test.
    pub(super) fn select(&self, database: &Database, tests: &[Test]) -> io::Result<Selection> {
        let mut selection = self.select_years_and_results(database, tests)?;
        for test in tests {
            match test {
                Test::Player(player) => {
                    let mut named = self.named(WHITE, player)?;
                    named.add(&self.named(BLACK, player)?);
                    selection.keep(&named);
                }
                Test::Pair(one, other) => {
                    let with_white = |white, black| {
                        let mut named = self.named(WHITE, white)?;
                        named.keep(&self.named(BLACK, black)?);
                        Ok::<_, io::Error>(named)
                    };
                    let mut named = with_white(one, other)?;
                    named.add(&with_white(other, one)?);
                    selection.keep(&named);
                }
                Test::White(player) => selection.keep(&self.named(WHITE, player)?),
                Test::Black(player) => selection.keep(&self.named(BLACK, player)?),
                Test::Event(event) => selection.keep(&self.named(EVENT, event)?),
                Test::Years(_) | Test::Results(_) => {}
                Test::Ratings(players, range) => {
                    let known = |bytes| Some(u16::from_le_bytes(bytes)).filter(|elo| *elo > 0);
                    self.retain(&mut selection, self.lists.ratings, |[a, b, c, d]| {
                        players.are_in(range, known([a, b]), known([c, d]))
                    })?;
                }
                Test::Codes(codes) => {
                    self.retain(&mut selection, self.lists.codes, |code| {
                        let code = u16::from_le_bytes(code);
                        code != NO_CODE && codes.contains(&code)
                    })?;
                }
                Test::Games(games) => {
                    let numbers = (self.before.games + 1..).step_by(64);
                    for (word, number) in selection.words.iter_mut().zip(numbers) {
                        *word &= games.from(number);
                    }
                }
            }
        }
        Ok(selection.counted())
    }

    /// Reads all tables and finds damage.
    pub(super) fn verify_lists(&self, every_game: &mut Selection) -> io::Result<()> {
        self.retain(every_game, self.lists.ratings, |_: [u8; 4]| true)?;
        self.retain(every_game, self.lists.codes, |_: [u8; 2]| true)?;
        for column in 0..COLUMNS {
            let mut texts = self.stored_texts(column)?;
            while texts.advance()? {
                texts.visit(|_| ())?;
            }
        }
        Ok(())
    }

    /// The selected games with this stored code of a result.
    pub(super) fn select_result(
        &self,
        database: &Database,
        selection: &Selection,
        code: u8,
    ) -> io::Result<Selection> {
        let mut with_result = Selection::of(self.years(database)?, |packed| {
            packed >> 14 == u16::from(code)
        });
        with_result.keep(selection);
        Ok(with_result.counted())
    }

    /// Keeps the games whose bytes in a table pass the test.
    fn retain<const N: usize>(
        &self,
        selection: &mut Selection,
        offset: u64,
        admits: impl Fn([u8; N]) -> bool + Sync,
    ) -> io::Result<()> {
        // Starting a thread takes time, so each has several groups to read.
        const GROUPS: usize = 16;
        const WORDS: usize = GROUPS * GROUP_WORDS;
        let games = selection.games;
        let earlier = std::mem::take(&mut selection.words);
        in_order(
            earlier.len().div_ceil(WORDS),
            |job| {
                let first = job * WORDS;
                let mut words = earlier[first..earlier.len().min(first + WORDS)].to_vec();
                for (index, words) in words.chunks_mut(GROUP_WORDS).enumerate() {
                    if words.iter().all(|word| *word == 0) {
                        continue;
                    }
                    let group = job * GROUPS + index;
                    let length = GROUP_GAMES.min(games - group * GROUP_GAMES) * N;
                    let place = (group * (GROUP_GAMES * N + 4)) as u64;
                    let bytes = self.bytes(offset.saturating_add(place), length + 4)?;
                    let (rows, _) = unseal(&bytes)?.as_chunks();
                    for (word, rows) in words.iter_mut().zip(rows.chunks(64)) {
                        *word &= rows
                            .iter()
                            .enumerate()
                            .fold(0, |word, (bit, row)| word | u64::from(admits(*row)) << bit);
                    }
                }
                Ok(words)
            },
            |mut words| {
                selection.words.append(&mut words);
                Ok(())
            },
        )
    }

    /// The games with such a name in a column.
    fn named(&self, column: usize, name: &NameTest) -> io::Result<Selection> {
        let mut named = Selection::none(usize::try_from(self.games()).map_err(|_| damaged())?);
        let mut texts = self.stored_texts(column)?;
        while texts.advance()? {
            if name.may_be_in_name(&texts.text)
                && name.finds(str::from_utf8(&texts.text).map_err(|_| damaged())?)
            {
                texts.visit(|game| named.insert(game))?;
            }
        }
        Ok(named)
    }

    /// Collects something for each distinct text of these columns that passes the test, from its
    /// selected games in each column. It works on several cores and keeps the texts in ascending
    /// order. A text without a selected game is left out.
    pub(super) fn fold_texts<const N: usize, T: Send>(
        &self,
        database: &Database,
        selection: &Selection,
        columns: [usize; N],
        wanted: impl Fn(&str) -> bool,
        fold: impl Fn([GamesOfText<'_>; N]) -> T + Sync,
    ) -> io::Result<Vec<(String, T)>> {
        let facts = self.game_facts(database)?;
        let columns = columns.iter().map(|column| self.stored_texts(*column));
        let mut columns = columns.collect::<io::Result<Vec<_>>>()?;
        let jobs = join_texts::<N>(&mut columns, wanted)?;
        let mut all = Vec::with_capacity(jobs.iter().map(Vec::len).sum());
        in_order(
            jobs.len(),
            |job| {
                let columns = columns.iter().enumerate().map(|(column, texts)| {
                    let ranks = jobs[job].iter().map(|(_, ranks)| ranks[column].clone());
                    texts.order.read_texts(ranks, selection, &facts)
                });
                let columns = columns.collect::<io::Result<Vec<_>>>()?;
                let folded = (0..jobs[job].len()).map(|text| {
                    let games = std::array::from_fn(|column| columns[column].of_text(text));
                    let is_selected = games.iter().any(|text| !text.games.is_empty());
                    is_selected.then(|| fold(games))
                });
                Ok(folded.collect::<Vec<_>>())
            },
            |mut folded| {
                all.append(&mut folded);
                Ok(())
            },
        )?;
        let texts = jobs.into_iter().flatten().map(|(text, _)| text);
        let folded = texts.zip(all);
        Ok(folded
            .filter_map(|(text, folded)| Some((text, folded?)))
            .collect())
    }

    /// Reads what the tables say about each game beside its texts.
    pub(super) fn game_facts(&self, database: &Database) -> io::Result<Vec<GameFacts>> {
        self.read_ratings(self.years(database)?, |year, ratings| GameFacts {
            year,
            ratings,
        })
    }

    /// The lower of the two ratings, zero if either one is missing.
    pub(super) fn lower_ratings(&self, years: &[u16]) -> io::Result<Vec<u16>> {
        self.read_ratings(years, |_, [white, black]| white.min(black))
    }

    fn read_ratings<T>(
        &self,
        years: &[u16],
        entry: impl Fn(u16, [u16; 2]) -> T,
    ) -> io::Result<Vec<T>> {
        let mut facts = Vec::with_capacity(years.len());
        let mut offset = self.lists.ratings;
        for years in years.chunks(GROUP_GAMES) {
            let bytes = self.bytes(offset, years.len() * 4 + 4)?;
            offset += bytes.len() as u64;
            let (ratings, _) = unseal(&bytes)?.as_chunks();
            let games = years.iter().zip(ratings);
            facts.extend(games.map(|(year, [a, b, c, d])| {
                entry(
                    *year,
                    [u16::from_le_bytes([*a, *b]), u16::from_le_bytes([*c, *d])],
                )
            }));
        }
        Ok(facts)
    }

    /// Complete dates in game order. Zero marks an unknown or invalid day.
    pub(super) fn game_dates(&self, database: &Database) -> io::Result<Vec<u32>> {
        let mut dates = vec![0; usize::try_from(self.games()).map_err(|_| damaged())?];
        let mut texts = self.ordered(database, DATE)?;
        while texts.advance()? {
            let text = str::from_utf8(&texts.text).map_err(|_| damaged())?;
            if let Some(date) = pgn_date(text) {
                texts.visit(|game| dates[game] = date)?;
            }
        }
        Ok(dates)
    }

    /// Adds the years that an index of an earlier version lacks, which are those of dates with
    /// dashes or in `UTCDate` alone.
    pub(super) fn add_missing_years(
        &self,
        database: &Database,
        years: &mut [u16],
    ) -> io::Result<()> {
        let lacks_dates = database.dates(self)?.is_some();
        let mut dates = self.ordered(database, DATE)?;
        while dates.advance()? {
            if (lacks_dates || dates.text.contains(&b'-'))
                && let Some(year) = pgn_year(str::from_utf8(&dates.text).map_err(|_| damaged())?)
            {
                dates.visit(|game| add_year(&mut years[game], year))?;
            }
        }
        Ok(())
    }

    /// The texts of a column in ascending order.
    fn ordered<'a>(&'a self, database: &Database, column: usize) -> io::Result<OrderedTexts<'a>> {
        if column == DATE
            && let Some(dates) = database.dates(self)?
        {
            return Ok(OrderedTexts::new(&dates.rows, Order::Known(&dates.order)));
        }
        self.stored_texts(column)
    }

    /// Reads the texts of a column in ascending order as the index holds them.
    fn stored_texts(&self, column: usize) -> io::Result<OrderedTexts<'_>> {
        let Column {
            offsets: [texts, order, groups],
            checksums: [texts_checksum, groups_checksum],
        } = self.lists.columns[column];
        let read = |offset: u64, length: Option<u64>, checksum| {
            let length = length.and_then(|length| usize::try_from(length).ok());
            let bytes = self.bytes(offset, length.ok_or_else(damaged)?)?;
            if crc32fast::hash(&bytes) == checksum {
                Ok(bytes)
            } else {
                Err(damaged())
            }
        };
        let count = self.games().div_ceil(GROUP_RANKS as u64) + 1;
        let groups = read(groups, Some(count * 8), groups_checksum)?;
        let (groups, _) = groups.as_chunks();
        let groups = groups.iter().map(|group| u64::from_le_bytes(*group));
        Ok(OrderedTexts::new(
            read(texts, order.checked_sub(texts), texts_checksum)?,
            Order::Stored {
                piece: self,
                groups: groups.collect(),
            },
        ))
    }

    /// Reads a group of an order that starts and ends at these offsets.
    fn read_order(
        &self,
        place: Range<u64>,
        count: usize,
        order: &mut Vec<usize>,
    ) -> io::Result<()> {
        let length = place.end.checked_sub(place.start).ok_or_else(damaged)?;
        let length = usize::try_from(length).map_err(|_| damaged())?;
        let bytes = self.bytes(place.start, length)?;
        let mut bytes = unseal(&bytes)?;
        order.clear();
        let mut game = 0_u64;
        for _ in 0..count {
            let stored = read_number(&mut bytes)?;
            // An odd number is a negative distance.
            game = game.wrapping_add(stored >> 1 ^ (stored & 1).wrapping_neg());
            if game >= self.games() {
                return Err(damaged());
            }
            order.push(usize::try_from(game).map_err(|_| damaged())?);
        }
        if bytes.is_empty() {
            Ok(())
        } else {
            Err(damaged())
        }
    }
}

impl Database {
    /// The dates of the games of an index if an earlier version wrote it without those that only
    /// a `UTCDate` tag names. The first call reads the tags of all its games without a year.
    pub(super) fn dates<'a>(&self, piece: &'a IndexPiece) -> io::Result<Option<&'a SortedTexts>> {
        if let Some(dates) = piece.dates.get() {
            return Ok(dates.as_ref());
        }
        let dates = self.read_dates(piece)?;
        Ok(piece.dates.get_or_init(|| dates).as_ref())
    }

    fn read_dates(&self, piece: &IndexPiece) -> io::Result<Option<SortedTexts>> {
        if !Dictionary::on_demand(self)?.has_name("UTCDate") {
            return Ok(None);
        }
        let first = piece.before.games + 1;
        let mut undated = Vec::new();
        let mut stored = piece.stored_texts(DATE)?;
        while stored.advance()? {
            let date = str::from_utf8(&stored.text).map_err(|_| damaged())?;
            if pgn_year(date).is_none() {
                stored.visit(|game| undated.push(first + game as u64))?;
            }
        }
        undated.sort_unstable();
        let missing = self.utc_dates(&undated)?;
        if missing.is_empty() {
            return Ok(None);
        }
        let games = usize::try_from(piece.games()).map_err(|_| damaged())?;
        let mut dates = Texts {
            known: HashMap::new(),
            games: vec![u32::MAX; games],
        };
        for (number, date) in missing {
            let game = usize::try_from(number - first).map_err(|_| damaged())?;
            dates.games[game] = dates.place(&date)?;
        }
        let mut stored = piece.stored_texts(DATE)?;
        while stored.advance()? {
            let mut left = Vec::new();
            stored.visit(|game| {
                if dates.games[game] == u32::MAX {
                    left.push(game);
                }
            })?;
            if !left.is_empty() {
                let date = str::from_utf8(&stored.text).map_err(|_| damaged())?;
                let place = dates.place(date)?;
                for game in left {
                    dates.games[game] = place;
                }
            }
        }
        // A damaged order can name one game twice and another never.
        if dates.games.contains(&u32::MAX) {
            return Err(damaged());
        }
        Ok(Some(dates.sorted()))
    }

    /// The dates that `UTCDate` gives to those of these games that have one there.
    fn utc_dates(&self, numbers: &[u64]) -> io::Result<Vec<(u64, Arc<str>)>> {
        let found = self
            .read_shares(numbers, |games, number| {
                let index = games.row_at(number - 1)?.next_utc_date()?;
                Ok(index.map(|index| (number, index)))
            })
            .map_err(OpenError::into_io)?;
        // Many games share a day.
        let mut known = HashMap::new();
        let mut decoder = Decoder::for_few_games(self, 0, Location::default())?;
        let mut dates = Vec::with_capacity(found.len());
        for (number, index) in found {
            let date = match known.entry(index) {
                Entry::Occupied(date) => date.into_mut(),
                Entry::Vacant(place) => {
                    let date = decoder.value(index)?;
                    place.insert(pgn_year(&date).map(|_| Arc::from(row_text(&date))))
                }
            };
            dates.extend(date.clone().map(|date| (number, date)));
        }
        Ok(dates)
    }

    /// Adds the dates that an index of an earlier version lacks to these cards, which are in the
    /// order of their games.
    pub(super) fn with_dates(&self, mut cards: Vec<Card>) -> io::Result<Vec<Card>> {
        if Dictionary::on_demand(self)?.has_name("UTCDate") {
            let rows = cards.iter().map(|card| &card.row);
            let undated = rows.filter(|row| pgn_year(&row.date).is_none());
            let undated: Vec<_> = undated.map(|row| row.number).collect();
            let mut missing = self.utc_dates(&undated)?.into_iter().peekable();
            for card in &mut cards {
                if let Some((_, date)) = missing.next_if(|(number, _)| *number == card.row.number) {
                    date.as_ref().clone_into(&mut card.row.date);
                }
            }
        }
        Ok(cards)
    }
}

/// The games of an index in the order of a column.
enum Order<'a> {
    Stored {
        piece: &'a IndexPiece,
        groups: Vec<u64>,
    },
    Known(&'a [u32]),
}

/// The selected games of adjacent texts in the order of a column.
struct TextGames {
    games: Vec<usize>,
    facts: Vec<GameFacts>,
    /// Where the games of each text end.
    ends: Vec<usize>,
}

/// The selected games of a text in one column, in ascending order.
#[derive(Clone, Copy)]
pub(super) struct GamesOfText<'a> {
    pub games: &'a [usize],
    /// What the tables say about each of them.
    pub facts: &'a [GameFacts],
}

impl TextGames {
    fn of_text(&self, text: usize) -> GamesOfText<'_> {
        let start = text.checked_sub(1).map_or(0, |before| self.ends[before]);
        let games = start..self.ends[text];
        GamesOfText {
            games: &self.games[games.clone()],
            facts: &self.facts[games],
        }
    }
}

/// The group of an order that was read last, and its games.
#[derive(Default)]
struct LoadedGroup {
    number: Option<usize>,
    games: Vec<usize>,
}

impl Order<'_> {
    fn games(&self) -> io::Result<usize> {
        match self {
            Self::Stored { piece, .. } => usize::try_from(piece.games()).map_err(|_| damaged()),
            Self::Known(order) => Ok(order.len()),
        }
    }

    /// Reads the selected games of texts with these ranks.
    fn read_texts(
        &self,
        texts: impl Iterator<Item = Range<usize>>,
        selection: &Selection,
        facts: &[GameFacts],
    ) -> io::Result<TextGames> {
        let mut loaded = LoadedGroup::default();
        let mut games = Vec::new();
        let mut ends = Vec::new();
        for ranks in texts {
            self.visit(ranks, &mut loaded, |game| {
                if selection.contains(game) {
                    games.push(game);
                }
            })?;
            ends.push(games.len());
        }
        Ok(TextGames {
            // The games of a text lie all over the collection. In a loop that does nothing else,
            // the processor fetches many of them from memory at once.
            facts: games.iter().map(|game| facts[*game]).collect(),
            games,
            ends,
        })
    }

    /// Visits the games with these ranks.
    fn visit(
        &self,
        mut ranks: Range<usize>,
        loaded: &mut LoadedGroup,
        mut visit: impl FnMut(usize),
    ) -> io::Result<()> {
        let (piece, groups) = match self {
            Self::Stored { piece, groups } => (piece, groups),
            Self::Known(order) => {
                order[ranks].iter().for_each(|game| visit(*game as usize));
                return Ok(());
            }
        };
        while !ranks.is_empty() {
            let group = ranks.start / GROUP_RANKS;
            let first = group * GROUP_RANKS;
            if loaded.number != Some(group) {
                let [start, end] = groups[group..].first_chunk().copied().ok_or_else(damaged)?;
                let games = usize::try_from(piece.games()).map_err(|_| damaged())?;
                let count = GROUP_RANKS.min(games - first);
                loaded.number = None;
                piece.read_order(start..end, count, &mut loaded.games)?;
                loaded.number = Some(group);
            }
            let end = ranks.end.min(first + loaded.games.len());
            loaded.games[ranks.start - first..end - first]
                .iter()
                .for_each(|game| visit(*game));
            ranks.start = end;
        }
        Ok(())
    }
}

/// The distinct texts of a column one after the other, with the games of each.
struct OrderedTexts<'a> {
    /// All stored texts, and where the one after the current text starts.
    bytes: Cow<'a, [u8]>,
    next: usize,
    order: Order<'a>,
    loaded: LoadedGroup,
    text: Vec<u8>,
    /// Which games of the order have the current text.
    ranks: Range<usize>,
}

impl<'a> OrderedTexts<'a> {
    fn new(bytes: impl Into<Cow<'a, [u8]>>, order: Order<'a>) -> Self {
        Self {
            bytes: bytes.into(),
            next: 0,
            order,
            loaded: LoadedGroup::default(),
            text: Vec::new(),
            ranks: 0..0,
        }
    }

    /// Goes to the next text. After the last one it returns false.
    fn advance(&mut self) -> io::Result<bool> {
        let mut input = &self.bytes[self.next..];
        let games = self.order.games()?;
        if input.is_empty() {
            let is_whole = self.ranks.end == games;
            self.ranks = games..games;
            return if is_whole { Ok(false) } else { Err(damaged()) };
        }
        let mut number =
            || read_number(&mut input).and_then(|n| usize::try_from(n).map_err(|_| damaged()));
        let [count, shared, length] = [number()?, number()?, number()?];
        let (rest, after) = input.split_at_checked(length).ok_or_else(damaged)?;
        if shared > self.text.len() || count == 0 || count > games - self.ranks.end {
            return Err(damaged());
        }
        self.text.truncate(shared);
        self.text.extend_from_slice(rest);
        self.next = self.bytes.len() - after.len();
        self.ranks = self.ranks.end..self.ranks.end + count;
        Ok(true)
    }

    /// Visits the games with the current text in ascending order.
    fn visit(&mut self, visit: impl FnMut(usize)) -> io::Result<()> {
        self.order
            .visit(self.ranks.clone(), &mut self.loaded, visit)
    }
}

/// The distinct texts of several columns that pass the test in ascending order, each with its ranks
/// in every column. They come in parts that are worth a thread of their own.
type JoinedTexts<const N: usize> = Vec<Vec<(String, [Range<usize>; N])>>;

fn join_texts<const N: usize>(
    columns: &mut [OrderedTexts<'_>],
    wanted: impl Fn(&str) -> bool,
) -> io::Result<JoinedTexts<N>> {
    const RANKS: usize = 16 * GROUP_RANKS;
    let mut is_left = [false; N];
    for (texts, is_left) in columns.iter_mut().zip(&mut is_left) {
        *is_left = texts.advance()?;
    }
    let mut parts = Vec::new();
    let mut part = Vec::new();
    let mut waiting = 0;
    loop {
        let left = columns.iter().zip(is_left).filter(|(_, is_left)| *is_left);
        let Some(text) = left.map(|(texts, _)| &texts.text).min().cloned() else {
            break;
        };
        let mut ranks = [const { 0..0 }; N];
        for (column, texts) in columns.iter_mut().enumerate() {
            if is_left[column] && texts.text == text {
                ranks[column] = texts.ranks.clone();
                is_left[column] = texts.advance()?;
            }
        }
        let text = String::from_utf8(text).map_err(|_| damaged())?;
        if wanted(&text) {
            waiting += ranks.iter().map(Range::len).sum::<usize>();
            part.push((text, ranks));
        }
        if waiting >= RANKS {
            parts.push(std::mem::take(&mut part));
            waiting = 0;
        }
    }
    parts.push(part);
    Ok(parts)
}

/// Finds the games of one page in the order of a column. Its texts can lie in several indexes of
/// several collections, and in later games without one.
pub(super) struct PageSearch<'a> {
    pub column: usize,
    pub descending: bool,
    /// The ranks of the wanted games among all chosen ones.
    pub page: Range<usize>,
    pub total: usize,
    pub chosen: &'a [crate::query::Chosen<'a>],
}

impl PageSearch<'_> {
    /// Returns the places of the games on the page in their order.
    pub(super) fn games(&self) -> io::Result<Vec<u64>> {
        let mut found = Vec::with_capacity(self.page.len());
        self.visit(|_, games| {
            if self.descending {
                found.extend(games.iter().rev());
            } else {
                found.extend(games);
            }
            Ok(())
        })?;
        if self.descending {
            found.reverse();
        }
        Ok(found)
    }

    /// Visits the texts on the page, each with the places of its games there. The texts always
    /// ascend, and so do the places for each.
    pub(super) fn visit(
        &self,
        mut visit: impl FnMut(&[u8], &[u64]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut sources = Vec::new();
        let mut later = Vec::new();
        for chosen in self.chosen {
            for (piece, selection) in &chosen.pieces {
                let mut texts = piece.ordered(chosen.database, self.column)?;
                if texts.advance()? {
                    sources.push((texts, chosen.first + piece.before.games, selection));
                }
            }
            later.extend(chosen.later.iter().map(|row| {
                let texts = [&row.white, &row.black, &row.date, &row.event];
                (texts[self.column].as_bytes(), chosen.place(row))
            }));
        }
        later.sort_unstable();
        let mut later = later.as_slice();
        // The page as ranks in ascending order of the texts.
        let wanted = if self.descending {
            self.total - self.page.end..self.total - self.page.start
        } else {
            self.page.clone()
        };
        let mut before = 0;
        let mut text = Vec::new();
        let mut games = Vec::new();
        while before < wanted.end {
            let texts = sources.iter().map(|(texts, ..)| texts.text.as_slice());
            let first = texts.chain(later.first().map(|(text, _)| *text)).min();
            text.clear();
            text.extend_from_slice(first.ok_or_else(damaged)?);

            let of_text = later.partition_point(|(other, _)| *other <= text.as_slice());
            let with_text = sources.iter().filter(|(texts, ..)| texts.text == text);
            let most = with_text
                .map(|(texts, ..)| texts.ranks.len())
                .sum::<usize>()
                + of_text;
            let is_before = before + most <= wanted.start;
            games.clear();
            let mut count = 0;
            for (texts, first, selection) in &mut sources {
                if texts.text != text {
                    continue;
                }
                if is_before && selection.is_every_game() {
                    count += texts.ranks.len();
                    continue;
                }
                let known = games.len();
                texts.visit(|game| {
                    if selection.contains(game) {
                        games.push(*first + game as u64);
                    }
                })?;
                count += games.len() - known;
            }
            if of_text > 0 {
                games.extend(later[..of_text].iter().map(|(_, place)| *place));
                // Another collection can follow these games.
                games.sort_unstable();
            }
            count += of_text;
            later = &later[of_text..];
            let end = before + count;
            if end > wanted.start {
                // Equal texts keep the order of the games also if the texts descend.
                let ranks = if self.descending {
                    end.saturating_sub(wanted.end)..end - wanted.start.max(before)
                } else {
                    wanted.start.saturating_sub(before)..wanted.end.min(end) - before
                };
                visit(&text, &games[ranks])?;
            }
            before = end;
            let mut advanced = Ok(());
            sources.retain_mut(|(texts, ..)| {
                texts.text != text
                    || texts.advance().unwrap_or_else(|error| {
                        advanced = Err(error);
                        false
                    })
            });
            advanced?;
        }
        Ok(())
    }
}

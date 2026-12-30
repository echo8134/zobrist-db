//! Pages of the games with a position in the order of any column.
//!
//! All matching games are put in order before a page is cut from them. The order is kept, so that
//! other pages of it and the page of a certain game need no search.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::slice;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use zobrist_core::rules::ChessPosition;

use crate::codec;
use crate::list_tables::{DATE, PageSearch};
use crate::novelty::days;
use crate::query::{Chosen, Limits, PAGE_SIZE, Request, games_on_page, join_moves, notation};
use crate::shared_games::{SharedGame, SharedGames};
use crate::{
    ComparisonGame, ComparisonMove, Database, GameColumn, GameOrder, Indexes, OpenError,
    PgnGameRow, PositionComparison,
};

/// How many orders and how many of their games a collection keeps. The newest order is always kept.
const KEPT_ORDERS: usize = 32;
const KEPT_GAMES: usize = 4 << 20;
/// With so many games for each match, reading the rows of the matches is faster than walking
/// through a table of all games.
const GAMES_FOR_EACH_ROW: u64 = 256;

/// Which games with a position to show, and their order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PositionQuery {
    /// The position, whose clocks do not matter.
    pub target: ChessPosition,
    /// Shows only games of this zero-based source. It never narrows the counts of the moves.
    pub source: Option<usize>,
    /// Shows only games that continue with this move. It never narrows the counts of the moves.
    pub san: Option<String>,
    /// The years that count for each source. A source without an entry has no restriction.
    pub years: Vec<Option<RangeInclusive<u16>>>,
    /// The complete PGN dates that count, as `YYYYMMDD`.
    pub dates: Option<RangeInclusive<u32>>,
    /// The rating that both players need at least.
    pub minimum_rating: Option<u16>,
    /// The order of the games. Games with equal values keep the order of their sources and
    /// numbers. That is also the order by number, across all sources.
    ///
    /// Dates are compared by the calendar, whether they have dots or dashes. In both directions a
    /// date without a day follows the known days of its month, one without a month follows the
    /// known months of its year, and all games without a known year come last as equals.
    pub order: GameOrder,
}

/// The latest orders that were asked for with this collection as the first source.
#[derive(Debug, Default)]
pub(super) struct PositionOrders(Mutex<VecDeque<Arc<PositionOrder>>>);

/// All games that a query shows, in their order.
#[derive(Debug)]
struct PositionOrder {
    sources: Vec<Weak<Indexes>>,
    query: PositionQuery,
    moves: Vec<ComparisonMove>,
    /// The place of the first game of each source. Places count through all sources.
    firsts: Vec<u64>,
    places: Vec<u64>,
    /// The places of a game and of one of its copies in another source, in ascending order.
    copies: Vec<(u64, u64)>,
}

impl PositionOrders {
    fn get(&self, sources: &[Weak<Indexes>], query: &PositionQuery) -> Option<Arc<PositionOrder>> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let same = kept.iter().find(|order| order.answers(sources, query));
        same.cloned()
    }

    fn keep(&self, order: &Arc<PositionOrder>) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // Another caller may have asked the same meanwhile.
        kept.retain(|other| !other.answers(&order.sources, &order.query));
        kept.push_back(Arc::clone(order));
        let mut games: usize = kept.iter().map(|order| order.places.len()).sum();
        while kept.len() > KEPT_ORDERS || kept.len() > 1 && games > KEPT_GAMES {
            games -= kept.pop_front().map_or(0, |order| order.places.len());
        }
    }
}

impl PositionOrder {
    fn answers(&self, sources: &[Weak<Indexes>], query: &PositionQuery) -> bool {
        self.query == *query
            && self.sources.len() == sources.len()
            && self.sources.iter().zip(sources).all(|(a, b)| a.ptr_eq(b))
    }

    /// The order for these sources, of which there is at least one.
    fn of(sources: &[Database], query: &PositionQuery) -> Result<Arc<Self>, OpenError> {
        let handles: Vec<_> = sources
            .iter()
            .map(|source| Arc::downgrade(&source.indexes))
            .collect();
        let kept = &sources[0].indexes.position_orders;
        if let Some(order) = kept.get(&handles, query) {
            return Ok(order);
        }
        let order = Arc::new(Self::find(sources, handles, query)?);
        kept.keep(&order);
        Ok(order)
    }

    fn find(
        sources: &[Database],
        handles: Vec<Weak<Indexes>>,
        query: &PositionQuery,
    ) -> Result<Self, OpenError> {
        let limits = query.limits();
        let mut firsts = Vec::with_capacity(sources.len());
        let mut chosen = Vec::with_capacity(sources.len());
        let mut moves = HashMap::new();
        let mut first = 0;
        for (index, database) in sources.iter().enumerate() {
            let mut games = Chosen {
                database,
                first,
                pieces: Vec::new(),
                later: Vec::new(),
            };
            let request = query.request(index, limits.as_ref(), usize::MAX);
            let found = database.compare_alone(request, Some(&mut games))?;
            join_moves(&mut moves, found.moves, index, sources.len());
            firsts.push(first);
            chosen.push(games);
            first += database.game_count();
        }
        let copies = if sources.len() > 1 {
            join_copies(sources, &mut chosen, query.source)?
        } else {
            Vec::new()
        };
        let shown = match query.source {
            Some(source) => slice::from_ref(&chosen[source]),
            None => &chosen,
        };
        let found = PositionComparison {
            moves: moves.into_values().collect(),
            ..PositionComparison::default()
        };
        Ok(Self {
            sources: handles,
            query: query.clone(),
            moves: found.sorted().moves,
            firsts,
            places: in_order(query.order, shown)?,
            copies,
        })
    }

    /// The source and the original number of the game at this place.
    fn game(&self, place: u64) -> (usize, u64) {
        let source = self.firsts.partition_point(|first| *first <= place) - 1;
        (source, place - self.firsts[source] + 1)
    }

    fn page(
        &self,
        sources: &[Database],
        page: NonZeroUsize,
    ) -> Result<PositionComparison, OpenError> {
        let places = self.places.chunks(PAGE_SIZE).nth(page.get() - 1);
        let places = places.unwrap_or_default();
        let mut wanted = vec![Vec::new(); sources.len()];
        for (rank, place) in places.iter().enumerate() {
            let (source, number) = self.game(*place);
            wanted[source].push((number, rank));
        }
        let mut rows = Vec::with_capacity(places.len());
        for (database, mut wanted) in sources.iter().zip(wanted) {
            wanted.sort_unstable();
            let (numbers, ranks): (Vec<_>, Vec<_>) = wanted.into_iter().unzip();
            let games = database.games_at_position(&numbers, &self.query.target)?;
            rows.extend(ranks.into_iter().zip(games));
        }
        rows.sort_unstable_by_key(|(rank, _)| *rank);
        let rows = rows.into_iter().zip(places).map(|((_, mut game), place)| {
            let start = self.copies.partition_point(|(shown, _)| shown < place);
            let copies = self.copies[start..].iter();
            let copies = copies.take_while(|(shown, _)| shown == place);
            game.origins = vec![self.game(*place)];
            game.origins
                .extend(copies.map(|(_, copy)| self.game(*copy)));
            game
        });
        Ok(PositionComparison {
            moves: self.moves.clone(),
            rows: rows.collect(),
            total: self.places.len(),
        })
    }

    /// The page that shows this game or a copy of it.
    fn page_of(&self, source: usize, number: u64) -> Option<NonZeroUsize> {
        let first = self.firsts.get(source)?;
        let wanted = first.checked_add(number.checked_sub(1)?)?;
        let end = self.firsts.get(source + 1);
        if end.is_some_and(|end| wanted >= *end) {
            return None;
        }
        let rank = |place: u64| self.places.iter().position(|other| *other == place);
        let rank = rank(wanted).or_else(|| {
            let shown = self.copies.iter().find(|(_, copy)| *copy == wanted)?.0;
            rank(shown)
        })?;
        NonZeroUsize::new(rank / PAGE_SIZE + 1)
    }
}

impl PositionQuery {
    fn limits(&self) -> Option<Limits> {
        (self.dates.is_some() || self.minimum_rating.is_some()).then(|| Limits {
            dates: self.dates.clone(),
            minimum_rating: self.minimum_rating,
        })
    }

    fn years(&self, source: usize) -> Option<&RangeInclusive<u16>> {
        self.years.get(source)?.as_ref()
    }

    fn request<'a>(
        &'a self,
        source: usize,
        limits: Option<&'a Limits>,
        offset: usize,
    ) -> Request<'a> {
        Request {
            target: &self.target,
            san: self.san.as_deref(),
            years: self.years(source),
            limits,
            offset,
            hidden: &[],
        }
    }
}

/// Finds the copies of the games that are shown. Without a selected source only the first of the
/// copies stays among the chosen games.
fn join_copies(
    sources: &[Database],
    chosen: &mut [Chosen<'_>],
    selected: Option<usize>,
) -> Result<Vec<(u64, u64)>, OpenError> {
    let shared = SharedGames::of(sources)?;
    let mut joined = Vec::new();
    let mut hidden = vec![Vec::new(); sources.len()];
    let mut matching: Vec<&SharedGame> = Vec::new();
    for copies in shared.copies() {
        matching.clear();
        let copies = copies.iter();
        matching.extend(copies.filter(|game| chosen[game.source].contains(game.number)));
        let by_source = matching.chunk_by(|a, b| a.source == b.source);
        // A collection can hold a game more than once. Its second copy matches only the second
        // copy in another collection.
        let most = by_source.clone().map(<[_]>::len).max().unwrap_or(0);
        for nth in 0..most {
            let mut same = by_source.clone().filter_map(|games| games.get(nth));
            let shown = match selected {
                None => same.next(),
                Some(selected) => same.clone().find(|game| game.source == selected),
            };
            let Some(shown) = shown else {
                continue;
            };
            for copy in same.filter(|copy| copy.source != shown.source) {
                let place = |source: usize, number| chosen[source].first + number - 1;
                joined.push((
                    place(shown.source, shown.number),
                    place(copy.source, copy.number),
                ));
                if selected.is_none() {
                    hidden[copy.source].push(copy.number);
                }
            }
        }
    }
    for (games, mut hidden) in chosen.iter_mut().zip(hidden) {
        hidden.sort_unstable();
        games.hide(&hidden);
    }
    joined.sort_unstable();
    Ok(joined)
}

/// The places of all these games in this order.
fn in_order(order: GameOrder, chosen: &[Chosen<'_>]) -> Result<Vec<u64>, OpenError> {
    let total: usize = chosen.iter().map(Chosen::count).sum();
    let games: u64 = chosen.iter().map(|games| games.database.game_count()).sum();
    let few = (total as u64).saturating_mul(GAMES_FOR_EACH_ROW) < games;
    if order.column == GameColumn::Number || !few {
        let places = if order.column == GameColumn::Date {
            by_date(order.descending, chosen, total)
        } else {
            games_on_page(order, chosen, 0..total, total)
        };
        if let Ok(places) = places {
            return Ok(places);
        }
    }
    let mut rows = Vec::with_capacity(total);
    for games in chosen {
        let found = games.rows()?;
        rows.extend(found.into_iter().map(|row| (games.place(&row), row)));
    }
    if order.column == GameColumn::Date {
        rows.sort_by_cached_key(|(place, row)| (date_key(&row.date, order.descending), *place));
    } else {
        rows.sort_unstable_by(|(a, left), (b, right)| order.compare(left, right).then(a.cmp(b)));
    }
    Ok(rows.into_iter().map(|(place, _)| place).collect())
}

/// Ascending keys put games in the order of their dates in this direction. The first number is the
/// last day that the date can mean, or the first one counted backwards. The second one is larger
/// the less of the date is known.
fn date_key(date: &str, descending: bool) -> (u32, u32) {
    // No game was played in the year zero.
    let Some(days) = days(date).filter(|days| *days.start() > 10_000) else {
        return (u32::MAX, u32::MAX);
    };
    let (first, last) = days.into_inner();
    let day = if descending { u32::MAX - first } else { last };
    (day, last - first)
}

/// The places of all these games by date.
fn by_date(descending: bool, chosen: &[Chosen<'_>], total: usize) -> io::Result<Vec<u64>> {
    let search = PageSearch {
        column: DATE,
        descending: false,
        page: 0..total,
        total,
        chosen,
    };
    let mut by_text = Vec::with_capacity(total);
    let mut texts = Vec::new();
    search.visit(|date, games| {
        let date = str::from_utf8(date).map_err(|_| codec::damaged())?;
        let start = by_text.len();
        by_text.extend_from_slice(games);
        texts.push((date_key(date, descending), start..by_text.len()));
        Ok(())
    })?;
    texts.sort_by_key(|(key, _)| *key);
    let mut places = Vec::with_capacity(total);
    for same in texts.chunk_by(|(a, _), (b, _)| a == b) {
        let start = places.len();
        for (_, games) in same {
            places.extend_from_slice(&by_text[games.clone()]);
        }
        // Several texts can mean the same date.
        if same.len() > 1 {
            places[start..].sort_unstable();
        }
    }
    Ok(places)
}

impl Chosen<'_> {
    fn contains(&self, number: u64) -> bool {
        let piece = self
            .pieces
            .partition_point(|(piece, _)| piece.covered.games < number);
        match self.pieces.get(piece) {
            Some((piece, games)) => {
                let game = usize::try_from(number - 1 - piece.before.games);
                game.is_ok_and(|game| games.contains(game))
            }
            None => self
                .later
                .binary_search_by_key(&number, |row| row.number)
                .is_ok(),
        }
    }

    /// Leaves out these chosen games, whose numbers ascend.
    fn hide(&mut self, hidden: &[u64]) {
        for (piece, games) in &mut self.pieces {
            for number in piece.covers(hidden) {
                if let Ok(game) = usize::try_from(number - 1 - piece.before.games) {
                    games.remove(game);
                }
            }
            games.count -= piece.covers(hidden).len();
        }
        self.later
            .retain(|row| hidden.binary_search(&row.number).is_err());
    }

    /// The rows of the games in ascending order.
    fn rows(&self) -> Result<Vec<PgnGameRow>, OpenError> {
        let database = self.database;
        let indexed = self.places().take(self.count() - self.later.len());
        let numbers: Vec<_> = indexed.map(|place| place - self.first).collect();
        let cards = database.index.as_ref().map_or_else(
            || Ok(Vec::new()),
            |index| {
                index
                    .cards(&numbers)
                    .and_then(|cards| database.with_dates(cards))
            },
        );
        let mut rows: Vec<_> = match cards {
            Ok(cards) => cards.into_iter().map(|card| card.row).collect(),
            // The index is damaged here.
            Err(_) => database.read_shares(&numbers, |games, number| {
                Ok(games.row_at(number)?.next_row(number + 1)?)
            })?,
        };
        rows.extend_from_slice(&self.later);
        Ok(rows)
    }
}

impl Database {
    /// Shows one page of the games with a position in any order, along with all continuations.
    /// The games are the same as those of [`Self::compare_position_by_source`], and so are the
    /// pages if they are ordered by ascending number.
    pub fn position_games(
        sources: &[Self],
        query: &PositionQuery,
        page: NonZeroUsize,
    ) -> Result<PositionComparison, OpenError> {
        check_source(sources, query)?;
        let limits = query.limits();
        if query.order.keeps_stored_order() {
            if limits.is_none() {
                let san = query.san.as_deref();
                if query.years.iter().all(Option::is_none) {
                    return Self::compare_position(sources, &query.target, query.source, san, page);
                }
                return Self::compare_position_by_source(
                    sources,
                    &query.target,
                    query.source,
                    san,
                    page,
                    |source| query.years(source),
                );
            }
            if let [database] = sources {
                let offset = (page.get() - 1).saturating_mul(PAGE_SIZE);
                let found = database.compare_alone(query.request(0, limits.as_ref(), offset), None);
                return Ok(found?.sorted());
            }
        }
        if sources.is_empty() {
            return Ok(PositionComparison::default());
        }
        PositionOrder::of(sources, query)?.page(sources, page)
    }

    /// The page of [`Self::position_games`] that shows this game, or none if the query leaves it
    /// out. A game is named by its zero-based source and its original number. It is also found by
    /// one of the other `origins` of its row.
    pub fn position_game_page(
        sources: &[Self],
        query: &PositionQuery,
        (source, number): (usize, u64),
    ) -> Result<Option<NonZeroUsize>, OpenError> {
        check_source(sources, query)?;
        if source >= sources.len() {
            return Ok(None);
        }
        Ok(PositionOrder::of(sources, query)?.page_of(source, number))
    }

    /// Reads these games, whose numbers ascend, up to the position that they all have.
    fn games_at_position(
        &self,
        numbers: &[u64],
        target: &ChessPosition,
    ) -> Result<Vec<ComparisonGame>, OpenError> {
        self.read_shares(numbers, |games, number| {
            let mut line = Vec::new();
            let record = games
                .at(number - 1)?
                .next_position(target, &mut line, true, None)?
                .ok_or_else(codec::damaged)?;
            let found = record.found.as_ref().ok_or_else(codec::damaged)?;
            Ok(Some(ComparisonGame {
                row: PgnGameRow::from_tags(number, &record.tags, record.result),
                origins: Vec::new(),
                ply: found.ply,
                san: found.next.map(|next| notation(next, target)),
            }))
        })
    }
}

fn check_source(sources: &[Database], query: &PositionQuery) -> Result<(), OpenError> {
    if query.source.is_some_and(|source| source >= sources.len()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Unknown collection").into());
    }
    Ok(())
}

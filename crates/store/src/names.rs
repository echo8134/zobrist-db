//! The players and tournaments of a collection. The tables of an index tell what their games add
//! up to, and only games without an index are read.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io;
use std::num::NonZeroUsize;

use crate::conditions::GameTest;
use crate::index_file::{Covered, IndexPiece, known_year};
use crate::list_tables::{BLACK, EVENT, GameFacts, WHITE};
use crate::query::{PAGE_SIZE, RESULTS};
use crate::{Condition, Database, OpenError, PgnGameRow, PlayerSearch, SearchText};

/// Which names of the games a list holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameKind {
    /// Everyone who played White or Black.
    Player,
    /// The values of the `Event` tag.
    Event,
}

/// The column that orders a list of names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameColumn {
    /// The name itself.
    Name,
    /// The number of games.
    Games,
    /// The share of points in finished games.
    Score,
    /// The highest rating of a player or the average rating in an event.
    Elo,
    /// The last year, then the first one.
    Years,
}

/// The order and page of a list of names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NameQuery {
    /// Which names to list.
    pub kind: NameKind,
    /// Finds players as a [`PlayerSearch`] and events as a [`SearchText`]. An empty text finds
    /// every name.
    pub find: String,
    /// The column to order names by. Equal names in this order follow the alphabet.
    pub sort: NameColumn,
    /// Put larger values first. Names without a value always come last.
    pub descending: bool,
}

/// One player or event and what its games add up to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NameRow {
    /// The name exactly as the games write it.
    pub name: String,
    /// All games, including unfinished ones.
    pub games: usize,
    /// Two for each win and one for each draw of the player. White's points in an event.
    pub half_points: usize,
    /// The finished games behind the points.
    pub finished: usize,
    /// The highest rating of a player or the average rating in an event.
    pub elo: Option<u16>,
    /// The first and last known year.
    pub years: Option<(u16, u16)>,
}

/// One page of names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NameList {
    /// Up to 100 names in the requested order.
    pub rows: Vec<NameRow>,
    /// The number of names across all pages.
    pub total: usize,
}

/// What the games of a name add up to.
struct Tally {
    games: usize,
    /// The games without a result, and those that the name won, lost and drew.
    results: [usize; RESULTS.len()],
    /// Zero without a rating.
    highest: u16,
    ratings: usize,
    rating_sum: usize,
    /// The last year is zero as long as no year is known.
    first_year: u16,
    last_year: u16,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            games: 0,
            results: [0; RESULTS.len()],
            highest: 0,
            ratings: 0,
            rating_sum: 0,
            first_year: u16::MAX,
            last_year: 0,
        }
    }
}

impl Tally {
    /// Adds the result, the year and the ratings of a game, but not the game itself, since a name
    /// on both sides must not count it twice.
    fn add(&mut self, result: usize, year: Option<u16>, ratings: &[u16]) {
        self.results[result] += 1;
        let year = year.unwrap_or(0);
        self.first_year = self.first_year.min(if year > 0 { year } else { u16::MAX });
        self.last_year = self.last_year.max(year);
        for rating in ratings {
            self.highest = self.highest.max(*rating);
            self.ratings += usize::from(*rating > 0);
            self.rating_sum += usize::from(*rating);
        }
    }

    /// Adds a game that the name played on this side, White being the first.
    fn add_side(&mut self, game: GameFacts, side: usize) {
        // What White won, Black lost.
        const RESULTS_OF_BLACK: [usize; RESULTS.len()] = [0, 2, 1, 3];
        let result = game.result();
        let result = if side == 0 {
            result
        } else {
            RESULTS_OF_BLACK[result]
        };
        self.add(result, known_year(game.year), &game.ratings[side..=side]);
    }

    /// Adds a game of an event, which has the results of White.
    fn add_to_event(&mut self, game: GameFacts) {
        self.games += 1;
        self.add(game.result(), known_year(game.year), &game.ratings);
    }

    fn include(&mut self, other: &Self) {
        self.games += other.games;
        for (count, other) in self.results.iter_mut().zip(other.results) {
            *count += other;
        }
        self.highest = self.highest.max(other.highest);
        self.ratings += other.ratings;
        self.rating_sum += other.rating_sum;
        self.first_year = self.first_year.min(other.first_year);
        self.last_year = self.last_year.max(other.last_year);
    }

    fn row(self, name: String, kind: NameKind) -> NameRow {
        let [_, won, lost, drawn] = self.results;
        NameRow {
            name,
            games: self.games,
            half_points: 2 * won + drawn,
            finished: won + lost + drawn,
            elo: match kind {
                NameKind::Player => Some(self.highest).filter(|highest| *highest > 0),
                NameKind::Event => (self.rating_sum + self.ratings / 2)
                    .checked_div(self.ratings)
                    .and_then(|average| u16::try_from(average).ok()),
            },
            years: (self.last_year > 0).then_some((self.first_year, self.last_year)),
        }
    }
}

/// Whether the text of a tag names somebody or something.
fn is_known(name: &str) -> bool {
    !matches!(name.trim(), "" | "?")
}

type Tallies = HashMap<String, Tally>;

/// The tally of a name, or none where the game does not know it.
fn tally<'a>(tallies: &'a mut Tallies, name: &str) -> Option<&'a mut Tally> {
    if !is_known(name) {
        return None;
    }
    // Most games repeat a known name, which then needs no copy.
    if !tallies.contains_key(name) {
        tallies.insert(name.to_owned(), Tally::default());
    }
    tallies.get_mut(name)
}

fn count(tallies: &mut Tallies, row: &PgnGameRow, kind: NameKind) {
    let game = GameFacts::of_row(row);
    match kind {
        NameKind::Player => {
            for (side, name) in [&row.white, &row.black].into_iter().enumerate() {
                let Some(tally) = tally(tallies, name) else {
                    continue;
                };
                // A name on both sides still has one game.
                tally.games += usize::from(side == 0 || row.white != row.black);
                tally.add_side(game, side);
            }
        }
        NameKind::Event => {
            if let Some(tally) = tally(tallies, &row.event) {
                tally.add_to_event(game);
            }
        }
    }
}

/// How many numbers both ascending lists hold.
fn count_common(left: &[usize], right: &[usize]) -> usize {
    let (mut next_left, mut next_right, mut common) = (0, 0, 0);
    while let (Some(a), Some(b)) = (left.get(next_left), right.get(next_right)) {
        common += usize::from(a == b);
        next_left += usize::from(a <= b);
        next_right += usize::from(b <= a);
    }
    common
}

impl IndexPiece {
    /// Adds up the matching games of each name that is found, in ascending order of the names.
    fn tally_names(
        &self,
        database: &Database,
        kind: NameKind,
        finds: impl Fn(&str) -> bool,
        test: &GameTest,
    ) -> io::Result<Vec<(String, Tally)>> {
        let selection = self.select(database, &test.0)?;
        let finds = |name: &str| is_known(name) && finds(name);
        match kind {
            NameKind::Player => self.fold_texts(
                database,
                &selection,
                [WHITE, BLACK],
                finds,
                |[white, black]| {
                    let mut tally = Tally {
                        games: white.games.len() + black.games.len()
                            - count_common(white.games, black.games),
                        ..Tally::default()
                    };
                    for (side, text) in [white, black].into_iter().enumerate() {
                        for game in text.facts {
                            tally.add_side(*game, side);
                        }
                    }
                    tally
                },
            ),
            NameKind::Event => self.fold_texts(database, &selection, [EVENT], finds, |[event]| {
                let mut tally = Tally::default();
                for game in event.facts {
                    tally.add_to_event(*game);
                }
                tally
            }),
        }
    }
}

impl NameQuery {
    fn compare(&self, left: &NameRow, right: &NameRow) -> Ordering {
        let directed = |order: Ordering| {
            if self.descending {
                order.reverse()
            } else {
                order
            }
        };
        let known = |left: bool, right: bool| right.cmp(&left);
        match self.sort {
            NameColumn::Name => directed(left.name.cmp(&right.name)),
            NameColumn::Games => directed(left.games.cmp(&right.games)),
            NameColumn::Score => known(left.finished > 0, right.finished > 0).then_with(|| {
                let left_share = left.half_points as u128 * right.finished as u128;
                directed(left_share.cmp(&(right.half_points as u128 * left.finished as u128)))
            }),
            NameColumn::Elo => known(left.elo.is_some(), right.elo.is_some())
                .then_with(|| directed(left.elo.cmp(&right.elo))),
            NameColumn::Years => {
                let latest = |row: &NameRow| row.years.map(|(first, last)| (last, first));
                known(left.years.is_some(), right.years.is_some())
                    .then_with(|| directed(latest(left).cmp(&latest(right))))
            }
        }
        .then_with(|| left.name.cmp(&right.name))
    }
}

impl Database {
    /// Lists the players or events of the games that meet all conditions. Games that lack a name
    /// count for none. Pages contain up to 100 names and count from 1.
    pub fn names(
        &self,
        query: &NameQuery,
        page: NonZeroUsize,
        conditions: &[Condition],
    ) -> Result<NameList, OpenError> {
        let mut rows: Vec<_> = self
            .tallies(query, &self.game_test(conditions)?)?
            .into_iter()
            .map(|(name, tally)| tally.row(name, query.kind))
            .collect();
        let total = rows.len();
        let start = (page.get() - 1).saturating_mul(PAGE_SIZE).min(total);
        let end = start.saturating_add(PAGE_SIZE).min(total);
        if end < total {
            rows.select_nth_unstable_by(end, |a, b| query.compare(a, b));
            rows.truncate(end);
        }
        rows.sort_unstable_by(|a, b| query.compare(a, b));
        rows.drain(..start);
        Ok(NameList { rows, total })
    }

    /// Each name that the query finds in the matching games, once.
    fn tallies(
        &self,
        query: &NameQuery,
        test: &GameTest,
    ) -> Result<Vec<(String, Tally)>, OpenError> {
        let player = PlayerSearch::new(&query.find);
        let event = SearchText::new(&query.find);
        let finds = |name: &str| match query.kind {
            NameKind::Player => player.finds(name),
            NameKind::Event => event.is_in(name),
        };
        let mut all = Vec::new();
        let mut covered = Covered::default();
        if let Some(index) = &self.index {
            let pieces = index.pieces.iter();
            let pieces = pieces.map(|piece| piece.tally_names(self, query.kind, finds, test));
            if let Ok(pieces) = pieces.collect::<io::Result<Vec<_>>>() {
                all = pieces.into_iter().flatten().collect();
                covered = index.covered;
            }
        }
        let mut later = Tallies::new();
        let mut decoder = self.decoder_after(covered)?;
        for number in covered.games + 1.. {
            let Some(row) = decoder.next_row(number)? else {
                break;
            };
            if test.admits(&row) {
                count(&mut later, &row, query.kind);
            }
        }
        all.extend(later.into_iter().filter(|(name, _)| finds(name)));
        // Several indexes and later games can each have a part of the games of a name.
        all.sort_by(|(left, _), (right, _)| left.cmp(right));
        all.dedup_by(|(name, tally), (kept, all)| {
            let is_same = name == kept;
            if is_same {
                all.include(tally);
            }
            is_same
        });
        Ok(all)
    }
}

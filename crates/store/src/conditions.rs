//! What a game must have to be found, and how a single game and the tables of an index answer it.

use std::ops::RangeInclusive;

use crate::game_set::GameSet;
use crate::query::RESULTS;
use crate::{
    AnnotationQuery, Database, MaterialQuery, OpenError, PgnGameRow, PlacementQuery, PlayerSearch,
    SearchText, pgn_eco, pgn_rating, pgn_year,
};

/// The name of a player or an event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Name {
    /// A part as someone types it. Players are matched as a [`PlayerSearch`] and events as a
    /// [`SearchText`].
    Part(String),
    /// The whole name exactly as the game writes it.
    Whole(String),
}

/// Whose rating must lie in a range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RatedPlayers {
    /// Both players.
    Both,
    /// At least one player.
    One,
    /// The average of both.
    Average,
}

/// One thing that a game must have.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Condition {
    /// This player has White or Black.
    Player(Name),
    /// These two play against each other, whoever has White.
    Pair(Name, Name),
    /// This player has White.
    White(Name),
    /// This player has Black.
    Black(Name),
    /// The event.
    Event(Name),
    /// The four-digit year of the PGN date. An unknown year is in no range.
    Years(RangeInclusive<u16>),
    /// Any of these result markers, or every result if there is none.
    Results(Vec<String>),
    /// Whose rating lies in which range. A missing or unreadable rating is in no range.
    Ratings(RatedPlayers, RangeInclusive<u16>),
    /// The first and last ECO code as [`pgn_eco`] reads them. A missing or unreadable code is in
    /// no range.
    Codes(RangeInclusive<u16>),
    /// The main line and its variations have these annotations.
    Annotations(AnnotationQuery),
    /// The main line reaches this material.
    Material(MaterialQuery),
    /// The main line has these pieces on their squares.
    Placement(PlacementQuery),
}

/// A name made ready for many comparisons.
pub(super) enum NameTest {
    Player(PlayerSearch),
    Event(SearchText),
    Whole(String),
}

impl NameTest {
    fn player(name: &Name) -> Self {
        match name {
            Name::Part(text) => Self::Player(PlayerSearch::new(text)),
            Name::Whole(name) => Self::Whole(name.clone()),
        }
    }

    fn event(name: &Name) -> Self {
        match name {
            Name::Part(text) => Self::Event(SearchText::new(text)),
            Name::Whole(name) => Self::Whole(name.clone()),
        }
    }

    /// Like [`SearchText::may_be_in_name`].
    pub(super) fn may_be_in_name(&self, name: &[u8]) -> bool {
        match self {
            Self::Player(player) => player.may_be_in_name(name),
            Self::Event(text) => text.may_be_in_name(name),
            Self::Whole(whole) => whole.as_bytes() == name,
        }
    }

    pub(super) fn finds(&self, name: &str) -> bool {
        match self {
            Self::Player(player) => player.finds(name),
            Self::Event(text) => text.is_in(name),
            Self::Whole(whole) => whole == name,
        }
    }
}

impl RatedPlayers {
    pub(super) fn are_in(
        self,
        range: &RangeInclusive<u16>,
        white: Option<u16>,
        black: Option<u16>,
    ) -> bool {
        let fits = |rating: Option<u16>| rating.is_some_and(|rating| range.contains(&rating));
        match self {
            Self::Both => fits(white) && fits(black),
            Self::One => fits(white) || fits(black),
            Self::Average => fits(white.zip(black).map(|(white, black)| white.midpoint(black))),
        }
    }
}

/// A condition that the row or the number of a game answers.
pub(super) enum Test {
    Player(NameTest),
    Pair(NameTest, NameTest),
    White(NameTest),
    Black(NameTest),
    Event(NameTest),
    Years(RangeInclusive<u16>),
    /// Whether games with each of the [`RESULTS`] are wanted.
    Results([bool; 4]),
    Ratings(RatedPlayers, RangeInclusive<u16>),
    Codes(RangeInclusive<u16>),
    Games(GameSet),
}

impl Test {
    /// None if the condition asks for nothing or for more than the row tells.
    fn of_row(condition: &Condition) -> Option<Self> {
        Some(match condition {
            Condition::Player(name) => Self::Player(NameTest::player(name)),
            Condition::Pair(one, other) => {
                Self::Pair(NameTest::player(one), NameTest::player(other))
            }
            Condition::White(name) => Self::White(NameTest::player(name)),
            Condition::Black(name) => Self::Black(NameTest::player(name)),
            Condition::Event(name) => Self::Event(NameTest::event(name)),
            Condition::Years(years) => Self::Years(years.clone()),
            Condition::Results(results) if results.is_empty() => return None,
            Condition::Results(results) => {
                Self::Results(RESULTS.map(|marker| results.iter().any(|result| result == marker)))
            }
            Condition::Ratings(players, range) => Self::Ratings(*players, range.clone()),
            Condition::Codes(codes) => Self::Codes(codes.clone()),
            Condition::Annotations(_) | Condition::Material(_) | Condition::Placement(_) => {
                return None;
            }
        })
    }

    fn admits(&self, row: &PgnGameRow) -> bool {
        let PgnGameRow { white, black, .. } = row;
        match self {
            Self::Player(player) => player.finds(white) || player.finds(black),
            Self::Pair(one, other) => {
                one.finds(white) && other.finds(black) || other.finds(white) && one.finds(black)
            }
            Self::White(player) => player.finds(white),
            Self::Black(player) => player.finds(black),
            Self::Event(event) => event.finds(&row.event),
            Self::Years(years) => pgn_year(&row.date).is_some_and(|year| years.contains(&year)),
            Self::Results(wanted) => RESULTS
                .iter()
                .zip(wanted)
                .any(|(marker, wanted)| *wanted && *marker == row.result),
            Self::Ratings(players, range) => {
                let [white, black] = [&row.white_elo, &row.black_elo]
                    .map(|rating| rating.as_deref().and_then(pgn_rating));
                players.are_in(range, white, black)
            }
            Self::Codes(codes) => {
                let code = row.eco.as_deref().and_then(pgn_eco);
                code.is_some_and(|code| codes.contains(&code))
            }
            Self::Games(games) => games.contains(row.number),
        }
    }
}

/// Whether a game meets every condition of a list.
pub(super) struct GameTest(pub(super) Vec<Test>);

impl GameTest {
    pub(super) fn admits(&self, row: &PgnGameRow) -> bool {
        self.0.iter().all(|test| test.admits(row))
    }
}

impl Database {
    /// Makes the conditions ready. Those that need the games themselves are looked up in the order
    /// of the list, each among the games that all others so far leave.
    pub(super) fn game_test(&self, conditions: &[Condition]) -> Result<GameTest, OpenError> {
        let tests = conditions.iter().filter_map(Test::of_row);
        let mut test = GameTest(tests.collect());
        // An index reads their tables only where the tests before them leave a game.
        test.0
            .sort_by_key(|test| matches!(test, Test::Ratings(..) | Test::Codes(_)));
        for condition in conditions {
            let games = if let Condition::Annotations(query) = condition {
                self.annotated_games(query, &test)?
            } else if let Condition::Material(query) = condition {
                self.games_with_material(query, &test)?
            } else if let Condition::Placement(query) = condition {
                self.games_with_placement(query, &test)?
            } else {
                continue;
            };
            // These games also meet the conditions before.
            test = GameTest(vec![Test::Games(games)]);
        }
        Ok(test)
    }
}

#[cfg(test)]
mod tests {
    use super::{PgnGameRow, RatedPlayers, Test};

    #[test]
    fn a_missing_rating_lies_in_no_range() {
        let elos = [
            ("2600", "2700"),
            ("2590", "2610"),
            ("2590", "2700"),
            ("", "2600"),
            ("0", "x"),
        ];
        for (players, expected) in [
            (RatedPlayers::Both, [true, false, false, false, false]),
            (RatedPlayers::One, [true, true, true, true, false]),
            (RatedPlayers::Average, [true, true, true, false, false]),
        ] {
            let ratings = Test::Ratings(players, 2600..=u16::MAX);
            let admitted = elos.map(|(white, black)| {
                ratings.admits(&PgnGameRow {
                    white_elo: Some(white.to_owned()),
                    black_elo: Some(black.to_owned()),
                    ..PgnGameRow::default()
                })
            });
            assert_eq!(admitted, expected, "{players:?}");
            assert!(!ratings.admits(&PgnGameRow {
                eco: Some("A00".to_owned()),
                ..PgnGameRow::default()
            }));
        }
    }
}

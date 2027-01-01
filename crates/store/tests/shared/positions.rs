//! The games with a position as the games themselves give them, one after the other.

use std::collections::HashMap;

use zobrist_core::game::{Game, Move, Outcome};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{
    ComparisonGame, ComparisonMove, DatabaseMove, PgnGameRow, PositionComparison, PositionQuery,
};

use crate::rows::{self, year};

/// The first time that a game has a position.
pub struct Occurrence {
    pub row: PgnGameRow,
    pub year: Option<u16>,
    result: Outcome,
    pub ply: usize,
    pub next: Option<(Move, String)>,
}

/// Every first occurrence of every position, found by stepping through the games themselves.
pub fn occurrences(games: &[Game]) -> HashMap<ChessPosition, Vec<Occurrence>> {
    let mut found: HashMap<ChessPosition, Vec<Occurrence>> = HashMap::new();
    for (game, row) in games.iter().zip(rows::of(games)) {
        let year = year(&row.date);
        let mut add = |position: ChessPosition, ply, next| {
            let games = found.entry(position).or_default();
            if games
                .last()
                .is_none_or(|last| last.row.number != row.number)
            {
                games.push(Occurrence {
                    row: row.clone(),
                    year,
                    result: game.result(),
                    ply,
                    next,
                });
            }
        };
        let mut end = game.start_position().clone();
        let mut plies = 0;
        for step in game.steps() {
            let next = (step.node().played(), step.notation());
            add(step.position_before().clone(), plies, Some(next));
            end = step.position_after();
            plies += 1;
        }
        add(end, plies, None);
    }
    found
}

/// What the games themselves say about the next moves, in the order of the answers.
pub fn count_moves(games: &[&Occurrence]) -> Vec<ComparisonMove> {
    let mut moves: Vec<(ComparisonMove, DatabaseMove)> = Vec::new();
    for game in games {
        let Some((played, san)) = &game.next else {
            continue;
        };
        let known = moves.iter().position(|(row, _)| row.played == *played);
        let index = known.unwrap_or(moves.len());
        if known.is_none() {
            let row = ComparisonMove {
                played: *played,
                san: san.clone(),
                cells: Vec::new(),
            };
            let counts = DatabaseMove {
                san: san.clone(),
                ..DatabaseMove::default()
            };
            moves.push((row, counts));
        }
        let counts = &mut moves[index].1;
        counts.games += 1;
        match game.result {
            Outcome::WhiteWin => counts.white_wins += 1,
            Outcome::BlackWin => counts.black_wins += 1,
            Outcome::Draw => counts.draws += 1,
            Outcome::Unknown => {}
        }
    }
    moves.sort_by(|(_, a), (_, b)| b.games.cmp(&a.games).then_with(|| a.san.cmp(&b.san)));
    let complete = |(mut row, counts): (ComparisonMove, _)| {
        row.cells.push(Some(counts));
        row
    };
    moves.into_iter().map(complete).collect()
}

/// Copies get the same number. Games without both players are never copies.
fn identities(collections: &[Vec<Game>]) -> Vec<Vec<Option<usize>>> {
    let mut known: HashMap<Vec<String>, usize> = HashMap::new();
    let mut identity = |game: &Game| {
        let unnamed = |tag: Option<&str>| tag.is_none_or(|name| ["", "?", "-"].contains(&name));
        if unnamed(game.tag("White")) || unnamed(game.tag("Black")) {
            return None;
        }
        let tags = ["White", "Black", "Event", "Site", "Date", "Round", "Result"];
        let mut game_text = vec![
            format!("{:?}", tags.map(|name| game.tag(name))),
            format!("{:?} {:?}", game.result(), game.start_position()),
        ];
        game_text.extend(
            game.steps()
                .map(|step| format!("{:?}", step.node().played())),
        );
        let next = known.len();
        Some(*known.entry(game_text).or_insert(next))
    };
    let collections = collections.iter();
    collections
        .map(|games| games.iter().map(&mut identity).collect())
        .collect()
}

fn compare(
    found: &[Vec<&Occurrence>],
    identities: &[Vec<Option<usize>>],
    source: Option<usize>,
    san: Option<&str>,
) -> PositionComparison {
    let identity = |source: usize, game: &Occurrence| {
        let index = usize::try_from(game.row.number - 1).unwrap_or(usize::MAX);
        identities[source][index]
    };
    let ranked = |source: usize| {
        let games = found[source].iter().filter(move |game| {
            san.is_none() || san == game.next.as_ref().map(|(_, san)| san.as_str())
        });
        games.map(move |game| (identity(source, game), *game))
    };
    let mut rows: Vec<(Option<usize>, ComparisonGame)> = Vec::new();
    let first = source.map_or(0..found.len(), |source| source..source + 1);
    for index in first.chain((0..found.len()).filter(|index| source.is_some_and(|s| s != *index))) {
        let mut joined: Vec<bool> = vec![false; rows.len()];
        for (identity, game) in ranked(index) {
            let copy = (0..joined.len())
                .find(|&row| !joined[row] && identity.is_some() && rows[row].0 == identity);
            if let Some(row) = copy {
                joined[row] = true;
                rows[row].1.origins.push((index, game.row.number));
            } else if source.is_none_or(|source| source == index) {
                let row = ComparisonGame {
                    row: game.row.clone(),
                    origins: vec![(index, game.row.number)],
                    ply: game.ply,
                    san: game.next.as_ref().map(|(_, san)| san.clone()),
                };
                rows.push((identity, row));
            }
        }
    }
    let total = rows.len();
    let rows = rows.into_iter().map(|(_, row)| row).collect();

    let mut moves: Vec<ComparisonMove> = Vec::new();
    for (index, games) in found.iter().enumerate() {
        for mut counted in count_moves(games) {
            let known = moves.iter().position(|row| row.played == counted.played);
            let row = known.unwrap_or(moves.len());
            if known.is_none() {
                moves.push(ComparisonMove {
                    cells: vec![None; found.len()],
                    ..counted.clone()
                });
            }
            moves[row].cells[index] = counted.cells.remove(0);
        }
    }
    let games =
        |row: &ComparisonMove| -> usize { row.cells.iter().flatten().map(|cell| cell.games).sum() };
    moves.sort_by(|a, b| games(b).cmp(&games(a)).then_with(|| a.san.cmp(&b.san)));
    PositionComparison { moves, rows, total }
}

/// The games of some collections by the positions that they reach.
pub struct Collections {
    found: Vec<HashMap<ChessPosition, Vec<Occurrence>>>,
    identities: Vec<Vec<Option<usize>>>,
}

impl Collections {
    pub fn new(collections: &[Vec<Game>]) -> Self {
        Self {
            found: collections.iter().map(|games| occurrences(games)).collect(),
            identities: identities(collections),
        }
    }

    /// The answer with the games of all pages in their original order, as far as this admits them.
    pub fn answer(
        &self,
        query: &PositionQuery,
        admits: impl Fn(&PgnGameRow) -> bool,
    ) -> PositionComparison {
        let found = self.found.iter().enumerate().map(|(source, found)| {
            let years = query.years.get(source).and_then(Option::as_ref);
            let in_years = |game: &&Occurrence| {
                years.is_none_or(|years| game.year.is_some_and(|year| years.contains(&year)))
            };
            let games = found.get(&query.target).into_iter().flatten();
            let games = games.filter(in_years).filter(|game| admits(&game.row));
            games.collect::<Vec<_>>()
        });
        let found: Vec<_> = found.collect();
        compare(&found, &self.identities, query.source, query.san.as_deref())
    }
}

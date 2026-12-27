//! Which games of a collection match a question that only the games themselves answer.

use std::sync::{Mutex, PoisonError};

use crate::conditions::GameTest;
use crate::positions::GameReader;
use crate::{Database, OpenError};

/// Some games of a collection.
#[derive(Debug)]
pub(super) struct GameSet(Vec<u64>);

impl GameSet {
    /// Whether the game with this one-based number is one of them.
    pub(super) fn contains(&self, number: u64) -> bool {
        self.from(number) & 1 == 1
    }

    /// A bit for each of the 64 games from this one-based number on.
    pub(super) fn from(&self, number: u64) -> u64 {
        let word = |index: u64| {
            let index = usize::try_from(index).ok();
            index.and_then(|index| self.0.get(index)).copied()
        };
        let [index, shift] = [number / 64, number % 64];
        let first = word(index).unwrap_or_default() >> shift;
        let later = word(index + 1).unwrap_or_default();
        // One shift by all 64 bits would be an overflow.
        first | later << (63 - shift) << 1
    }

    fn for_games(count: u64) -> Result<Self, OpenError> {
        let words = usize::try_from(count / 64 + 1).map_err(|_| OpenError::Damaged)?;
        Ok(Self(vec![0; words]))
    }

    /// Adds a game whose number is at most the count that the set was made for.
    fn add(&mut self, number: u64) {
        if let Ok(word) = usize::try_from(number / 64) {
            self.0[word] |= 1 << (number % 64);
        }
    }
}

/// The latest question and what is known about the games so far.
#[derive(Debug)]
pub(super) struct Answer<Query> {
    query: Query,
    read: GameSet,
    found: GameSet,
}

impl Database {
    /// The matching games among those that pass the test. What the games answer is kept, so that
    /// the same question again reads only games that no earlier test let pass.
    pub(super) fn matching_games<Query: Clone + PartialEq>(
        &self,
        kept: &Mutex<Option<Answer<Query>>>,
        query: &Query,
        among: &GameTest,
        matches: impl Fn(&mut GameReader<'_>, u64) -> Result<bool, OpenError> + Sync,
    ) -> Result<GameSet, OpenError> {
        let among = self.numbers(among)?;
        let none = || GameSet::for_games(self.game_count());
        let mut games = none()?;
        let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = match &mut *kept {
            Some(answer) if answer.query == *query => answer,
            kept => kept.insert(Answer {
                query: query.clone(),
                read: none()?,
                found: none()?,
            }),
        };
        let unread = among
            .iter()
            .filter(|number| !answer.read.contains(**number));
        let unread: Vec<_> = unread.copied().collect();
        let matching = self.read_shares(&unread, |games, number| {
            Ok(matches(games, number)?.then_some(number))
        })?;
        for number in unread {
            answer.read.add(number);
        }
        for number in matching {
            answer.found.add(number);
        }
        for number in among {
            if answer.found.contains(number) {
                games.add(number);
            }
        }
        drop(kept);
        Ok(games)
    }
}

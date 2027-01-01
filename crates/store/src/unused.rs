//! Finds the tag names and values that no game uses any more, such as a name that the player has
//! corrected. A new file has zeros in their place, so that all others keep their numbers.

use std::collections::BTreeSet;
use std::io::{self, BufRead};
use std::ops::Range;

use crate::Database;
use crate::codec::{Header, damaged, read_number, skip, visit_tags};
use crate::storage::{BLOCK, GAMES, NAMES, PARTS, StoredSegment, VALUES};
use crate::writer::Exchange;

/// Where the texts lie in each part that no game uses, in ascending order.
#[derive(Default)]
pub(super) struct Unused([Vec<Range<u64>>; PARTS]);

impl Unused {
    /// Those of a collection once this game has been exchanged, if there is one.
    pub(super) fn of(collection: &Database, exchange: Option<&Exchange>) -> io::Result<Self> {
        let mut used = [NAMES, VALUES].map(|part| {
            let new = exchange.map_or(0, |exchange| exchange.bytes[part].len() as u64);
            let most = collection.state.lengths()[part] + new;
            (part, Vec::new(), most)
        });
        let mut games = collection.reader(GAMES, 0)?;
        let mut left = collection.game_count();
        if let Some(exchange) = exchange {
            mark(&mut used, &mut games, exchange.game)?;
            mark(&mut used, &mut exchange.bytes[GAMES].as_slice(), 1)?;
            games.seek(exchange.earlier[GAMES].end)?;
            left -= exchange.game + 1;
        }
        mark(&mut used, &mut games, left)?;
        let mut unused = Self::default();
        for (part, used, _) in used {
            let mut texts = collection.reader(part, 0)?;
            let mut used = used.into_iter();
            while !texts.fill_buf()?.is_empty() {
                let length = read_number(&mut texts)?;
                let start = texts.position;
                if used.next().unwrap_or_default() {
                    skip(&mut texts, length)?;
                } else if texts.read_vec(length)?.iter().any(|byte| *byte != 0) {
                    unused.0[part].push(start..texts.position);
                }
            }
        }
        Ok(unused)
    }

    /// Refuses a written collection in which a game uses one of these texts. This reads the tags in
    /// another way than [`Self::of`], so a mistake there cannot cost a game its names.
    pub(super) fn verify(&self, written: &Database) -> io::Result<()> {
        if self.0.iter().all(Vec::is_empty) {
            return Ok(());
        }
        let [names, values] = [NAMES, VALUES].map(|part| self.numbers(part, written));
        let [names, values] = [names?, values?];
        visit_tags(written, |tags| {
            let mut tags = tags.iter();
            if tags.any(|(name, _, value)| names.contains(name) || values.contains(value)) {
                let problem = "A name that a game uses did not read back.";
                return Err(io::Error::new(io::ErrorKind::InvalidData, problem));
            }
            Ok(())
        })
    }

    /// The numbers of these texts in a part of a collection.
    pub(super) fn numbers(&self, part: usize, collection: &Database) -> io::Result<BTreeSet<u64>> {
        let mut texts = collection.reader(part, 0)?;
        let mut numbers = BTreeSet::new();
        let mut passed = 0;
        for text in &self.0[part] {
            while texts.position < text.end {
                let length = read_number(&mut texts)?;
                skip(&mut texts, length)?;
                passed += 1;
            }
            numbers.insert(passed - 1);
        }
        Ok(numbers)
    }

    /// Clears these texts in bytes of a part that start at this position.
    pub(super) fn clear(&self, part: usize, position: u64, bytes: &mut [u8]) {
        clear(&self.0[part], position, bytes);
    }

    /// Where these texts lie in a segment, counted from its first byte.
    pub(super) fn within(&self, stored: &StoredSegment) -> Vec<Range<u64>> {
        let mut within = Vec::new();
        for (part, texts) in self.0.iter().enumerate() {
            let before = stored.before[part];
            let end = before + stored.segment.lengths[part];
            let start = stored.segment.start(part);
            let first = texts.partition_point(|text| text.end <= before);
            let here = texts[first..].iter().take_while(|text| text.start < end);
            within.extend(here.map(|text| {
                start + text.start.max(before) - before..start + text.end.min(end) - before
            }));
        }
        within
    }
}

/// The blocks of a segment that hold a byte of these ranges.
pub(super) fn blocks(ranges: &[Range<u64>]) -> BTreeSet<usize> {
    let block = BLOCK as u64;
    let blocks = ranges
        .iter()
        .flat_map(|range| range.start / block..range.end.div_ceil(block));
    blocks
        .filter_map(|block| usize::try_from(block).ok())
        .collect()
}

/// Fills what lies in these ascending ranges with zeros. The bytes start at this position.
pub(super) fn clear(ranges: &[Range<u64>], position: u64, bytes: &mut [u8]) {
    let end = position + bytes.len() as u64;
    let first = ranges.partition_point(|range| range.end <= position);
    for range in ranges[first..].iter().take_while(|range| range.start < end) {
        let within = [range.start, range.end].map(|byte| {
            let byte = byte.clamp(position, end) - position;
            usize::try_from(byte).unwrap_or(usize::MAX)
        });
        bytes[within[0]..within[1]].fill(0);
    }
}

/// Marks the tag names and values of the next games by their numbers. A part holds fewer of them
/// than it has bytes.
fn mark(
    used: &mut [(usize, Vec<bool>, u64); 2],
    games: &mut impl BufRead,
    count: u64,
) -> io::Result<()> {
    for _ in 0..count {
        Header::read(games)?.skip_start(games)?;
        for _ in 0..read_number(games)? {
            for (_, used, most) in &mut *used {
                let index = read_number(games)?;
                if index >= *most {
                    return Err(damaged());
                }
                let index = usize::try_from(index).map_err(|_| damaged())?;
                if index >= used.len() {
                    used.resize(index + 1, false);
                }
                used[index] = true;
            }
        }
    }
    Ok(())
}

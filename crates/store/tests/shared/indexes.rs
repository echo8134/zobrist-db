//! Where a collection keeps its indexes, and how to search it without them.

use std::error::Error;
use std::ops::Range;
use std::path::Path;
use std::{array, fs};

use zobrist_store::Database;

/// Where the newest state of a collection says that its indexes lie.
pub fn indexes(bytes: &[u8]) -> Vec<Range<usize>> {
    let number = |start| usize::from_le_bytes(array::from_fn(|index| bytes[start + index]));
    let state = number(12);
    let counts = number(state + 44).to_le_bytes();
    let [segments, indexes] = [0, 4].map(|start| {
        let count = array::from_fn(|index| counts[start + index]);
        u32::from_le_bytes(count) as usize
    });
    let entries = state + 68 + 68 * segments;
    let entries = (0..indexes).map(|index| entries + 16 * index);
    let places = entries.map(|entry| (number(entry), number(entry + 8)));
    places
        .map(|(start, length)| start..start + length)
        .collect()
}

/// Opens a copy of a collection whose indexes are damaged, so that every search reads its games.
pub fn without_index(path: &Path) -> Result<Database, Box<dyn Error>> {
    let mut bytes = fs::read(path)?;
    let indexes = indexes(&bytes);
    assert_ne!(indexes, []);
    for index in indexes {
        bytes[index.end - 1] ^= 1;
    }
    let copy = path.with_extension("without-index");
    fs::write(&copy, bytes)?;
    Ok(Database::open(&copy)?)
}

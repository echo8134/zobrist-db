//! Letters of one to four bytes and texts that place them around a limit.

use std::collections::BTreeSet;

/// Letters of one, two, three and four bytes. The reader looks for a byte order mark, and the
/// last three begin with the same byte as one.
pub const LETTERS: [char; 8] = [
    'x',
    'é',
    '棋',
    '🙂',
    '\u{10ffff}',
    '\u{f900}',
    '\u{fb01}',
    '\u{fffd}',
];

/// A text of so many bytes that ends with as many of these letters as fit.
pub fn ending_with(letter: char, bytes: usize) -> String {
    let width = letter.len_utf8();
    let letters = letter.to_string().repeat(bytes / width);
    "x".repeat(bytes % width) + &letters
}

/// The widths of letters and the bytes inside them that a limit fell on.
#[derive(Default)]
pub struct Cuts(BTreeSet<(usize, usize)>);

impl Cuts {
    /// Notes where a limit after so many bytes falls in the text.
    pub fn note(&mut self, text: &str, limit: usize) {
        let letters = text.char_indices();
        let letter = letters.map(|(start, c)| (start, c.len_utf8()));
        let mut cut = letter.filter(|(start, width)| (*start..start + width).contains(&limit));
        let (start, width) = cut.next().unwrap();
        self.0.insert((width, limit - start));
    }

    pub fn assert_complete(&self) {
        let all = (1..=4).flat_map(|width| (0..width).map(move |byte| (width, byte)));
        assert_eq!(self.0, all.collect::<BTreeSet<_>>());
    }
}

/// The text with another letter in the place of each of its letters, and then in the place of as
/// many bytes as that letter has. Each comes with the place. The text itself is ASCII.
pub fn with_another_letter(text: &str) -> impl Iterator<Item = (usize, String)> {
    let places = (0..text.len()).flat_map(|start| LETTERS.map(|letter| (start, letter)));
    places.flat_map(move |(start, letter)| {
        let ends = [start + 1, start + letter.len_utf8()];
        ends.map(|end| {
            let behind = text.get(end..).unwrap_or("");
            (start, format!("{}{letter}{behind}", &text[..start]))
        })
    })
}

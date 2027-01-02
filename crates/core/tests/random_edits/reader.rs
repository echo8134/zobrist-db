//! Reads the PGN that the library writes, without the reader of the library.

use zobrist_core::game::{Move, Outcome};
use zobrist_core::rules::{ChessPosition, WrittenMove, WrittenPosition};

use crate::model::{Content, Line, Node, after};

/// Reads one game that is written without mistakes, except that a game with only tags can have a
/// `FEN` tag that nobody can read. Only the rules of chess come from the library.
pub fn read(text: &str) -> Content {
    let mut tags = Vec::new();
    let mut rest = text;
    while let Some(tag) = rest.strip_prefix('[') {
        let (line, further) = tag.split_once("\"]\n").unwrap();
        let (name, value) = line.split_once(" \"").unwrap();
        let mut letters = value.chars();
        let mut value = String::new();
        while let Some(letter) = letters.next() {
            let is_escape = letter == '\\';
            value.push(if is_escape {
                letters.next().unwrap()
            } else {
                letter
            });
        }
        tags.push((name.to_owned(), value));
        rest = further;
    }
    let start = tags.iter().find(|(name, _)| name == "FEN");
    let start = start.map_or(Ok(WrittenPosition::start()), |(_, fen)| fen.parse());
    let is_refused = start.is_err();
    let start: WrittenPosition = start.unwrap_or(WrittenPosition::start());
    let start = start.check(start.castling_rules(), &[]).unwrap();
    let mut words = words(rest).into_iter();
    let (moves, comments, end) = read_line(&mut words, start.clone());
    assert_eq!(words.next(), None);
    assert!(!is_refused || moves.is_empty() && comments.is_empty());
    let result = match end.as_str() {
        "1-0" => Outcome::WhiteWin,
        "0-1" => Outcome::BlackWin,
        "1/2-1/2" => Outcome::Draw,
        end => {
            assert_eq!(end, "*");
            Outcome::Unknown
        }
    };
    Content {
        tags,
        start,
        comments,
        moves,
        result,
    }
}

/// Comments with their braces, parentheses, moves, glyphs and the result.
fn words(movetext: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut rest = movetext.trim_start();
    while let Some(first) = rest.chars().next() {
        let length = match first {
            '{' => rest.find('}').unwrap() + 1,
            '(' | ')' => 1,
            _ => rest.find([' ', '\n', ')']).unwrap(),
        };
        words.push(rest[..length].to_owned());
        rest = rest[length..].trim_start();
    }
    words
}

/// Reads up to the end of the line. Returns its moves, the comments of a line without moves, and
/// the word that ends it.
fn read_line(
    words: &mut impl Iterator<Item = String>,
    mut position: ChessPosition,
) -> (Line, Vec<String>, String) {
    let mut line = Line::new();
    let mut before_last = position.clone();
    let mut waiting = Vec::new();
    loop {
        let word = words.next().unwrap();
        let closed = line.last().is_none_or(|last| !last.variations.is_empty());
        if let Some(comment) = word.strip_prefix('{') {
            let comment = comment.strip_suffix('}').unwrap();
            let literal = comment
                .strip_prefix("[%zobrist literal] ")
                .unwrap_or(comment);
            match (comment.strip_prefix("[%zobrist before] "), line.last_mut()) {
                (Some(before), _) => waiting.push(before.to_owned()),
                (None, Some(last)) if !closed => last.after.push(literal.to_owned()),
                (None, _) => waiting.push(literal.to_owned()),
            }
        } else if word == "(" {
            let (variation, comments, end) = read_line(words, before_last.clone());
            assert!(!variation.is_empty() && comments.is_empty() && end == ")");
            line.last_mut().unwrap().variations.push(variation);
        } else if let Some(glyph) = word.strip_prefix('$') {
            assert!(!closed);
            line.last_mut()
                .unwrap()
                .symbols
                .push(glyph.parse().unwrap());
        } else if [")", "1-0", "0-1", "1/2-1/2", "*"].contains(&word.as_str()) {
            if let Some(last) = line.last_mut() {
                last.after.append(&mut waiting);
            }
            return (line, waiting, word);
        } else if word.ends_with('.') {
            let number = format!("{}.", position.fullmoves());
            let dots = position.turn().choose("", "..");
            assert_eq!(word, number + dots);
        } else {
            let written: WrittenMove = word.parse().unwrap();
            let played = if written == WrittenMove::Pass {
                Move::Null
            } else {
                Move::Legal(written.to_move(&position).unwrap())
            };
            before_last = position.clone();
            position = after(&position, played);
            line.push(Node {
                id: 0,
                played,
                symbols: Vec::new(),
                before: std::mem::take(&mut waiting),
                after: Vec::new(),
                variations: Vec::new(),
            });
        }
    }
}

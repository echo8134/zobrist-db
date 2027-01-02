//! What the comments of these tests contain. The values that count as a time or an evaluation are
//! listed, so that the library decides nothing about them.

use std::{mem, slice};

use crate::model::EVALUATIONS;

/// The most bytes that the text of a comment has in UTF-8. A mark in front of it does not count.
pub const LIMIT: usize = 2_097_152;

const TIMES: [&str; 5] = ["1:02:03", "0:05:07", "1:30:00", "0:00:59.5", "10:00:00"];
const READ_EVALUATIONS: [&str; 4] = ["+0.35", "0.50,20", "#-3,12", "1"];

/// A command that a player does not see as text.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Evaluation,
    Clock,
    Elapsed,
    /// The entries, like `Ge4` for a square and `Re2e4` for an arrow.
    Shapes(Vec<String>),
}

impl Kind {
    pub fn is_shape(&self) -> bool {
        matches!(self, Self::Shapes(_))
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Evaluation => "eval",
            Self::Clock => "clk",
            Self::Elapsed => "emt",
            Self::Shapes(_) => "",
        }
    }
}

fn is_square(text: &str) -> bool {
    let squares = ('a'..='h').flat_map(|file| ('1'..='8').map(move |rank| format!("{file}{rank}")));
    squares.into_iter().any(|square| square == text)
}

fn kind(body: &str) -> Option<Kind> {
    let (name, value) = body.split_once(' ')?;
    let known = |values: &[&str]| values.contains(&value.trim());
    let evaluations = EVALUATIONS.map(|(_, text)| text);
    match name {
        "clk" if known(&TIMES) => Some(Kind::Clock),
        "emt" if known(&TIMES) => Some(Kind::Elapsed),
        "eval" if known(&evaluations) || known(&READ_EVALUATIONS) => Some(Kind::Evaluation),
        "csl" | "cal" => {
            let is_entry = |entry: &&str| {
                let squares = entry.strip_prefix(['G', 'R', 'Y', 'B']).unwrap_or("");
                let letters: Vec<String> = squares.chars().map(String::from).collect();
                match &letters
                    .chunks(2)
                    .map(<[String]>::concat)
                    .collect::<Vec<_>>()[..]
                {
                    [square] => name == "csl" && is_square(square),
                    [from, to] => name == "cal" && is_square(from) && is_square(to) && from != to,
                    _ => false,
                }
            };
            let entries: Vec<&str> = value.split(',').collect();
            let all = entries.iter().all(is_entry);
            all.then(|| Kind::Shapes(entries.into_iter().map(str::to_owned).collect()))
        }
        _ => None,
    }
}

/// Cuts a comment into its hidden commands and the text before, between and behind them.
fn pieces(comment: &str) -> Vec<(String, Option<Kind>)> {
    let mut pieces = vec![(String::new(), None)];
    let mut rest = comment;
    while let Some(letter) = rest.chars().next() {
        let command = rest.strip_prefix("[%").and_then(|body| {
            let body: String = body.chars().take_while(|c| !"[]".contains(*c)).collect();
            let whole = format!("[%{body}]");
            let kind = kind(&body)?;
            rest.starts_with(&whole).then_some((whole, kind))
        });
        if let Some((whole, kind)) = command {
            rest = &rest[whole.len()..];
            pieces.push((whole, Some(kind)));
            pieces.push((String::new(), None));
        } else {
            let behind = &rest[letter.len_utf8()..];
            let end = behind.find("[%").unwrap_or(behind.len()) + letter.len_utf8();
            if let Some((text, _)) = pieces.last_mut() {
                text.push_str(&rest[..end]);
            }
            rest = &rest[end..];
        }
    }
    pieces
}

/// The text of these comments when such commands are taken out.
pub fn without(comments: &[String], is_taken: impl Fn(&Kind) -> bool) -> String {
    let mut texts = Vec::new();
    for comment in comments {
        let mut text = String::new();
        for (piece, kind) in pieces(comment) {
            if kind.is_some_and(|kind| is_taken(&kind)) {
                texts.push(mem::take(&mut text));
            } else {
                text.push_str(&piece);
            }
        }
        texts.push(text);
    }
    let texts = texts.iter().map(|text| text.trim());
    let texts: Vec<&str> = texts.filter(|text| !text.is_empty()).collect();
    texts.join(" ")
}

/// Such commands in the order of the comments.
pub fn hidden(comments: &[String], is_wanted: impl Fn(&Kind) -> bool) -> Vec<String> {
    let pieces = comments.iter().flat_map(|comment| pieces(comment));
    let wanted = pieces.filter(|(_, kind)| kind.as_ref().is_some_and(&is_wanted));
    wanted.map(|(text, _)| text).collect()
}

/// The shapes of these comments, each once.
pub fn shapes(comments: &[String]) -> Vec<String> {
    let mut shapes = Vec::new();
    for (_, kind) in comments.iter().flat_map(|comment| pieces(comment)) {
        let Some(Kind::Shapes(entries)) = kind else {
            continue;
        };
        for entry in entries {
            if !shapes.contains(&entry) {
                shapes.push(entry);
            }
        }
    }
    shapes
}

/// The commands for these shapes, first the squares and then the arrows.
pub fn shape_commands(shapes: &[String]) -> Vec<String> {
    let mut commands = Vec::new();
    for (name, length) in [("csl", 3), ("cal", 5)] {
        let entries = shapes.iter().filter(|shape| shape.len() == length);
        let entries: Vec<&str> = entries.map(String::as_str).collect();
        if !entries.is_empty() {
            commands.push(format!("[%{name} {}]", entries.join(",")));
        }
    }
    commands
}

/// One comment with all parts, or none if they are empty.
pub fn joined(parts: &[String]) -> Vec<String> {
    let parts = parts.iter().filter(|part| !part.is_empty());
    let parts: Vec<&str> = parts.map(String::as_str).collect();
    if parts.is_empty() {
        Vec::new()
    } else {
        vec![parts.join(" ")]
    }
}

/// Takes out every such command, and the comments that had nothing else.
pub fn remove(comments: &mut Vec<String>, kind: &Kind) {
    let earlier = mem::take(comments);
    for comment in earlier {
        let rest = without(slice::from_ref(&comment), |other| other == kind);
        if comment.is_empty() || !rest.is_empty() {
            comments.push(rest);
        }
    }
}

/// Puts the value in the place of the first one of its kind, or in a new comment. If a comment gets
/// too long by it, the text before and behind the value become comments of their own.
pub fn replace_first(comments: &mut Vec<String>, kind: &Kind, value: &str) {
    let new = format!("[%{} {value}]", kind.name());
    for (slot, comment) in comments.iter_mut().enumerate() {
        let mut pieces = pieces(comment);
        let first = pieces
            .iter()
            .position(|(_, other)| other.as_ref() == Some(kind));
        if let Some(first) = first {
            let old = pieces[first].0.trim_end_matches(']').split_once(' ');
            if old.is_none_or(|(_, old)| old.trim() != value) {
                pieces[first].0 = new;
                let text = |pieces: &[(String, _)]| -> String {
                    pieces.iter().map(|(text, _)| text.as_str()).collect()
                };
                *comment = text(&pieces);
                if comment.len() > LIMIT {
                    let (before, rest) = pieces.split_at(first);
                    let parts = [text(before), text(&rest[..1]), text(&rest[1..])];
                    let parts = parts.map(|part| part.trim().to_owned()).into_iter();
                    comments.splice(slot..=slot, parts.filter(|part| !part.is_empty()));
                }
            }
            return;
        }
    }
    comments.push(new);
}

//! What has to hold for every text, and a count of what the texts held.

use std::collections::BTreeMap;
use std::io::{self, Read};

use zobrist_core::game::{Game, MainLine, Move, Steps};
use zobrist_core::pgn::{
    Entry, Problem, Reason, is_single_game, read_complete_games, read_games, read_single_game,
    write_game,
};
use zobrist_core::rules::{CastlingRules, ChessPosition};

/// How often each kind of case came up.
pub type Tally = BTreeMap<&'static str, usize>;

/// Every kind that has to come up, so that no check passes without a case for it.
pub const KINDS: [&str; 32] = [
    "a text without a game",
    "a text with several games",
    "text between games",
    "lines that start with %",
    "games that share their tags",
    "a game without a problem",
    "a game that lacks text without a problem",
    "a problem: illegal move",
    "a problem: ambiguous move",
    "a problem: unreadable move",
    "a problem: symbol without a move",
    "a problem: variation without a move",
    "a problem: FEN",
    "a problem: tag line",
    "a problem: open comment",
    "a tag that ends with a backslash",
    "a tag with a quote",
    "a tag that is not ASCII",
    "a game without moves",
    "a comment without moves",
    "a comment before a move",
    "a comment behind a move",
    "a comment that begins like a mark",
    "a symbol",
    "a variation",
    "a variation in a variation",
    "a passed turn",
    "a set-up position",
    "a start position of Chess960",
    "a text that is one complete game",
    "one game with skipped text",
    "a text of several complete games",
];

/// What does not hold for a text, and the details.
pub type Fault = (&'static str, String);

/// A source that hands out no more than so many bytes at once.
struct Slow<'text>(&'text [u8], usize);

impl Read for Slow<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.1.min(buffer.len());
        self.0.read(&mut buffer[..count])
    }
}

fn entries(source: impl Read) -> Vec<Entry> {
    let mut entries = Vec::new();
    read_games(source, |entry| entries.push(entry)).unwrap();
    entries
}

fn games(entries: &[Entry]) -> Vec<&Entry> {
    let is_game = |entry: &&Entry| matches!(entry, Entry::Game { .. });
    entries.iter().filter(is_game).collect()
}

fn lossy(text: &[u8]) -> String {
    format!("{:?}", String::from_utf8_lossy(text))
}

pub fn check(text: &[u8], tally: &mut Tally) -> Result<(), Fault> {
    let all = entries(text);
    for size in [1, 7] {
        let slow = entries(Slow(text, size));
        if slow != all {
            let details = format!("{size} bytes at once: {slow:?}\nall at once: {all:?}");
            return Err(("read differently in small chunks", details));
        }
    }
    check_ranges(text, &all)?;
    check_shared_tags(&all)?;
    let mut count = 0;
    for entry in &all {
        match entry {
            Entry::Game {
                number,
                game,
                problem,
                ..
            } => {
                count += 1;
                let problem_counts = |problem: &Problem| problem.game_number == count;
                if *number != count || !problem.as_ref().is_none_or(problem_counts) {
                    return Err(("numbers that do not count up", format!("{all:?}")));
                }
                check_written(game, problem.as_ref().map(|problem| &problem.reason))?;
            }
            Entry::StrayText { after_game, .. } => {
                if *after_game != count {
                    return Err(("text behind another game than counted", format!("{all:?}")));
                }
            }
        }
    }
    check_other_readers(text, &all, tally)?;
    note(&all, tally);
    Ok(())
}

/// No text may vanish between two entries.
fn check_ranges(text: &[u8], all: &[Entry]) -> Result<(), Fault> {
    let ranges = all.iter().map(|entry| match entry {
        Entry::Game { range, .. } => range.clone(),
        Entry::StrayText { range, .. } => Some(range.clone()),
    });
    let length = text.len() as u64;
    let mut from = 0;
    let mut is_known = true;
    for range in ranges.chain([Some(length..length)]) {
        let Some(range) = range else {
            is_known = false;
            continue;
        };
        let [start, end] = [range.start, range.end].map(|place| usize::try_from(place).unwrap());
        if from > start || start > end || end > text.len() {
            return Err(("ranges out of order", format!("{all:?}")));
        }
        if is_known && !is_blank(&text[from..start]) {
            let lost = lossy(&text[from..start]);
            return Err(("text outside of every entry", format!("{lost} in {all:?}")));
        }
        from = end;
        is_known = true;
    }
    Ok(())
}

/// A game has no range only where games share one tag section: a game with only tags whose first
/// tag name comes again, and the game that this name begins.
fn check_shared_tags(all: &[Entry]) -> Result<(), Fault> {
    let first_name = |game: &Game| game.tags().first().map(|tag| tag.name.clone());
    let gives_up_its_tags = |entry: Option<&Entry>| match entry {
        Some(Entry::Game {
            game, range: None, ..
        }) if matches!(game.main_line(), MainLine::Empty { comments } if comments.is_empty()) => {
            first_name(game)
        }
        _ => None,
    };
    for (index, entry) in all.iter().enumerate() {
        let Entry::Game {
            game, range: None, ..
        } = entry
        else {
            continue;
        };
        let name = first_name(game);
        let before = index.checked_sub(1).and_then(|before| all.get(before));
        let follows = name.is_some() && gives_up_its_tags(before) == name;
        let leads = name.is_some()
            && gives_up_its_tags(Some(entry)) == name
            && matches!(all.get(index + 1), Some(Entry::Game { game, range: None, .. })
                if first_name(game) == name);
        if !follows && !leads {
            let details = format!("game {index} of {all:?}");
            return Err(("a game without a range that shares no tags", details));
        }
    }
    Ok(())
}

/// The value of the first tag of the first game.
pub fn first_tag_value(text: &[u8]) -> Option<String> {
    entries(text).into_iter().find_map(|entry| match entry {
        Entry::Game { game, .. } => game.tags().first().map(|tag| tag.value.clone()),
        Entry::StrayText { .. } => None,
    })
}

/// Whether the text is only white space and byte order marks, as the reader sees them.
fn is_blank(mut text: &[u8]) -> bool {
    while let [b' ' | b'\t' | b'\r' | b'\n', rest @ ..] | [0xef, 0xbb, 0xbf, rest @ ..] = text {
        text = rest;
    }
    text.is_empty()
}

/// Every game that the reader makes from these short texts can be written, also one that it read
/// with a problem. That is kept here on purpose. It is no promise for every `Game`: `write_game`
/// may refuse tags that do not give the start position, and tags or comments that the reader
/// cannot keep.
fn check_written(game: &Game, before: Option<&Reason>) -> Result<(), Fault> {
    let mut written = Vec::new();
    if let Err(error) = write_game(game, &mut written) {
        let details = format!("{error}\n{game:?}");
        return Err(("read, but cannot be written", details));
    }
    let again = entries(&written[..]);
    let [
        Entry::Game {
            game: read,
            problem,
            left_out,
            ..
        },
    ] = &again[..]
    else {
        return Err(("written, but not read as one game", lossy(&written)));
    };
    if **read != *game {
        let details = format!("{}\nbefore: {game:?}\nafter:  {read:?}", lossy(&written));
        return Err(("another game after it is written and read", details));
    }
    // A FEN tag that gives no position stays in the game, and so does its problem. No other
    // problem is left, and none comes up that the first reading did not have.
    let has_fen = game.tags().iter().any(|tag| tag.name == "FEN");
    let stays =
        |problem: &Problem| before.is_some() && has_fen && problem.reason == Reason::InvalidFen;
    let is_gone = before == Some(&Reason::InvalidFen) && problem.is_none();
    if is_gone {
        let details = format!("{}\n{game:?}", lossy(&written));
        return Err(("the problem of an unreadable FEN tag is gone", details));
    }
    if !problem.as_ref().is_none_or(stays) || !left_out.is_empty() {
        let details = format!("{problem:?}, left out: {left_out}\n{}", lossy(&written));
        return Err(("written with a problem", details));
    }
    if problem.is_none()
        && !read_single_game(&written)
            .is_some_and(|read| read.game == *game && read.left_out.is_empty())
    {
        let details = lossy(&written);
        return Err(("written, but not one complete game", details));
    }
    let mut twice = Vec::new();
    write_game(read, &mut twice).unwrap();
    if twice != written {
        let details = format!("{}\n{}", lossy(&written), lossy(&twice));
        return Err(("written differently the second time", details));
    }
    Ok(())
}

/// The stricter readers can refuse a text, but not read another game in it. A text is a single
/// game exactly if the reader of complete games finds one game without a problem in it and
/// nothing else. These texts are too short for the limit of plies in a single game.
fn check_other_readers(text: &[u8], all: &[Entry], tally: &mut Tally) -> Result<(), Fault> {
    let listed = games(all);
    let mut complete = Vec::new();
    let is_complete = read_complete_games(text, |entry| complete.push(entry)).is_ok();
    let single = read_single_game(text);
    let is_one = is_complete && matches!(&complete[..], [Entry::Game { problem: None, .. }]);
    if single.is_some() != is_one || is_single_game(text) != is_one {
        let details = format!("single: {single:?}\ncomplete ({is_complete}): {complete:?}");
        return Err(("a single game for one strict reader only", details));
    }
    if let Some(single) = single {
        let is_listed = matches!(&listed[..],
            [Entry::Game { game, problem: None, .. }] if **game == single.game);
        if !matches!(&complete[..], [Entry::Game { left_out, .. }] if *left_out == single.left_out)
        {
            let details = format!("{single:?}\ncomplete: {complete:?}");
            return Err(("wrong report for a single game", details));
        }
        if !single.left_out.is_empty() {
            *tally.entry("one game with skipped text").or_default() += 1;
        }
        if !is_listed {
            let details = format!("{single:?}\nlist: {all:?}");
            return Err(("another game from the reader of a single game", details));
        }
        *tally.entry("a text that is one complete game").or_default() += 1;
    }
    if is_complete {
        if !agree(text, &complete, all) {
            let details = format!("{complete:?}\nlist: {all:?}");
            return Err(("other games from the reader of complete games", details));
        }
        if listed.len() > 1 {
            *tally.entry("a text of several complete games").or_default() += 1;
        }
    }
    Ok(())
}

/// Whether the reader of complete games finds what the reader of a file lists. Only one thing may
/// differ: a piece that begins with `[` in front of a game, such as a tag that is cut off. The
/// reader of a file can list it as text between games, so that it stays when the game is replaced.
/// The other one then has to report it with the game. With empty lines in its place, both agree on
/// everything.
fn agree(text: &[u8], complete: &[Entry], all: &[Entry]) -> bool {
    let (found, listed) = (games(complete), games(all));
    let mut without_pieces = text.to_vec();
    let mut fragments = Vec::new();
    for entry in all {
        if let Entry::StrayText {
            after_game,
            range,
            escaped: false,
        } = entry
        {
            let start_byte = range.start;
            let range = usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap();
            if text[range.clone()].starts_with(b"[") {
                // A byte order mark in front of it belongs to it.
                let before = &text[..range.start];
                let start = before.strip_suffix(b"\xef\xbb\xbf").unwrap_or(before).len();
                without_pieces[start..range.end].fill(b'\n');
                fragments.push((*after_game, start_byte));
            }
        }
    }
    if fragments.is_empty() {
        return found == listed;
    }
    let mut again = Vec::new();
    let is_complete = read_complete_games(&without_pieces[..], |entry| again.push(entry)).is_ok();
    let mut expected: Vec<_> = listed.iter().map(|entry| (*entry).clone()).collect();
    for (expected, found) in expected.iter_mut().zip(&found) {
        if let (
            Entry::Game {
                range, left_out, ..
            },
            Entry::Game {
                number,
                left_out: reported,
                ..
            },
        ) = (expected, *found)
            && let Some((_, start)) = fragments.iter().find(|(after, _)| after + 1 == *number)
        {
            // It names the piece first, and the other reader does not.
            if reported == left_out || !reported.to_string().starts_with("skipped text \"[") {
                return false;
            }
            left_out.clone_from(reported);
            if let Some(range) = range {
                range.start = *start;
            }
        }
    }
    is_complete && games(&again) == listed && found.into_iter().eq(&expected)
}

fn note(all: &[Entry], tally: &mut Tally) {
    let mut seen = |kind: &'static str, is_seen: bool| {
        if is_seen {
            *tally.entry(kind).or_default() += 1;
        }
    };
    let count = games(all).len();
    seen("a text without a game", count == 0);
    seen("a text with several games", count > 1);
    for entry in all {
        let (game, problem, range, left_out) = match entry {
            Entry::StrayText { escaped, .. } => {
                seen("text between games", !escaped);
                seen("lines that start with %", *escaped);
                continue;
            }
            Entry::Game {
                game,
                problem,
                range,
                left_out,
                ..
            } => (game, problem, range, left_out),
        };
        seen("games that share their tags", range.is_none());
        let Some(problem) = problem else {
            seen("a game without a problem", true);
            let lacks_text = !left_out.is_empty();
            seen("a game that lacks text without a problem", lacks_text);
            note_content(game, &mut seen);
            continue;
        };
        let reason = match &problem.reason {
            Reason::IllegalMove(_) => "a problem: illegal move",
            Reason::AmbiguousMove(_) => "a problem: ambiguous move",
            Reason::UnreadableMove(_) => "a problem: unreadable move",
            Reason::AnnotationWithoutMove(_) => "a problem: symbol without a move",
            Reason::VariationWithoutMove => "a problem: variation without a move",
            Reason::InvalidFen => "a problem: FEN",
            Reason::UnreadableTagLine => "a problem: tag line",
            Reason::UnclosedComment => "a problem: open comment",
            Reason::VariationTooDeep
            | Reason::CommentTooLong
            | Reason::GameTooLong
            | Reason::SkippedText(_) => "a problem: not expected in a short text",
        };
        seen(reason, true);
    }
}

fn note_content(game: &Game, seen: &mut impl FnMut(&'static str, bool)) {
    for tag in game.tags() {
        seen(
            "a tag that ends with a backslash",
            tag.value.ends_with('\\'),
        );
        seen("a tag with a quote", tag.value.contains('"'));
        seen("a tag that is not ASCII", !tag.value.is_ascii());
    }
    if let MainLine::Empty { comments } = game.main_line() {
        seen("a game without moves", comments.is_empty());
        seen("a comment without moves", !comments.is_empty());
    }
    let start = game.start_position();
    seen("a set-up position", *start != ChessPosition::default());
    let is_chess960 = start.castling_rules() == CastlingRules::Chess960;
    seen("a start position of Chess960", is_chess960);
    note_line(game.steps(), 0, seen);
}

fn note_line(line: Steps<'_>, depth: usize, seen: &mut impl FnMut(&'static str, bool)) {
    seen("a variation", depth == 1);
    seen("a variation in a variation", depth == 2);
    for step in line {
        let node = step.node();
        let [before, behind] = [node.comments_before(), node.comments_after()];
        seen("a comment before a move", !before.is_empty());
        seen("a comment behind a move", !behind.is_empty());
        let is_marked = |comment: &String| comment.starts_with("[%zobrist ");
        let begins_like_a_mark = before.iter().chain(behind).any(is_marked);
        seen("a comment that begins like a mark", begins_like_a_mark);
        seen("a symbol", !node.annotation_symbols().is_empty());
        seen("a passed turn", node.played() == Move::Null);
        for variation in step.variations() {
            note_line(variation, depth + 1, seen);
        }
    }
}

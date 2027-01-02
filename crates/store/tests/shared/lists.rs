//! Game lists and name lists as a slow and simple search of all rows gives them. Only the types
//! of the questions and answers come from the library.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use zobrist_store::{
    Condition, GameColumn, GameQuery, Name, NameColumn, NameKind, NameQuery, NameRow, PgnGameRow,
    RatedPlayers,
};

use crate::rows::year;

/// Letters and what a player can type for each of them. All others stand for themselves, but for
/// the capital letters of ASCII.
pub const PLAIN: [(&str, &str); 37] = [
    ("àáâãäåāăąǎạÀÁÂÃÄÅĀĂĄǍẠ\u{212b}", "a"),
    ("æÆ", "ae"),
    ("ɓƁ", "b"),
    ("çćčÇĆČ", "c"),
    ("ďđðɖɗĎĐÐƉƊ", "d"),
    ("èéêëēęěəɛễÈÉÊËĒĘĚƏƐỄ", "e"),
    ("ğǥɣĞǤƔ", "g"),
    ("ħĦ", "h"),
    ("ìíîïıÌÍÎÏİ", "i"),
    ("ķƙĶƘ\u{212a}", "k"),
    ("łľŁĽ", "l"),
    ("ñńňŋÑŃŇŊ", "n"),
    ("òóôõöøőɔÒÓÔÕÖØŐƆ", "o"),
    ("œŒ", "oe"),
    ("řŘ", "r"),
    ("śşšșŚŞŠȘ", "s"),
    ("ßẞ", "ss"),
    ("ťŧțŤŦȚ", "t"),
    ("þÞ", "th"),
    ("ùúûüūůűÙÚÛÜŪŮŰ", "u"),
    ("ýÿƴÝŸƳ", "y"),
    ("źżžŹŻŽ", "z"),
    ("άΆΑ", "α"),
    ("ςΣ", "σ"),
    ("А", "а"),
    ("Я", "я"),
    ("йИЙ", "и"),
    ("ёЁЕ", "е"),
    ("Ｋ", "ｋ"),
    ("が", "か"),
    ("ガ", "カ"),
    ("\u{f900}", "\u{8c48}"),
    ("𐐀", "𐐨"),
    ("𞤀", "𞤢"),
    // Marks on the letter before them, of two, three and four bytes.
    ("\u{301}\u{303}\u{308}\u{5b8}\u{64f}", ""),
    ("\u{20dd}", ""),
    ("\u{1d167}", ""),
];

/// Signs beyond ASCII that stand between words like a space.
const SIGNS: &str = "\u{2003}🙂𝄞𝄟\u{fffd}\u{10ffff}";

/// How a text is compared with what a player types.
fn plain(text: &str) -> String {
    let mut plain = String::new();
    for letter in text.chars() {
        match PLAIN.iter().find(|(letters, _)| letters.contains(letter)) {
            Some((_, typed)) => plain.push_str(typed),
            None => plain.push(letter.to_ascii_lowercase()),
        }
    }
    plain
}

/// Whether the name holds the typed text. A player is also found if each typed word begins a word
/// of the name that no other one begins.
fn is_found(kind: NameKind, typed: &str, name: &str) -> bool {
    let (typed, name) = (plain(typed), plain(name));
    let is_between = |letter: char| {
        letter.is_ascii() && !letter.is_ascii_alphanumeric() || SIGNS.contains(letter)
    };
    let words = |text: &str| -> Vec<String> {
        let words = text.split(is_between).filter(|word| !word.is_empty());
        words.map(str::to_owned).collect()
    };
    let typed_words = words(&typed);
    name.contains(&typed)
        || kind == NameKind::Player
            && !typed_words.is_empty()
            && begin_words(&typed_words, &words(&name))
}

fn begin_words(typed: &[String], words: &[String]) -> bool {
    let Some((first, others)) = typed.split_first() else {
        return true;
    };
    (0..words.len()).any(|place| {
        let mut left = words.to_vec();
        left.remove(place).starts_with(first) && begin_words(others, &left)
    })
}

fn has_name(kind: NameKind, wanted: &Name, name: &str) -> bool {
    match wanted {
        Name::Whole(wanted) => wanted == name,
        Name::Part(typed) => is_found(kind, typed, name),
    }
}

/// The digits of a text as a number, without the spaces around them.
fn rating(text: Option<&String>) -> Option<u16> {
    let mut number = 0_u32;
    for digit in text?.trim().chars() {
        number = (number * 10 + digit.to_digit(10)?).min(100_000);
    }
    u16::try_from(number).ok().filter(|rating| *rating > 0)
}

/// The number of an opening code between A00 and E99.
fn code(text: Option<&String>) -> Option<u16> {
    let letters: Vec<char> = text?.trim().chars().take(3).collect();
    let [letter, tens, ones] = letters[..] else {
        return None;
    };
    let hundreds = "ABCDE".find(letter.to_ascii_uppercase())?;
    let number = hundreds * 100 + (tens.to_digit(10)? * 10 + ones.to_digit(10)?) as usize;
    u16::try_from(number).ok()
}

/// Whether the row meets the condition. What only the moves of a game tell has to be checked
/// before.
fn admits(row: &PgnGameRow, condition: &Condition) -> bool {
    let has = |name: &Name, text: &str| has_name(NameKind::Player, name, text);
    let (white, black) = (row.white.as_str(), row.black.as_str());
    match condition {
        Condition::Player(name) => has(name, white) || has(name, black),
        Condition::Pair(one, other) => {
            let sides = [(white, black), (black, white)];
            sides.iter().any(|(a, b)| has(one, a) && has(other, b))
        }
        Condition::White(name) => has(name, white),
        Condition::Black(name) => has(name, black),
        Condition::Event(name) => has_name(NameKind::Event, name, &row.event),
        Condition::Years(years) => year(&row.date).is_some_and(|year| years.contains(&year)),
        Condition::Results(results) => results.is_empty() || results.contains(&row.result),
        Condition::Ratings(players, range) => {
            let ratings = [&row.white_elo, &row.black_elo].map(|elo| rating(elo.as_ref()));
            let fits = ratings.map(|rating| rating.is_some_and(|rating| range.contains(&rating)));
            match (players, ratings) {
                (RatedPlayers::Both, _) => fits == [true, true],
                (RatedPlayers::One, _) => fits != [false, false],
                (RatedPlayers::Average, [Some(white), Some(black)]) => {
                    let [both, first, last] = [
                        u32::from(white) + u32::from(black),
                        2 * u32::from(*range.start()),
                        // Half a point above the range still counts.
                        2 * u32::from(*range.end()) + 1,
                    ];
                    first <= both && both <= last
                }
                (RatedPlayers::Average, _) => false,
            }
        }
        Condition::Codes(codes) => code(row.eco.as_ref()).is_some_and(|code| codes.contains(&code)),
        Condition::Annotations(_) | Condition::Material(_) | Condition::Placement(_) => true,
    }
}

/// All rows of a list. The given ones are in their original order, and equal ones keep it.
pub fn list(rows: &[PgnGameRow], query: &GameQuery) -> Vec<PgnGameRow> {
    let mut list = matching(rows, &query.conditions);
    sort(&mut list, query.sort, query.descending);
    list
}

/// The rows that meet all conditions.
pub fn matching(rows: &[PgnGameRow], conditions: &[Condition]) -> Vec<PgnGameRow> {
    let meets = |row: &&PgnGameRow| conditions.iter().all(|condition| admits(row, condition));
    rows.iter().filter(meets).cloned().collect()
}

fn sort(rows: &mut [PgnGameRow], column: GameColumn, descending: bool) {
    let texts = |row: &PgnGameRow| match column {
        GameColumn::Number => Vec::new(),
        GameColumn::Players => vec![letters(&row.white), letters(&row.black)],
        GameColumn::White => vec![letters(&row.white)],
        GameColumn::Black => vec![letters(&row.black)],
        GameColumn::Result => vec![letters(&row.result)],
        GameColumn::Date => vec![letters(&row.date)],
        GameColumn::Event => vec![letters(&row.event)],
    };
    if descending {
        if column == GameColumn::Number {
            rows.reverse();
        }
        // The sort is stable, and so is the one behind a reversed comparison.
        rows.sort_by_cached_key(|row| std::cmp::Reverse(texts(row)));
    } else {
        rows.sort_by_cached_key(texts);
    }
}

/// The order of texts is that of their letters in Unicode.
fn letters(text: &str) -> Vec<char> {
    text.chars().collect()
}

/// A hundred rows make a page. Without a page all are wanted.
pub fn on_page<T>(rows: &[T], page: Option<NonZeroUsize>) -> &[T] {
    page.map_or(rows, |page| {
        rows.chunks(100).nth(page.get() - 1).unwrap_or_default()
    })
}

/// All names that the query finds in these games and what their games add up to.
pub fn names(rows: &[PgnGameRow], query: &NameQuery) -> Vec<NameRow> {
    let mut games: BTreeMap<&str, Vec<&PgnGameRow>> = BTreeMap::new();
    for row in rows {
        let (one, other) = match query.kind {
            NameKind::Player => (&row.white, Some(&row.black)),
            NameKind::Event => (&row.event, None),
        };
        for name in [Some(one), other.filter(|other| *other != one)] {
            if let Some(name) = name.filter(|name| !["", "?"].contains(&name.trim())) {
                games.entry(name).or_default().push(row);
            }
        }
    }
    let found = games.into_iter();
    let found = found.filter(|(name, _)| is_found(query.kind, &query.find, name));
    let mut names: Vec<_> = found
        .map(|(name, games)| name_row(query.kind, name, &games))
        .collect();
    names.sort_by(|a, b| {
        by_column(query, a, b).then_with(|| letters(&a.name).cmp(&letters(&b.name)))
    });
    names
}

fn name_row(kind: NameKind, name: &str, games: &[&PgnGameRow]) -> NameRow {
    let mut ratings = Vec::new();
    let mut points = Vec::new();
    for game in games {
        let (white, black) = (
            rating(game.white_elo.as_ref()),
            rating(game.black_elo.as_ref()),
        );
        let of_white = match game.result.as_str() {
            "1-0" => Some(2),
            "1/2-1/2" => Some(1),
            "0-1" => Some(0),
            _ => None,
        };
        if kind == NameKind::Event {
            ratings.extend([white, black]);
            points.push(of_white);
            continue;
        }
        if game.white == name {
            ratings.push(white);
            points.push(of_white);
        }
        if game.black == name {
            ratings.push(black);
            points.push(of_white.map(|points| 2 - points));
        }
    }
    let points: Vec<usize> = points.into_iter().flatten().collect();
    let ratings: Vec<u16> = ratings.into_iter().flatten().collect();
    let years = games.iter().filter_map(|game| year(&game.date));
    let years: Vec<u16> = years.filter(|year| *year > 0).collect();
    let average = || {
        let sum: usize = ratings.iter().map(|rating| usize::from(*rating)).sum();
        // Half a point counts as a whole one.
        let rounded = (2 * sum + ratings.len()).checked_div(2 * ratings.len())?;
        u16::try_from(rounded).ok()
    };
    NameRow {
        name: name.to_owned(),
        games: games.len(),
        half_points: points.iter().sum(),
        finished: points.len(),
        elo: match kind {
            NameKind::Player => ratings.iter().copied().max(),
            NameKind::Event => average(),
        },
        years: years.iter().copied().min().zip(years.iter().copied().max()),
    }
}

/// Names without a value come last in both directions.
fn by_column(query: &NameQuery, left: &NameRow, right: &NameRow) -> Ordering {
    let value = |row: &NameRow| match query.sort {
        NameColumn::Name => Some((letters(&row.name), 0)),
        NameColumn::Games => Some((Vec::new(), row.games)),
        // A share with so many digits is another one for any two results of these tests.
        NameColumn::Score => {
            let share = (row.half_points * 1_000_000_000).checked_div(row.finished);
            share.map(|share| (Vec::new(), share))
        }
        NameColumn::Elo => row.elo.map(|elo| (Vec::new(), usize::from(elo))),
        NameColumn::Years => {
            let years = row.years;
            years.map(|(first, last)| (Vec::new(), usize::from(last) * 10_000 + usize::from(first)))
        }
    };
    match (value(left), value(right)) {
        (Some(left), Some(right)) if query.descending => right.cmp(&left),
        (Some(left), Some(right)) => left.cmp(&right),
        (left, right) => right.is_some().cmp(&left.is_some()),
    }
}

//! What a list shows of a game, worked out from its tags without the library.

use zobrist_core::game::{Game, Outcome};
use zobrist_store::PgnGameRow;

/// The rows of a collection or a file with these games.
pub fn of(games: &[Game]) -> Vec<PgnGameRow> {
    let games = (1..).zip(games);
    games.map(|(number, game)| row(number, game)).collect()
}

pub fn row(number: u64, game: &Game) -> PgnGameRow {
    let tag = |name: &str| {
        let mut tags = game.tags().iter().filter(|tag| tag.name == name);
        tags.next().map(|tag| tag.value.as_str())
    };
    let named = |name| shown(tag(name).unwrap_or("?"));
    let mut dates = [tag("Date"), tag("UTCDate")].into_iter().flatten();
    let date = dates.find(|date| year(date).is_some());
    let date = date.or(tag("Date")).unwrap_or("?");
    let result = match game.result() {
        Outcome::WhiteWin => "1-0",
        Outcome::BlackWin => "0-1",
        Outcome::Draw => "1/2-1/2",
        Outcome::Unknown => "*",
    };
    PgnGameRow {
        number,
        white: named("White"),
        black: named("Black"),
        result: result.to_owned(),
        date: shown(date),
        event: named("Event"),
        eco: tag("ECO").map(shown),
        white_elo: tag("WhiteElo").map(shown),
        black_elo: tag("BlackElo").map(shown),
    }
}

/// As many whole letters as fit into a kibibyte, on one line.
fn shown(value: &str) -> String {
    let mut shown = String::new();
    let mut bytes = 0;
    let mut before = ' ';
    for letter in value.chars() {
        bytes += letter.len_utf8();
        if bytes > 1024 {
            break;
        }
        match letter {
            '\n' if before == '\r' => {}
            '\r' | '\n' | '\t' => shown.push(' '),
            _ => shown.push(letter),
        }
        before = letter;
    }
    shown
}

/// The year of a date that begins with four digits and nothing else before a dot or a dash.
pub fn year(date: &str) -> Option<u16> {
    let letters: Vec<char> = date.chars().collect();
    let (digits, rest) = letters.split_at_checked(4)?;
    let ends = matches!(rest, [] | ['.' | '-', ..]);
    let mut year = 0;
    for digit in digits {
        year = year * 10 + digit.to_digit(10)?;
    }
    u16::try_from(year).ok().filter(|_| ends)
}

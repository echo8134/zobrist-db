//! Every answer is derived only from the source games. Compare complete
//! positions, not library keys. An occurrence at the end still adds a row.
use super::{Cursor, Game, Token, fen, tag};
use shakmaty::{Chess, Color, Position, Square, san::SanPlus};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufWriter, Write};

#[derive(Default)]
struct Answer {
    rows: Vec<usize>,
    moves: BTreeMap<String, [usize; 4]>,
}

impl Answer {
    fn record(&mut self, n: usize, san: Option<String>, result: &str) {
        if self.rows.last() == Some(&n) {
            return;
        }
        self.rows.push(n);
        if let Some(san) = san {
            let counts = self.moves.entry(san).or_default();
            counts[0] += 1;
            match result {
                "1-0" => counts[1] += 1,
                "1/2-1/2" => counts[2] += 1,
                "0-1" => counts[3] += 1,
                "*" => (),
                _ => panic!("unexpected result {result}"),
            }
        }
    }

    fn emit(&self, out: &mut impl Write, question: &str) {
        let mut moves: Vec<_> = self.moves.iter().collect();
        moves.sort_by_key(|(_, counts)| std::cmp::Reverse(counts[0]));
        writeln!(
            out,
            "{question}\t{} {:?} {moves:?}",
            self.rows.len(),
            self.rows
        )
        .unwrap();
    }
}

fn filters(game: &Game, material: bool, placement: bool) -> [(&'static str, bool); 12] {
    let get = |k| tag(&game.tags, k);
    let year = ["Date", "UTCDate"].into_iter().find_map(|k| {
        let y = get(k).split(['-', '.']).next()?;
        (y.len() == 4).then(|| y.parse::<u16>().ok()).flatten()
    });
    let rating = |k| {
        get(k)
            .trim()
            .parse::<u16>()
            .is_ok_and(|r| (2000..=2400).contains(&r))
    };
    let eco = get("ECO").trim().to_ascii_uppercase();
    let code = eco.get(..3).is_some_and(|s| {
        ("B90"..="D02").contains(&s) && s.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    });
    let player = get("White") == "Ada" || get("Black") == "Ada";
    let years = year.is_some_and(|y| (2014..=2024).contains(&y));
    let clue = game
        .tokens
        .iter()
        .any(|t| matches!(t, Token::Note(s) if s.to_lowercase().contains("clue")));
    [
        ("player", player),
        ("year", years),
        ("rating", rating("WhiteElo") && rating("BlackElo")),
        ("one", rating("WhiteElo") || rating("BlackElo")),
        ("result", game.result == "1-0"),
        ("eco", code),
        ("material", material),
        ("placement", placement),
        ("note", clue),
        ("variation", game.tokens.contains(&Token::Begin)),
        ("symbol", game.tokens.contains(&Token::Symbol(6))),
        ("combined", player && years && clue),
    ]
}

fn line(game: &Game, mut visit: impl FnMut(&Chess, Option<Option<shakmaty::Move>>, usize)) {
    let mut line = Cursor::new(game.initial.clone());
    let mut depth = 0;
    let mut ply = 0;
    for t in &game.tokens {
        match t {
            Token::Begin => depth += 1,
            Token::End => depth -= 1,
            Token::Play(m) if depth == 0 => {
                visit(&line.pos, Some(*m), ply);
                line.play(*m);
                ply += 1;
            }
            _ => (),
        }
    }
    visit(&line.pos, None, ply);
}

pub fn plan(games: &[Game], path: &str) -> String {
    let mut targets = HashMap::<Chess, Answer>::new();
    // All the synthetic main lines and a deterministic sample throughout the PGN.
    for (i, game) in games.iter().enumerate() {
        let cases = matches!(tag(&games[0].tags, "Event"), "Paths" | "Replacement");
        let all = i < 15 || (cases && i < 25) || i + 1 == games.len();
        if all || i % (games.len() / 24).max(1) == 0 {
            line(game, |pos, next, ply| {
                if all || ply == 0 || ply == 12 || next.is_none() {
                    targets.entry(pos.clone()).or_default();
                }
            });
        }
    }
    // A guaranteed miss for the supplied games.
    targets
        .entry(super::start("7k/8/8/8/8/8/3K4/8 b - - 0 1", false))
        .or_default();
    let mut conditions = BTreeMap::<_, Answer>::new();
    for (i, game) in games.iter().enumerate() {
        let mut material = false;
        let mut placement = false;
        line(game, |pos, next, _| {
            let board = pos.board();
            material |= (board.queens() & board.white()).is_empty();
            placement |= board.piece_at(Square::E4) == Some(Color::White.pawn())
                && board.piece_at(Square::C5) == Some(Color::Black.pawn());
            if let Some(answer) = targets.get_mut(pos) {
                let san = next.map(|m| {
                    m.map_or_else(
                        || "--".into(),
                        |m| SanPlus::from_move(pos.clone(), m).to_string(),
                    )
                });
                answer.record(i + 1, san, &game.result);
            }
        });
        for (name, yes) in filters(game, material, placement) {
            let answer = conditions.entry(name).or_default();
            if yes {
                answer.rows.push(i + 1);
            }
        }
    }
    let mut out = BufWriter::new(File::create(path).unwrap());
    for (name, answer) in &conditions {
        answer.emit(&mut out, name);
    }
    let mut ordered: Vec<_> = targets.iter().collect();
    ordered.sort_by_key(|(pos, _)| fen(pos));
    for (pos, answer) in ordered {
        let mode = if pos.castles().mode().is_chess960() {
            "960"
        } else {
            "std"
        };
        answer.emit(&mut out, &format!("{mode} {}", fen(pos)));
    }
    out.flush().unwrap();
    format!("{} {}", targets.len(), conditions.len())
}

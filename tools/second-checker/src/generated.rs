//! Generate legal branches and replay synthetic PGN for the question and upgrade checks.
use super::{Cursor, Game, Token, disk};
use shakmaty::{Chess, EnPassantMode, Position, fen::Fen, san::SanPlus, uci::UciMove};
use std::io::{self, Read};

/// The caller supplies the random bytes so one seed repeats the whole run.
fn branch(mut pos: Chess, depth: usize, dice: &mut impl Iterator<Item = u8>, first: usize) {
    let len = 4 + usize::from(dice.next().unwrap() % 5);
    let fork = usize::from(dice.next().unwrap()) % (len - 1);
    let mut adjacent = false;
    for ply in 0..len {
        let mut moves = pos.legal_moves();
        if moves.is_empty() {
            break;
        }
        let index = if ply == 0 {
            first
        } else {
            usize::from(dice.next().unwrap()) % moves.len()
        };
        let mv = moves.remove(index);
        let san = SanPlus::from_move(pos.clone(), mv);
        let marker = if adjacent { "[%zobrist before] " } else { "" };
        let number = dice.next().unwrap();
        print!("{{{marker}line {depth} ply {ply} [%csl Ge4]}} {san} ${number} $1 ");
        print!("{{after {number} [%cal Ge2e4]}} {{[%eval 0.25]}} ");
        adjacent = true;
        if depth < 2 && ply == fork {
            let count = moves.len().min(2 + usize::from(dice.next().unwrap() % 2));
            let mut used = vec![index];
            for _ in 0..count {
                let mut other = usize::from(dice.next().unwrap()) % (moves.len() + 1);
                while used.contains(&other) {
                    other = (other + 1) % (moves.len() + 1);
                }
                used.push(other);
                print!("(");
                branch(pos.clone(), depth + 1, dice, other);
                print!(") ");
                adjacent = false;
            }
        }
        pos.play_unchecked(mv);
    }
}

pub fn trees(n: usize) {
    let mut dice = io::stdin().lock().bytes().map(Result::unwrap);
    for _ in 0..n {
        let first = usize::from(dice.next().unwrap() % 20);
        branch(Chess::default(), 0, &mut dice, first);
        println!();
    }
}

/// Emit one tab-delimited record per token. Only the controlled generator alphabet
/// is supported. Preserve both the old square pair and the v4+ move ordinal.
pub fn facts(games: &[Game]) {
    for game in games {
        for (key, value) in &game.tags {
            println!("tag\t{key}\t{value}");
        }
        let mut line = Cursor::new(game.initial.clone());
        let mut parents = Vec::new();
        let key = |p: &Chess| Fen::from_position(p, EnPassantMode::Legal);
        for token in &game.tokens {
            match token {
                Token::Begin => {
                    let child = line.branch();
                    parents.push(line);
                    line = child;
                    println!("(");
                }
                Token::End => {
                    line = parents.pop().unwrap();
                    println!(")");
                }
                Token::Note(s) => println!("note\t{s}"),
                Token::Symbol(n) => println!("nag\t{n}"),
                Token::Play(mv) => {
                    let choices = disk::choices(&line.pos);
                    let (word, code, san) = if let Some(mv) = mv {
                        let uci = UciMove::from_chess960(*mv);
                        let UciMove::Normal {
                            from,
                            to,
                            promotion,
                        } = uci
                        else {
                            unreachable!()
                        };
                        let word = u16::from(from)
                            + 64 * u16::from(to)
                            + 4096 * promotion.map_or(0, u16::from);
                        let code = choices.iter().position(|choice| *choice == uci).unwrap();
                        let san = SanPlus::from_move(line.pos.clone(), *mv).to_string();
                        (word, code, san)
                    } else {
                        (
                            65535,
                            if choices.len() > 255 { 510 } else { 255 },
                            "--".into(),
                        )
                    };
                    println!("move\t{word}\t{code}\t{}\t{san}", key(&line.pos));
                    line.play(*mv);
                }
            }
        }
        println!("end\t{}\t{}", key(&line.pos), game.result);
    }
}

//! Version 6, from the format tables in store/src/lib.rs and the move ordering
//! in the module documentation of move_codes.rs. No Store or Core calls.
use super::{Cursor, Game, Token, start};
use crc32fast::hash;
use shakmaty::{Chess, Move, Position, Rank, Role, uci::UciMove};
use std::fmt::Write;

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        head
    }

    fn byte(&mut self) -> u8 {
        self.take(1)[0]
    }
    fn word(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }
    fn wide(&mut self) -> usize {
        u64::from_le_bytes(self.take(8).try_into().unwrap())
            .try_into()
            .unwrap()
    }

    fn number(&mut self) -> usize {
        let mut n = 0;
        for shift in (0..usize::BITS).step_by(7) {
            let b = self.byte();
            let digit = usize::from(b & 127);
            assert!(digit <= usize::MAX >> shift);
            n |= digit << shift;
            if b < 128 {
                assert!(shift == 0 || digit != 0, "overlong number");
                return n;
            }
        }
        panic!("unterminated number")
    }

    fn string(&mut self) -> String {
        let n = self.number();
        str::from_utf8(self.take(n)).unwrap().to_string()
    }

    fn strings(&mut self) -> Vec<String> {
        let mut out = vec![];
        while !self.0.is_empty() {
            out.push(self.string());
        }
        out
    }

    // Count pseudo-legal destinations in square order. King safety is tested
    // only after decoding the ordinal, when UCI resolves it to a legal move.
    fn play(&mut self, line: &mut Cursor) -> Option<Move> {
        let board = line.pos.board();
        let side = line.pos.turn();
        let own = board.by_color(side);
        let mut code = usize::from(self.byte());
        let mut choices = Vec::new();
        for from in own {
            let role = board.role_at(from).unwrap();
            let mut targets = board.attacks_from(from) & !own;
            if role == Role::King {
                targets |= line.pos.castles().castling_rights() & own;
            } else if role == Role::Pawn {
                let mut captures = board.by_color(!side);
                if let Some(ep) = line.pos.maybe_ep_square() {
                    captures.add(ep);
                }
                targets &= captures;
                let step = side.fold_wb(8, -8);
                let one = from.offset(step).unwrap();
                if board.piece_at(one).is_none() {
                    targets.add(one);
                    if side.relative_rank(from.rank()) == Rank::Second {
                        let two = one.offset(step).unwrap();
                        if board.piece_at(two).is_none() {
                            targets.add(two);
                        }
                    }
                }
            }
            for to in targets {
                if role == Role::Pawn && side.relative_rank(to.rank()) == Rank::Eighth {
                    for promotion in [Role::Knight, Role::Bishop, Role::Rook, Role::Queen] {
                        choices.push(UciMove::Normal {
                            from,
                            to,
                            promotion: Some(promotion),
                        });
                    }
                } else {
                    choices.push(UciMove::Normal {
                        from,
                        to,
                        promotion: None,
                    });
                }
            }
        }
        if code == 255 {
            let extra = if choices.len() > 255 {
                self.byte()
            } else {
                255
            };
            if extra == 255 {
                line.play(None);
                return None;
            }
            code += usize::from(extra);
        }
        let mv = choices[code].to_move(&line.pos).unwrap();
        line.play(Some(mv));
        Some(mv)
    }
}

fn moves(
    initial: &Chess,
    mut main: Bytes<'_>,
    notes: &mut Bytes<'_>,
    annotated: bool,
) -> Vec<Token> {
    let mut line = Cursor::new(initial.clone());
    let mut parents = Vec::new();
    let mut tokens = Vec::new();
    if annotated {
        loop {
            let op = notes.byte();
            tokens.push(match op {
                0 => break,
                1 => {
                    assert!(parents.is_empty());
                    Token::Play(main.play(&mut line))
                }
                2 | 7 => {
                    assert!(!parents.is_empty());
                    let before = notes.0.len();
                    let mv = notes.play(&mut line);
                    assert_eq!(before - notes.0.len(), if op == 7 { 2 } else { 1 });
                    Token::Play(mv)
                }
                3 => {
                    let child = line.branch();
                    parents.push(line);
                    line = child;
                    Token::Begin
                }
                4 => {
                    assert!(line.before.is_some());
                    line = parents.pop().unwrap();
                    Token::End
                }
                5 => Token::Note(notes.string()),
                6 => {
                    assert!(line.before.is_some());
                    Token::Symbol(notes.byte())
                }
                _ => panic!("unexpected instruction {op}"),
            });
        }
        assert!(
            parents.is_empty() && main.0.is_empty(),
            "incomplete annotated game"
        );
    } else {
        while !main.0.is_empty() {
            tokens.push(Token::Play(main.play(&mut line)));
        }
    }
    tokens
}

fn segment(file: &[u8], state: &mut Bytes<'_>, parts: &mut [Vec<u8>; 5]) -> usize {
    const BLOCK: usize = 16384;
    let offset = state.wide();
    assert!(offset >= 28);
    let count = state.wide();
    let lengths: [usize; 5] = std::array::from_fn(|_| state.wide());
    let length: usize = lengths.iter().sum();
    let blocks = length.div_ceil(BLOCK);
    let packed = state.wide();
    let mut bytes = Bytes(&file[offset..]);
    let data = bytes.take(packed);
    let table = bytes.take(blocks * 8);
    assert_eq!(hash(table), state.word(), "block directory CRC");
    let (ends, crcs) = table.split_at(blocks * 4);
    let mut ends = Bytes(ends);
    let mut crcs = Bytes(crcs);
    let mut raw = Vec::new();
    let mut at = 0;
    for _ in 0..blocks {
        let end = ends.word() as usize;
        let block = &data[at..end];
        assert_eq!(
            hash(block),
            crcs.word(),
            "packed block CRC at {}",
            offset + at
        );
        let expected = BLOCK.min(length - raw.len());
        let (kind, body) = block.split_first().unwrap();
        match kind {
            0 => raw.extend_from_slice(body),
            1 => {
                assert_eq!(
                    zstd::zstd_safe::get_frame_content_size(body).unwrap(),
                    Some(expected as u64)
                );
                raw.extend(zstd::bulk::decompress(body, expected).unwrap());
            }
            _ => panic!("unknown packing {kind}"),
        }
        at = end;
    }
    assert_eq!(at, packed);
    assert_eq!(raw.len(), length);
    let mut raw = Bytes(&raw);
    for (part, size) in parts.iter_mut().zip(lengths) {
        part.extend_from_slice(raw.take(size));
    }
    count
}

pub fn check(file: &[u8], games: &[Game], indexed: bool, backup: bool) -> String {
    let mut header = Bytes(file);
    assert_eq!(header.take(8), b"ZOBRIST\0");
    assert_eq!(header.word(), 6);
    let offset = header.wide();
    let length = header.word() as usize;
    let bytes = &file[offset..][..length];
    assert_eq!(hash(bytes), header.word(), "state CRC");
    let mut history = String::new();
    let mut latest = offset;
    while latest != 0 {
        assert!(latest >= 28);
        let mut save = Bytes(&file[latest..]);
        let prev = save.wide();
        assert!(prev < latest);
        let time = save.wide();
        let count = save.wide();
        let name = save.wide();
        assert_eq!(hash(&file[latest..latest + 32]), save.word(), "save CRC");
        write!(history, "{count}:{time}:{name},").unwrap();
        latest = prev;
    }
    let mut state = Bytes(bytes);
    state.take(16);
    assert_eq!(games.len(), state.wide(), "state game count");
    state.take(12);
    let values = state.wide();
    let segments = state.word();
    let indexes = state.word();
    assert_eq!(indexes > 0, indexed, "index coverage");
    let id = u128::from_le_bytes(state.take(16).try_into().unwrap());
    assert_ne!(id, 0);
    let mut parts = std::array::from_fn(|_| Vec::new());
    let count: usize = (0..segments)
        .map(|_| segment(&file[..offset], &mut state, &mut parts))
        .sum();
    assert_eq!(count, games.len(), "segment game count");
    for _ in 0..indexes {
        let at = state.wide();
        let len = state.wide();
        assert!(at >= 28 && len > 0 && at + len <= offset);
    }
    assert!(state.0.is_empty());
    let [mut rows, mut main, mut notes, mut names, mut texts] = parts.each_ref().map(|b| Bytes(b));
    let names = names.strings();
    let texts = texts.strings();
    let mut used_names = vec![false; names.len()];
    let mut used_texts = vec![false; texts.len()];
    assert_eq!(texts.len(), values, "value count");
    for (i, expected) in games.iter().enumerate() {
        let flags = rows.byte();
        assert!(flags < 32);
        let chess960 = flags & 8 != 0;
        let size = rows.number();
        let initial = if flags & 4 != 0 {
            start(&rows.string(), chess960)
        } else {
            Chess::default()
        };
        let tags = (0..rows.number())
            .map(|_| {
                let (k, v) = (rows.number(), rows.number());
                used_names[k] = true;
                used_texts[v] = true;
                (names[k].clone(), texts[v].clone())
            })
            .collect();
        let tokens = moves(
            &initial,
            Bytes(main.take(size)),
            &mut notes,
            flags & 16 != 0,
        );
        let result = ["*", "1-0", "0-1", "1/2-1/2"][usize::from(flags & 3)].into();
        expected.check(
            i + 1,
            &Game {
                tags,
                initial,
                chess960,
                result,
                tokens,
            },
        );
    }
    assert!(
        rows.0.is_empty() && main.0.is_empty() && notes.0.is_empty(),
        "leftover game data"
    );
    if backup {
        for (strings, used) in [(names, used_names), (texts, used_texts)] {
            for (s, kept) in strings.iter().zip(used) {
                assert!(kept || s.bytes().all(|b| b == 0), "removed text in backup");
            }
        }
    }
    format!("{id:x} {history}")
}

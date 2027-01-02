//! Random PGN texts: legal games with strange parts, pieces in any order, and changes to both.

use zobrist_core::rules::ChessPosition;

use crate::random::Random;

const MOST_BYTES: usize = 4096;
const DEEPEST: usize = 4;

/// Signs and words that the reader treats in a way of their own.
const SHORT_PIECES: &[&[u8]] = &[
    b"{", b"}", b"(", b")", b";", b"%", b"[", b"]", b"\"", b"\\", b"\\\"", b"\\\\", b" ", b"\t",
    b"\r", b"\n", b"\r\n", b"\n\n", b"\n%", b"\n;", b".", b"...", b"1.", b"12.", b"0", b"1", b"10",
    b"$", b"$0", b"$1", b"$007", b"$146", b"$255", b"$256", b"!", b"??", b"!?", b"*", b"1-0",
    b"0-1", b"1/2-1/2", b"1/2", b"1-", b"0-", b"O-O", b"O-O-O", b"0-0", b"o-o", b"--", b"Z0",
    b"e4", b"e5", b"Nf3", b"Sf3", b"N@f3", b"e2e4", b"e2-e4", b"exd5", b"a8=Q", b"a8(Q)", b"Qh4#",
    b"Qh4++", b"[ \"\"]", b"[FEN \"", b"{}", b"{ }", b"()", b"({x})", b"{a}{b}", b";}\n", b";\n",
    b"\xef", b"\xbb", b"\xbf", b"\xe9", b"\xff", b"\0", b"\x0b", b"\x0c",
];

/// The same with a few signs together, whole, cut off and in unusual places.
const LONG_PIECES: &[&[u8]] = &[
    "½".as_bytes(),
    "½-½".as_bytes(),
    "1–0".as_bytes(),
    "1—0".as_bytes(),
    "♘f3".as_bytes(),
    b"exd6e.p.",
    b"abcdefghabcdefghabcdefghabcdefghabcdefgh",
    b"[White \"A\"]\n",
    b"[White \"B\"]\n",
    b"[Black \"",
    b"[Event \"x\"",
    b"[Event \"x\" ] e4",
    b"[a\"b\"c]",
    b"[Result \"1-0\"]\n",
    b"[Result \"1/2\"]\n",
    b"[FEN \"4k3/8/8/8/8/8/8/4K2R w K - 0 1\"]\n",
    b"[FEN \"4k3/8/8/8/3pP3/8/8/4K3 b - e3 0 47\"]\n",
    b"[FEN \"k7/8/8/8/8/8/8/K7 w KQkq e3 99 9999\"]\n",
    b"[Variant \"Chess960\"]\n",
    b"[FEN \"rkrbbqnn/pppppppp/8/8/8/8/PPPPPPPP/RKRBBQNN w CAca - 0 1\"]\n",
    b"{a\n\nb}",
    b"{[%clk 0:01:02]}",
    b"{[%csl Ga1,Rb2][%cal Ya1a2]}",
    b"{[%zobrist before] x}",
    b"{[%zobrist before]}",
    b"{[%zobrist before] \xc2\xa0y}",
    b"{[%zobrist literal] [%zobrist before] x}",
    b"[%zobrist before] ",
    b"[%zobrist literal] ",
    b"; line\n",
    b"%escaped\n",
    "\u{feff}".as_bytes(),
    "\u{feff}[".as_bytes(),
    "{x\u{feff}[White \"q\"]}".as_bytes(),
    "\u{85}".as_bytes(),
    "\u{a0}".as_bytes(),
    "\u{200b}".as_bytes(),
    "\u{2028}".as_bytes(),
    b"1. e4 (1. d4) {a} (1. c4) {b} 1... e5 ",
    b"{before} 1. e4 ",
    b"[FEN \"k7/8/8/8/8/8/K7/R6R w - - 0 1\"]\n\n1. Rd1 ",
];

const NAMES: [&str; 12] = [
    "Event", "Date", "White", "Black", "Result", "FEN", "SetUp", "Variant", "WhiteElo", "", "a b",
    "Ünï",
];

/// The values of tags as they stand between the quotes.
const VALUES: &[&[u8]] = &[
    b"",
    b"?",
    b"A, B",
    b"\\\"q\\\"",
    b"back\\\\slash",
    b"lone\\x",
    b"end\\\\",
    b"\\",
    b"caf\xe9",
    "棋".as_bytes(),
    b"1-0",
    b"*",
    b"1/2",
    b"2001.01.01",
    b"chess960",
    b"[",
    b"a]b",
    b"{",
    b" before",
    b"behind ",
    b"\t",
    b"\r",
    "\u{feff}".as_bytes(),
    "x\u{feff}[".as_bytes(),
];

const IN_COMMENTS: &[&[u8]] = &[
    b"x",
    b"good",
    b" ",
    b"\t",
    b"\n",
    b"\n\n",
    b"\n%",
    b"\x0b",
    b"[",
    b"{",
    b"(",
    b";",
    b"%",
    b"\\",
    b"\"",
    b"\xe9",
    "\u{a0}".as_bytes(),
    "\u{2028}".as_bytes(),
    "\u{feff}".as_bytes(),
    b"[%clk 0:00:01]",
    b"[%csl Ga1]",
    b"[%zobrist before]",
    b"[%zobrist before] ",
    b"[%zobrist literal] ",
];

fn one_in(random: &mut Random, count: u16) -> bool {
    random.below(count) == 0
}

fn any<'all, T: ?Sized>(random: &mut Random, all: &[&'all T]) -> &'all T {
    all[random.below(u16::try_from(all.len()).unwrap())]
}

fn piece(random: &mut Random) -> &'static [u8] {
    let pieces = [SHORT_PIECES, LONG_PIECES][random.below(2)];
    any(random, pieces)
}

/// A place in the text or at its end.
fn place(random: &mut Random, text: &[u8]) -> usize {
    random.below(u16::try_from(text.len() + 1).unwrap())
}

/// The text of one seed.
pub fn text(random: &mut Random) -> Vec<u8> {
    let mut text = Vec::new();
    if one_in(random, 4) {
        for _ in 0..=random.below(12) {
            text.extend_from_slice(piece(random));
        }
    } else {
        // One move in so many has a strange piece before it.
        let noise = [5, 20, 1000][random.below(3)];
        for _ in 0..=random.below(3) {
            add_game(random, &mut text, noise);
        }
    }
    if !one_in(random, 6) {
        for _ in 0..=random.below(5) {
            change(random, &mut text);
            text.truncate(MOST_BYTES);
        }
    }
    text.truncate(MOST_BYTES);
    text
}

fn add_game(random: &mut Random, text: &mut Vec<u8>, noise: u16) {
    for _ in 0..random.below(6) {
        text.push(b'[');
        text.extend_from_slice(any(random, &NAMES).as_bytes());
        text.extend_from_slice(b" \"");
        text.extend_from_slice(any(random, VALUES));
        let is_cut_off = one_in(random, 30);
        text.extend_from_slice(if is_cut_off { b"\n" } else { b"\"]\n" });
    }
    if !one_in(random, 8) {
        text.push(b'\n');
    }
    let moves = 1 + random.below(8);
    add_line(random, text, ChessPosition::default(), moves, 0, noise);
    let ends = [" *", " 1-0", " 0-1", " 1/2-1/2", " 1/2", ""];
    text.extend_from_slice(any(random, &ends).as_bytes());
    let is_glued = one_in(random, 10);
    text.extend_from_slice(if is_glued { b"\n" } else { b"\n\n" });
}

fn add_line(
    random: &mut Random,
    text: &mut Vec<u8>,
    mut position: ChessPosition,
    moves: usize,
    depth: usize,
    noise: u16,
) {
    for _ in 0..moves {
        if one_in(random, noise) {
            text.extend_from_slice(piece(random));
        }
        text.push(b' ');
        if one_in(random, 3) {
            text.extend_from_slice(format!("{}. ", position.fullmoves()).as_bytes());
        }
        let before = position.clone();
        if one_in(random, 25)
            && let Some(after) = position.passed()
        {
            text.extend_from_slice(b"--");
            position = after;
        } else {
            let legal = position.legal_moves();
            if legal.is_empty() {
                return;
            }
            let played = legal[random.below(u16::try_from(legal.len()).unwrap())];
            text.extend_from_slice(position.notation(played).as_bytes());
            position.play(played);
        }
        while one_in(random, 6) {
            text.extend_from_slice(format!(" ${}", random.below(260)).as_bytes());
        }
        while one_in(random, 4) {
            add_comment(random, text);
        }
        while depth < DEEPEST && one_in(random, 5) {
            text.extend_from_slice(b" (");
            if one_in(random, 4) {
                add_comment(random, text);
            }
            let moves = random.below(4);
            add_line(random, text, before.clone(), moves, depth + 1, noise);
            text.push(b')');
            if one_in(random, 4) {
                add_comment(random, text);
            }
        }
    }
}

fn add_comment(random: &mut Random, text: &mut Vec<u8>) {
    let (open, close) = [(" {", "}"), (" ;", "\n")][usize::from(one_in(random, 8))];
    text.extend_from_slice(open.as_bytes());
    for _ in 0..random.below(4) {
        text.extend_from_slice(any(random, IN_COMMENTS));
    }
    text.extend_from_slice(close.as_bytes());
}

fn change(random: &mut Random, text: &mut Vec<u8>) {
    let start = place(random, text);
    let end_within = |length: usize| text.len().min(start + length);
    match random.below(10) {
        0 => {
            if let Some(byte) = text.get_mut(start) {
                *byte ^= 1 << random.below(8);
            }
        }
        1 => {
            let end = end_within(1 + random.below(12));
            text.drain(start..end);
        }
        2 => {
            let end = end_within(1 + random.below(60));
            let copy = text[start..end].to_vec();
            let to = place(random, text);
            text.splice(to..to, copy);
        }
        3 => {
            let piece = piece(random);
            let end = end_within(piece.len());
            text.splice(start..end, piece.iter().copied());
        }
        4 => text.truncate(start),
        5 => {
            let pieces = piece(random).repeat(1 + random.below(40));
            text.splice(start..start, pieces);
        }
        _ => {
            let piece = piece(random);
            text.splice(start..start, piece.iter().copied());
        }
    }
}

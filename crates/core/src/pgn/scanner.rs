//! Scans the original bytes of the PGN. No rewritten text or table of offsets stands between
//! a game and its place in the source.

use std::io::{self, Read};

use super::{
    Collector, Entry, EntryEnd, Input, MARKED_TAG_LINE, MoveWord, Reason,
    SUPPORTED_TAG_LINE_LENGTH, decode_utf8_or_latin1, written_tag_length,
};
use crate::game::{AnnotationSymbol, Outcome, Tag};
use crate::rules::{Piece, PieceMove, Square, Wing, WrittenMove};

pub(super) fn read_entries(
    source: impl Read,
    each: impl FnMut(Entry),
    input: Input,
    max_plies: usize,
) -> io::Result<()> {
    let mut scanner = Scanner::new(source);
    let mut collector = Collector::new(each, max_plies);
    while let Some(start) = scanner.start()? {
        collector.start = Some(start);
        while let Some(tag) = scanner.tag()? {
            match tag {
                Ok(tag) => collector.add_tag(tag),
                Err(()) if matches!(input, Input::File) => {
                    collector.record_first_problem(Reason::UnreadableTagLine);
                }
                Err(()) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unterminated tag",
                    ));
                }
            }
        }
        collector.begin_moves();
        // Keep counting parentheses after a problem even though the game no longer grows.
        // A discarded line can still hold a malformed comment or a result of its own.
        let mut skipped = 0_u64;
        loop {
            match scanner.next()? {
                Token::End(end) => {
                    collector.check_end(input)?;
                    collector.finish(Some(end));
                    break;
                }
                Token::UnclosedComment(end) => {
                    if !matches!(input, Input::File) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "unterminated comment",
                        ));
                    }
                    collector.unclosed_comment(end);
                    break;
                }
                Token::Open => {
                    if skipped != 0 || !collector.begin_variation() {
                        skipped += 1;
                    }
                }
                Token::Close => {
                    if skipped == 0 {
                        collector.end_variation();
                    } else {
                        skipped -= 1;
                    }
                }
                _ if skipped != 0 => {}
                Token::Result(outcome) => {
                    collector.set_result(outcome);
                }
                Token::Symbol(symbol) => collector.annotate(symbol),
                Token::CommentBreak => {
                    if !collector.comment.ends_with(b"\n") {
                        collector.collect_comment(b"\n");
                    }
                }
                Token::Comment(bytes, closed) => {
                    collector.collect_comment(bytes);
                    if closed {
                        collector.end_comment();
                    }
                }
                Token::Move(word, text) => {
                    let quote = || match word {
                        MoveWord::Written(written) => {
                            let mut notation = written.to_string();
                            if let Some(suffix @ (b'+' | b'#')) = text.last() {
                                notation.push(char::from(*suffix));
                            }
                            notation
                        }
                        MoveWord::Drop | MoveWord::Unreadable => decode_utf8_or_latin1(text),
                    };
                    collector.play(word, quote);
                }
            }
        }
    }
    Ok(())
}

enum Token<'a> {
    Move(MoveWord, &'a [u8]),
    Result(Outcome),
    Symbol(AnnotationSymbol),
    Comment(&'a [u8], bool),
    CommentBreak,
    Open,
    Close,
    End(EntryEnd),
    UnclosedComment(EntryEnd),
}

/// A move fits in 32 bytes. Look a little farther for a promotion like a8(Q) or a result
/// glued to the move. Only tags can require a larger buffer.
const WORD_LIMIT: usize = 32;
const LOOKAHEAD: usize = WORD_LIMIT + "1/2—1/2".len();
const BOM: &[u8] = "\u{feff}".as_bytes();

struct Scanner<R> {
    source: R,
    buffer: Vec<u8>,
    first: usize,
    end: usize,
    eof: bool,
    failure: Option<io::Error>,
    offset: u64,
    last_non_space: u64,
    skips_text: bool,
    in_comment: bool,
}

impl<R: Read> Scanner<R> {
    fn new(source: R) -> Self {
        Self {
            source,
            buffer: vec![0; 8192],
            first: 0,
            end: 0,
            eof: false,
            failure: None,
            offset: 0,
            last_non_space: 0,
            skips_text: false,
            in_comment: false,
        }
    }

    fn peek(&mut self, needed: usize) -> io::Result<&[u8]> {
        if self.end - self.first < needed && !self.eof {
            if self.first != 0 {
                self.buffer.copy_within(self.first..self.end, 0);
                self.end -= self.first;
                self.first = 0;
            }
            if needed > self.buffer.len() {
                self.buffer.resize(needed.next_power_of_two(), 0);
            }
            while self.end < needed {
                match self.source.read(&mut self.buffer[self.end..]) {
                    Ok(0) => {
                        self.eof = true;
                        break;
                    }
                    Ok(count) => self.end += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        // Looking past a game boundary must not hide a finished game when
                        // the following read fails. Report the failure as its bytes run out.
                        self.eof = true;
                        self.failure = Some(error);
                        break;
                    }
                }
            }
        }
        if self.first == self.end
            && let Some(error) = self.failure.take()
        {
            return Err(error);
        }
        Ok(&self.buffer[self.first..self.end])
    }

    fn take(&mut self, length: usize) -> &[u8] {
        let bytes = &self.buffer[self.first..self.first + length];
        if let Some(last) = bytes.iter().rposition(|byte| !is_space(*byte)) {
            self.last_non_space = self.offset + (last + 1) as u64;
        }
        self.first += length;
        self.offset += length as u64;
        bytes
    }

    fn skip_until(&mut self, delimiter: fn(u8) -> bool) -> io::Result<()> {
        loop {
            let bytes = self.peek(MARKED_TAG_LINE.len())?;
            if bytes.is_empty()
                || delimiter(bytes[0])
                || bytes.starts_with(MARKED_TAG_LINE.as_bytes())
            {
                return Ok(());
            }
            let length = bytes[1..]
                .iter()
                .position(|byte| delimiter(*byte) || *byte == BOM[0])
                .map_or(bytes.len(), |index| index + 1);
            self.take(length);
        }
    }

    fn start(&mut self) -> io::Result<Option<u64>> {
        self.skips_text = false;
        loop {
            let bytes = self.peek(BOM.len())?;
            match bytes.first() {
                None => return Ok(None),
                Some(byte) if is_space(*byte) => {
                    self.skip_until(|byte| !is_space(byte))?;
                }
                Some(b'%') => self.skip_until(|byte| byte == b'\n')?,
                Some(_) if bytes.starts_with(BOM) => {
                    self.take(BOM.len());
                }
                Some(_) => return Ok(Some(self.offset)),
            }
        }
    }

    fn entry_end(&self) -> EntryEnd {
        EntryEnd {
            source_offset: self.last_non_space,
            skips_text: self.skips_text,
        }
    }

    /// The tag section may itself contain blank lines. Only the first move-text token
    /// leaves it. A damaged tag line is consumed without swallowing the next tag.
    fn tag(&mut self) -> io::Result<Option<Result<Tag, ()>>> {
        let mut line_start = false;
        'tags: loop {
            let bytes = self.peek(MARKED_TAG_LINE.len())?;
            match bytes {
                [b'[', ..] => {}
                [b'%', ..] if line_start => {
                    self.skips_text = true;
                    self.skip_until(|byte| byte == b'\n')?;
                    continue;
                }
                [byte, ..] if is_space(*byte) => {
                    line_start |= *byte == b'\n';
                    self.take(1);
                    continue;
                }
                _ if bytes.starts_with(MARKED_TAG_LINE.as_bytes()) => {
                    self.take(BOM.len());
                    continue;
                }
                _ => return Ok(None),
            }
            line_start = false;
            let mut index = 1;
            let mut quote = None;
            let mut escaped = false;
            while index < SUPPORTED_TAG_LINE_LENGTH {
                let Some(&byte) = self.peek(index + 1)?.get(index) else {
                    break;
                };
                let marked = byte == BOM[0]
                    && index + MARKED_TAG_LINE.len() <= SUPPORTED_TAG_LINE_LENGTH
                    && self.peek(index + MARKED_TAG_LINE.len())?[index..]
                        .starts_with(MARKED_TAG_LINE.as_bytes());
                let byte = if marked { b'\n' } else { byte };
                match (quote, byte) {
                    (None, b'\n' | b']') => {
                        self.skips_text = true;
                        self.take(index + usize::from(!marked));
                        self.tag_bracket()?;
                        continue 'tags;
                    }
                    (None, b'"') => quote = Some(index),
                    (Some(_), _) if escaped => escaped = false,
                    (Some(_), b'\\') => escaped = true,
                    (Some(open), b'"' | b'\n') => {
                        let line = self.take(index + usize::from(byte == b'"'));
                        let tag = Tag {
                            name: decode_utf8_or_latin1(line[1..open].trim_ascii()),
                            value: tag_value(&line[open + 1..index]),
                        };
                        if byte == b'"' {
                            self.tag_bracket()?;
                        }
                        let fits =
                            written_tag_length(&tag.name, &tag.value) <= SUPPORTED_TAG_LINE_LENGTH;
                        return Ok(Some(if fits { Ok(tag) } else { Err(()) }));
                    }
                    _ => {}
                }
                index += 1;
            }
            // Recovery starts a new stretch of source text for the same game.
            self.skips_text = false;
            self.take(index);
            self.skip_until(|byte| byte == b'\n')?;
            return Ok(Some(Err(())));
        }
    }

    fn tag_bracket(&mut self) -> io::Result<()> {
        self.skip_until(|byte| !matches!(byte, b' ' | b'\t' | b'\r'))?;
        if self.peek(1)?.starts_with(b"]") {
            self.take(1);
        }
        Ok(())
    }

    /// The digits after $ need not fit in the lookahead if they start with zeroes.
    fn symbol_number(&mut self) -> io::Result<Option<AnnotationSymbol>> {
        self.take(1);
        let mut number = Some(0_u8);
        let mut started = false;
        while let [digit @ b'0'..=b'9', ..] = self.peek(1)? {
            started = true;
            number = number.and_then(|number| number.checked_mul(10)?.checked_add(digit - b'0'));
            self.take(1);
        }
        let rest = self.peek(MARKED_TAG_LINE.len())?;
        if started
            && (rest.first().is_none_or(|byte| ends_word(*byte))
                || rest.starts_with(MARKED_TAG_LINE.as_bytes()))
        {
            return Ok(number.map(AnnotationSymbol));
        }
        self.skip_until(ends_word)?;
        Ok(None)
    }

    /// The end of a word like Qh4#0-1 is a result only when the prefix names a move.
    /// A number like 71/2-1/2 is one damaged word, not a result after a move number.
    fn skip_non_move(&mut self, length: usize) -> io::Result<()> {
        // A leading zero or an incomplete 1- leaves the following score intact.
        if matches!(self.take(length), b"0" | b"0-" | b"1-") {
            return Ok(());
        }
        let rest = &self.buffer[self.first..self.end];
        if length > WORD_LIMIT || (!rest.starts_with(b"*") && result(rest).is_some()) {
            self.skip_until(ends_word)?;
        }
        Ok(())
    }

    /// The last digit of a multi-digit move number cannot start a second token.
    /// In particular, 10-0 is not castling and 71/2-1/2 is not a draw.
    fn move_number(&mut self) -> io::Result<()> {
        self.take(1);
        while matches!(self.peek(2)?, [_, b'0'..=b'9', ..]) {
            self.take(1);
        }
        let bytes = self.peek(LOOKAHEAD)?;
        let rest = match bytes {
            [b'1', b'/', b'2', rest @ ..] => rest,
            [b'0' | b'1', rest @ ..] if after_dash(rest).is_some() => rest,
            _ => {
                self.take(1);
                return Ok(());
            }
        };
        let suffix = after_dash(rest).unwrap_or(rest);
        let length = bytes.len() - suffix.len();
        self.take(length);
        // A broken score still reports any unrecognised text after its numbers.
        loop {
            let tail = self.peek(LOOKAHEAD)?;
            match tail {
                [b'1', b'/', b'2', ..] => {
                    self.take(3);
                }
                [b'0'..=b'9', ..] => {
                    self.take(1);
                }
                [] => return Ok(()),
                [byte, ..] if ends_word(*byte) => return Ok(()),
                _ => {
                    let (length, word) = move_word(tail);
                    self.skips_text |=
                        word.is_none() && !matches!(&tail[..length], b"e" | b"p" | b"ep");
                    return self.skip_until(ends_word);
                }
            }
        }
    }

    fn next(&mut self) -> io::Result<Token<'_>> {
        loop {
            if self.in_comment {
                let bytes = self.peek(MARKED_TAG_LINE.len())?;
                if bytes.is_empty() {
                    self.in_comment = false;
                    return Ok(Token::UnclosedComment(self.entry_end()));
                }
                if bytes.starts_with(MARKED_TAG_LINE.as_bytes()) {
                    self.take(BOM.len());
                    return Ok(Token::CommentBreak);
                }
                let length = bytes
                    .iter()
                    .enumerate()
                    .position(|(index, byte)| *byte == b'}' || (index > 0 && *byte == BOM[0]))
                    .unwrap_or(bytes.len());
                if bytes.get(length) == Some(&b'}') {
                    self.in_comment = false;
                    return Ok(Token::Comment(&self.take(length + 1)[..length], true));
                }
                return Ok(Token::Comment(self.take(length), false));
            }
            let bytes = self.peek(LOOKAHEAD)?;
            match bytes {
                [] | [b'\n', b'\n' | b'[', ..] | [b'\n', b'\r', b'\n', ..] => {
                    return Ok(Token::End(self.entry_end()));
                }
                _ if bytes.starts_with(MARKED_TAG_LINE.as_bytes()) => {
                    return Ok(Token::End(self.entry_end()));
                }
                [b'1'..=b'9', b'0'..=b'9', ..] => self.move_number()?,
                [b';', ..] | [b'\n', b'%', ..] => {
                    self.skips_text = true;
                    self.take(1);
                    self.skip_until(|byte| byte == b'\n')?;
                }
                [b'{', ..] => {
                    self.take(1);
                    self.in_comment = true;
                    return Ok(Token::Comment(&[], false));
                }
                [b'(', ..] => {
                    self.take(1);
                    return Ok(Token::Open);
                }
                [b')', ..] => {
                    self.take(1);
                    return Ok(Token::Close);
                }
                [b'!' | b'?', ..] => {
                    let (length, number) = match bytes {
                        [b'!', b'!', ..] => (2, 3),
                        [b'?', b'?', ..] => (2, 4),
                        [b'!', b'?', ..] => (2, 5),
                        [b'?', b'!', ..] => (2, 6),
                        [b'!', ..] => (1, 1),
                        _ => (1, 2),
                    };
                    self.take(length);
                    return Ok(Token::Symbol(AnnotationSymbol(number)));
                }
                [b'$', ..] => {
                    if let Some(symbol) = self.symbol_number()? {
                        return Ok(Token::Symbol(symbol));
                    }
                    self.skips_text = true;
                }
                [b' ' | b'\t' | b'\r' | b'\n' | b'.', ..] => {
                    self.take(1);
                }
                _ => {
                    if let Some((length, outcome)) = result(bytes) {
                        self.take(length);
                        return Ok(Token::Result(outcome));
                    }
                    if let Some((length, castling)) = number_or_castling(bytes) {
                        if let Some(wing) = castling {
                            // Digit castling historically marked the suffix as skipped
                            // text. Only short castling with check drops that mark.
                            let suffix = bytes[length - 1];
                            self.skips_text |=
                                suffix == b'#' || (suffix == b'+' && wing == Wing::QueenSide);
                            return Ok(Token::Move(
                                MoveWord::Written(WrittenMove::Castling(wing)),
                                self.take(length),
                            ));
                        }
                        self.skip_non_move(length)?;
                        continue;
                    }
                    let (length, word) = move_word(bytes);
                    let silent = matches!(&bytes[..length], b"e" | b"p" | b"ep");
                    if let Some(word) = word {
                        return Ok(Token::Move(word, self.take(length)));
                    }
                    self.skips_text |= !silent;
                    self.skip_non_move(length)?;
                }
            }
        }
    }
}

fn tag_value(value: &[u8]) -> String {
    if !value.contains(&b'\\') {
        return decode_utf8_or_latin1(value);
    }
    let mut decoded = Vec::with_capacity(value.len());
    let mut rest = value;
    while let [byte, behind @ ..] = rest {
        if *byte == b'\\' && matches!(behind.first(), Some(b'\\' | b'"')) {
            decoded.push(behind[0]);
            rest = &behind[1..];
        } else {
            decoded.push(*byte);
            rest = behind;
        }
    }
    decode_utf8_or_latin1(&decoded)
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn ends_word(byte: u8) -> bool {
    matches!(
        byte,
        b' ' | b'\t'
            | b'\n'
            | b'\r'
            | b'{'
            | b'}'
            | b'('
            | b')'
            | b'!'
            | b'?'
            | b'$'
            | b';'
            | b'.'
            | b'*'
    )
}

fn after_dash(bytes: &[u8]) -> Option<&[u8]> {
    bytes
        .strip_prefix(b"-")
        .or_else(|| bytes.strip_prefix("–".as_bytes()))
        .or_else(|| bytes.strip_prefix("—".as_bytes()))
}

fn result(bytes: &[u8]) -> Option<(usize, Outcome)> {
    let (first, last, outcome): (&[u8], &[u8], _) = match bytes {
        [b'*', ..] => return Some((1, Outcome::Unknown)),
        [b'1', b'/', ..] => (b"1/2", b"1/2", Outcome::Draw),
        [0xc2, 0xbd, ..] => ("½".as_bytes(), "½".as_bytes(), Outcome::Draw),
        [b'1', ..] => (b"1", b"0", Outcome::WhiteWin),
        [b'0', ..] => (b"0", b"1", Outcome::BlackWin),
        _ => return None,
    };
    let rest = after_dash(bytes.strip_prefix(first)?)?.strip_prefix(last)?;
    Some((bytes.len() - rest.len(), outcome))
}

/// Move numbers and incomplete result markers are ignored. A zero followed by a dash
/// and another zero instead starts castling, including with a typographic dash.
fn number_or_castling(bytes: &[u8]) -> Option<(usize, Option<Wing>)> {
    let length = match bytes {
        [b'1', b'/', b'2', ..] => 3,
        [0xc2, 0xbd, ..] => 2,
        [b'0' | b'1', ..] => 1,
        [b'2'..=b'9', ..] => return Some((1, None)),
        _ => return None,
    };
    let Some(rest) = after_dash(&bytes[length..]) else {
        return Some((length, None));
    };
    if bytes[0] != b'0' || !rest.starts_with(b"0") {
        return Some((bytes.len() - rest.len(), None));
    }
    let rest = &rest[1..];
    let (rest, wing) = match after_dash(rest).and_then(|text| text.strip_prefix(b"0")) {
        Some(rest) => (rest, Wing::QueenSide),
        None => (rest, Wing::KingSide),
    };
    let suffix = usize::from(matches!(rest.first(), Some(b'+' | b'#')));
    Some((bytes.len() - rest.len() + suffix, Some(wing)))
}

/// A result can follow a move without a space. Conversely, the parentheses in a8(Q)
/// belong to the move whenever the whole word describes a promotion.
fn move_word(bytes: &[u8]) -> (usize, Option<MoveWord>) {
    let mut length = 1;
    while length <= WORD_LIMIT && length < bytes.len() && !ends_word(bytes[length]) {
        let rest = &bytes[length..];
        if rest.starts_with(MARKED_TAG_LINE.as_bytes()) || result(rest).is_some() {
            break;
        }
        length += 1;
    }
    if length > WORD_LIMIT {
        return (length, None);
    }
    if let [b'(', _, b')', ..] = bytes[length..]
        && let Some(written) = other_notation(&bytes[..length + 3])
    {
        return (length + 3, Some(MoveWord::Written(written)));
    }
    let text = &bytes[..length];
    if let Some(written) = std::str::from_utf8(text)
        .ok()
        .and_then(|text| text.parse().ok())
        .or_else(|| other_notation(text))
    {
        return (length, Some(MoveWord::Written(written)));
    }
    let bare = match text {
        [bare @ .., b'+' | b'#'] => bare,
        _ => text,
    };
    let word = match bare {
        b"@a1" | b"P@a1" | [b'O' | b'o', b'-', b'O' | b'o' | b'0', ..] => MoveWord::Unreadable,
        [
            b'K' | b'Q' | b'R' | b'B' | b'N' | b'P',
            b'@',
            b'a'..=b'h',
            b'1'..=b'8',
        ]
        | [b'@', b'a'..=b'h', b'1'..=b'8'] => MoveWord::Drop,
        _ if text
            .windows(2)
            .any(|pair| matches!(pair, [b'a'..=b'h', b'1'..=b'8'])) =>
        {
            MoveWord::Unreadable
        }
        _ => return (length, None),
    };
    (length, Some(word))
}

/// Read the parts of a long move, a German move or a move with figurines directly. The
/// ordinary notation of PGN has already gone through `WrittenMove`.
fn other_notation(text: &[u8]) -> Option<WrittenMove> {
    let text = match text {
        [rest @ .., b'+', b'+'] | [rest @ .., b'+' | b'#'] => rest,
        [rest @ .., b'e', b'p'] | [rest @ .., b'e'] if rest.contains(&b'x') => rest,
        _ => text,
    };
    let (piece, rest) = initial_piece(text).unwrap_or((Piece::Pawn, text));
    let (coordinates, promotion) = if piece == Piece::Pawn {
        match rest {
            [coordinates @ .., b'(', letter, b')'] => {
                (coordinates, Some(promotion_piece(*letter)?))
            }
            [coordinates @ .., 0xe2, 0x99, figurine @ 0x94..=0x9f] => {
                (coordinates, Some(figurine_piece(*figurine)))
            }
            // A bare lowercase b is another file, as distinct from =b or (b).
            [.., b'1' | b'8', b'b'] => return None,
            [coordinates @ .., letter] if !letter.is_ascii_digit() => {
                (coordinates, Some(promotion_piece(*letter)?))
            }
            _ => (rest, None),
        }
    } else {
        (rest, None)
    };
    let coordinates = if promotion.is_some() {
        coordinates.strip_suffix(b"=").unwrap_or(coordinates)
    } else {
        coordinates
    };
    let (from, [file, rank]) = coordinates.split_last_chunk()?;
    if promotion.is_some() && !matches!(*rank, b'1' | b'8') {
        return None;
    }
    let to = Square::at(file.wrapping_sub(b'a'), rank.wrapping_sub(b'1'))?;
    let (origin, captures) = match from {
        [origin @ .., b'x'] => (origin, true),
        [origin @ .., b'-'] | [origin @ .., 0xe2, 0x80, 0x93 | 0x94]
            if matches!(origin.last(), Some(b'1'..=b'8')) =>
        {
            (origin, false)
        }
        _ => (from, false),
    };
    let (from_file, from_rank) = match origin {
        [] => (None, None),
        [file @ b'a'..=b'h'] => (Some(file - b'a'), None),
        [rank @ b'1'..=b'8'] => (None, Some(rank - b'1')),
        [file @ b'a'..=b'h', rank @ b'1'..=b'8'] => (Some(file - b'a'), Some(rank - b'1')),
        _ => return None,
    };
    Some(WrittenMove::Piece(PieceMove {
        piece,
        from_file,
        from_rank,
        captures,
        to,
        promotion,
    }))
}

fn initial_piece(text: &[u8]) -> Option<(Piece, &[u8])> {
    match text {
        [0xe2, 0x99, figurine @ 0x94..=0x9f, rest @ ..] => Some((figurine_piece(*figurine), rest)),
        [letter, rest @ ..] if letter.is_ascii_uppercase() => {
            Some((promotion_piece(*letter)?, rest))
        }
        _ => None,
    }
}

fn promotion_piece(letter: u8) -> Option<Piece> {
    match letter {
        b'D' => Some(Piece::Queen),
        b'T' => Some(Piece::Rook),
        b'L' => Some(Piece::Bishop),
        b'S' => Some(Piece::Knight),
        b'K' | b'Q' | b'R' | b'B' | b'N' | b'P' | b'q' | b'r' | b'b' | b'n' => {
            Piece::from_letter(char::from(letter))
        }
        _ => None,
    }
}

fn figurine_piece(byte: u8) -> Piece {
    [
        Piece::King,
        Piece::Queen,
        Piece::Rook,
        Piece::Bishop,
        Piece::Knight,
        Piece::Pawn,
    ][usize::from(byte - 0x94) % 6]
}

//! Scans the original bytes of the PGN. No rewritten text or table of offsets stands between
//! a game and its place in the source.

use std::io::{self, Read};
use std::ops::Range;

use super::{
    Collector, Entry, Input, MARKED_TAG_LINE, MAX_QUOTED_CHARACTERS, MoveWord, Reason,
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
    'entries: loop {
        let start = scanner.start();
        if let Some(range) = scanner.escaped_lines.take()
            && matches!(input, Input::File)
        {
            collector.stray_text(range, true);
        }
        let Some(start) = start? else {
            return Ok(());
        };
        collector.start = Some(start);
        while let Some(tag) = scanner.tag()? {
            match tag {
                TagToken::Tag(tag) => collector.add_tag(tag),
                // A fragment in front of the game must stay when the game is replaced.
                TagToken::Fragment(text)
                    if !matches!(input, Input::Complete) && text.range.start == start =>
                {
                    collector.leading_fragment(input, text);
                    continue 'entries;
                }
                TagToken::Fragment(text) | TagToken::Skipped(text) => collector.skip_text(&text),
                TagToken::Unreadable if matches!(input, Input::File) => {
                    collector.end_game(Reason::UnreadableTagLine);
                }
                TagToken::Unreadable => {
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
                Token::Skipped(text) => collector.skip_text(&text),
                Token::HalfPoint(text) => collector.half_point(text),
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
                Token::LineCommentEnd => collector.end_line_comment(),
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
}

/// Text that the scanner passed over, with its range in the source.
pub(super) struct Skipped<'a> {
    /// As much of the text as a report can quote.
    pub(super) text: &'a [u8],
    pub(super) range: Range<u64>,
    /// Text that ends here or later is one piece with it. One space or line end may separate them.
    pub(super) joins: u64,
}

enum TagToken<'a> {
    Tag(Tag),
    Unreadable,
    /// A lone opening bracket, or a tag cut off before its value and followed by a blank line.
    Fragment(Skipped<'a>),
    Skipped(Skipped<'a>),
}

enum Token<'a> {
    Move(MoveWord, &'a [u8]),
    Result(Outcome),
    Symbol(AnnotationSymbol),
    Comment(&'a [u8], bool),
    CommentBreak,
    /// The end of a comment behind a semicolon.
    LineCommentEnd,
    /// A lone `1/2` or `½`.
    HalfPoint(&'static str),
    Open,
    Close,
    Skipped(Skipped<'a>),
    /// The end of the entry in the source.
    End(u64),
    UnclosedComment(u64),
}

/// A move fits in 32 bytes. Look a little farther for a promotion like a8(Q) or a result
/// glued to the move. Only tags can require a larger buffer.
const WORD_LIMIT: usize = 32;
const LOOKAHEAD: usize = WORD_LIMIT + "1/2—1/2".len();
/// More than a report quotes, so that it knows when it cuts a text off.
pub(super) const QUOTED_BYTES: usize = 4 * (MAX_QUOTED_CHARACTERS + 1);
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
    in_comment: bool,
    in_line_comment: bool,
    /// The start of the text that the scanner passes over, up to `QUOTED_BYTES`.
    skipped: Vec<u8>,
    skipped_from: u64,
    skipped_joins: u64,
    /// Lines behind `%` in front of the entry.
    escaped_lines: Option<Range<u64>>,
    line: Line,
}

/// What stands earlier on the line in the tag section.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    /// At most white space, or the bracket of a tag line without quotes.
    Start,
    NoTag,
    /// A tag whose bracket is still missing.
    OpenTag,
    Tag,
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
            in_comment: false,
            in_line_comment: false,
            skipped: Vec::new(),
            skipped_from: 0,
            skipped_joins: 0,
            escaped_lines: None,
            line: Line::NoTag,
        }
    }

    /// The next bytes, no more than needed. What else the buffer holds depends on how the
    /// source hands out its bytes and must not change what is read.
    fn peek(&mut self, needed: usize) -> io::Result<&[u8]> {
        if self.end - self.first < needed && !self.eof {
            // The two bytes before the next one stay, so that `skip` can see a line end there.
            let passed = self.first.saturating_sub(2);
            self.buffer.copy_within(passed..self.end, 0);
            self.end -= passed;
            self.first -= passed;
            let needed = self.first + needed;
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
        Ok(&self.buffer[self.first..self.end.min(self.first + needed)])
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

    /// How many bytes in the buffer come before the delimiter or a marked tag line.
    fn length_until(&mut self, delimiter: fn(u8) -> bool) -> io::Result<usize> {
        let bytes = self.peek(MARKED_TAG_LINE.len())?;
        if bytes.is_empty() || delimiter(bytes[0]) || bytes.starts_with(MARKED_TAG_LINE.as_bytes())
        {
            return Ok(0);
        }
        let bytes = &self.buffer[self.first..self.end];
        Ok(bytes[1..]
            .iter()
            .position(|byte| delimiter(*byte) || *byte == BOM[0])
            .map_or(bytes.len(), |index| index + 1))
    }

    fn take_until(&mut self, delimiter: fn(u8) -> bool) -> io::Result<()> {
        loop {
            match self.length_until(delimiter)? {
                0 => return Ok(()),
                length => self.take(length),
            };
        }
    }

    /// Starts a new stretch of text that the reader leaves out.
    fn skip(&mut self, length: usize) {
        self.skipped.clear();
        self.skipped_from = self.offset;
        let line_end = self.buffer[..self.first].ends_with(b"\r\n");
        self.skipped_joins = self.offset.saturating_sub(if line_end { 2 } else { 1 });
        self.skip_more(length);
    }

    fn skip_more(&mut self, length: usize) {
        let quoted = length.min(QUOTED_BYTES - self.skipped.len());
        let bytes = &self.buffer[self.first..self.first + quoted];
        self.skipped.extend_from_slice(bytes);
        self.take(length);
    }

    fn skip_more_until(&mut self, delimiter: fn(u8) -> bool) -> io::Result<()> {
        loop {
            match self.length_until(delimiter)? {
                0 => return Ok(()),
                length => self.skip_more(length),
            }
        }
    }

    fn skip_line(&mut self) -> io::Result<()> {
        self.skip(0);
        self.skip_more_until(|byte| byte == b'\n')
    }

    fn skipped(&self) -> Skipped<'_> {
        Skipped {
            text: &self.skipped,
            range: self.skipped_from..self.last_non_space,
            joins: self.skipped_joins,
        }
    }

    fn start(&mut self) -> io::Result<Option<u64>> {
        self.line = Line::NoTag;
        loop {
            let bytes = self.peek(BOM.len())?;
            match bytes.first() {
                None => return Ok(None),
                Some(byte) if is_space(*byte) => {
                    self.take_until(|byte| !is_space(byte))?;
                }
                Some(b'%') => {
                    let start = self.offset;
                    self.take_until(|byte| byte == b'\n')?;
                    let lines = self.escaped_lines.get_or_insert(start..start);
                    lines.end = self.last_non_space;
                }
                Some(_) if bytes.starts_with(BOM) => {
                    self.take(BOM.len());
                }
                Some(_) => return Ok(Some(self.offset)),
            }
        }
    }

    /// The tag section may itself contain blank lines. Only the first move-text token
    /// leaves it, but not a word that cannot be read on the line of a tag. A damaged tag line
    /// is consumed without swallowing the next tag.
    fn tag(&mut self) -> io::Result<Option<TagToken<'_>>> {
        if self.line == Line::OpenTag {
            self.line = Line::Tag;
            if let Some(length) = self.length_until_bracket()? {
                self.skip(length);
                self.take(1);
                return Ok(Some(TagToken::Skipped(self.skipped())));
            }
        }
        loop {
            let line_start = self.line == Line::Start;
            let behind_tag = self.line == Line::Tag;
            let bytes = self.peek(MARKED_TAG_LINE.len())?;
            match bytes {
                [b'[', ..] => {}
                [b'%', ..] if line_start => {
                    self.skip_line()?;
                    return Ok(Some(TagToken::Skipped(self.skipped())));
                }
                [b';', ..] if behind_tag => {
                    self.skip_line()?;
                    return Ok(Some(TagToken::Skipped(self.skipped())));
                }
                [byte, ..] if is_space(*byte) => {
                    if *byte == b'\n' {
                        self.line = Line::Start;
                    }
                    self.take(1);
                    continue;
                }
                _ if bytes.starts_with(MARKED_TAG_LINE.as_bytes()) => {
                    self.take(BOM.len());
                    continue;
                }
                _ if behind_tag => {
                    let Some(length) = unreadable_word(self.peek(LOOKAHEAD)?) else {
                        return Ok(None);
                    };
                    self.skip_word(length)?;
                    return Ok(Some(TagToken::Skipped(self.skipped())));
                }
                _ => return Ok(None),
            }
            let mut index = 1;
            let mut quote = None;
            let mut escaped = false;
            while index < SUPPORTED_TAG_LINE_LENGTH {
                let Some(&byte) = self.peek(index + 1)?.get(index) else {
                    break;
                };
                let line_end = self.line_end(index, byte)?;
                let byte = if line_end.is_some() { b'\n' } else { byte };
                match (quote, byte) {
                    (None, b'\n' | b']') => {
                        self.skip(index + usize::from(byte == b']'));
                        if let Some(length) = line_end {
                            self.take(length);
                        }
                        let closed = self.tag_bracket()?;
                        self.line = if byte == b']' { Line::Tag } else { Line::Start };
                        if byte == b'\n'
                            && !closed
                            && (self.last_non_space == self.skipped_from + 1
                                || self.peek(1)?.starts_with(b"\n"))
                        {
                            return Ok(Some(TagToken::Fragment(self.skipped())));
                        }
                        return Ok(Some(TagToken::Skipped(self.skipped())));
                    }
                    (None, b'"') => quote = Some(index),
                    (Some(_), _) if escaped && byte != b'\n' => escaped = false,
                    (Some(_), b'\\') => escaped = true,
                    (Some(open), b'"' | b'\n') => {
                        let line = self.take(index + usize::from(byte == b'"'));
                        let tag = Tag {
                            name: decode_utf8_or_latin1(line[1..open].trim_ascii()),
                            value: tag_value(&line[open + 1..index]),
                        };
                        if self.tag_bracket()? || self.bracket_on_next_line()? {
                            self.line = Line::Tag;
                        } else if byte == b'"' {
                            self.line = Line::OpenTag;
                        }
                        let fits =
                            written_tag_length(&tag.name, &tag.value) <= SUPPORTED_TAG_LINE_LENGTH;
                        return Ok(Some(if fits {
                            TagToken::Tag(tag)
                        } else {
                            TagToken::Unreadable
                        }));
                    }
                    _ => {}
                }
                index += 1;
            }
            self.take(index);
            self.take_until(|byte| byte == b'\n')?;
            return Ok(Some(TagToken::Unreadable));
        }
    }

    /// The length of the line end that starts with this byte of a tag line. A marked tag line
    /// ends the line before it without a byte of its own.
    #[inline]
    fn line_end(&mut self, index: usize, byte: u8) -> io::Result<Option<usize>> {
        let (end, length) = match byte {
            b'\n' => return Ok(Some(1)),
            b'\r' => ("\r\n", 2),
            _ if byte == BOM[0] && index + MARKED_TAG_LINE.len() <= SUPPORTED_TAG_LINE_LENGTH => {
                (MARKED_TAG_LINE, 0)
            }
            _ => return Ok(None),
        };
        let found = self.peek(index + end.len())?[index..].starts_with(end.as_bytes());
        Ok(found.then_some(length))
    }

    fn tag_bracket(&mut self) -> io::Result<bool> {
        self.take_until(|byte| !matches!(byte, b' ' | b'\t' | b'\r'))?;
        let closed = self.peek(1)?.starts_with(b"]");
        if closed {
            self.take(1);
        }
        Ok(closed)
    }

    /// Takes the bracket that ends a tag if the next line starts with it. A blank line separates.
    fn bracket_on_next_line(&mut self) -> io::Result<bool> {
        if !self.peek(1)?.starts_with(b"\n") {
            return Ok(false);
        }
        for index in 1..SUPPORTED_TAG_LINE_LENGTH {
            match self.peek(index + 1)?.get(index) {
                Some(b' ' | b'\t' | b'\r') => {}
                Some(b']') => {
                    self.take(index + 1);
                    return Ok(true);
                }
                _ => break,
            }
        }
        Ok(false)
    }

    /// Looks for the bracket that ends the text behind the value of a tag. Without one on the
    /// line the text can be the moves of the game.
    fn length_until_bracket(&mut self) -> io::Result<Option<usize>> {
        for index in 0..SUPPORTED_TAG_LINE_LENGTH {
            match self.peek(index + 1)?.get(index) {
                Some(b']') => return Ok(Some(index)),
                None | Some(b'\n' | b'[' | b'{') => return Ok(None),
                Some(_) => {}
            }
        }
        Ok(None)
    }

    /// The digits after $ need not fit in the lookahead if they start with zeroes.
    fn symbol_number(&mut self) -> io::Result<Option<AnnotationSymbol>> {
        self.skip(1);
        let mut number = Some(0_u8);
        let mut started = false;
        while let [digit @ b'0'..=b'9', ..] = self.peek(1)? {
            started = true;
            number = number.and_then(|number| number.checked_mul(10)?.checked_add(digit - b'0'));
            self.skip_more(1);
        }
        let rest = self.peek(MARKED_TAG_LINE.len())?;
        if started
            && (rest.first().is_none_or(|byte| ends_word(*byte))
                || rest.starts_with(MARKED_TAG_LINE.as_bytes()))
        {
            return Ok(number.map(AnnotationSymbol));
        }
        self.skip_more_until(ends_word)?;
        Ok(None)
    }

    /// The end of a word like Qh4#0-1 is a result only when the prefix names a move.
    fn skip_word(&mut self, length: usize) -> io::Result<()> {
        self.skip(length);
        let rest = &self.buffer[self.first..self.end];
        if length > WORD_LIMIT || (!rest.starts_with(b"*") && result(rest).is_some()) {
            self.skip_more_until(ends_word)?;
        }
        Ok(())
    }

    /// Passes a move number of one digit or a damaged score, and tells whether it left out text.
    /// A number like 71/2-1/2 is one damaged word, not a result after a move number.
    fn short_number(&mut self, length: usize) -> io::Result<bool> {
        let bytes = &self.buffer[self.first..self.end];
        let (number, rest) = bytes.split_at(length);
        match number {
            // A leading zero leaves the following score intact.
            b"0" => {}
            [b'0'..=b'9'] if result(rest).is_none() || rest.starts_with(b"*") => {}
            // The dash can join a number to its move.
            b"0-" | b"1-" if rest.first().is_some_and(|byte| !ends_word(*byte)) => {}
            b"0-" | b"1-" => {
                self.skip(length);
                return Ok(true);
            }
            [b'0'..=b'9'] => {
                self.skip(length);
                self.skip_more_until(ends_word)?;
                return Ok(true);
            }
            _ => {
                self.skip_word(length)?;
                let rest = self.peek(LOOKAHEAD)?;
                let digits = rest
                    .iter()
                    .take_while(|byte| matches!(byte, b'0'..=b'9' | b'/'))
                    .count();
                if rest.get(digits).is_none_or(|byte| ends_word(*byte)) {
                    self.skip_more_until(ends_word)?;
                }
                return Ok(true);
            }
        }
        self.take(length);
        Ok(false)
    }

    /// Passes a move number of several digits, and tells whether it left out text. The last
    /// digit cannot start a second token. In particular, 10-0 is not castling and 71/2-1/2 is
    /// not a draw.
    fn long_number(&mut self) -> io::Result<bool> {
        let mut length = 2;
        while length <= WORD_LIMIT
            && self
                .peek(length + 1)?
                .get(length)
                .is_some_and(u8::is_ascii_digit)
        {
            length += 1;
        }
        let damaged = match &self.peek(length + LOOKAHEAD)?[length - 1..] {
            _ if length > WORD_LIMIT => true,
            [b'1', b'/', b'2', ..] => true,
            [b'0' | b'1', rest @ ..] => after_dash(rest).is_some(),
            _ => false,
        };
        if damaged {
            self.skip(length);
            self.skip_more_until(ends_word)?;
        } else {
            self.take(length);
        }
        Ok(damaged)
    }

    fn comment(&mut self) -> io::Result<Token<'_>> {
        let length = self.length_until(|byte| byte == b'}')?;
        if length > 0 {
            return Ok(Token::Comment(self.take(length), false));
        }
        match self.peek(1)? {
            [] => {
                self.in_comment = false;
                Ok(Token::UnclosedComment(self.last_non_space))
            }
            [b'}', ..] => {
                self.take(1);
                self.in_comment = false;
                Ok(Token::Comment(&[], true))
            }
            _ => {
                self.take(BOM.len());
                Ok(Token::CommentBreak)
            }
        }
    }

    fn line_comment(&mut self) -> io::Result<Token<'_>> {
        let length = self.length_until(|byte| byte == b'\n')?;
        self.in_line_comment = length > 0;
        if length == 0 {
            return Ok(Token::LineCommentEnd);
        }
        Ok(Token::Comment(self.take(length), false))
    }

    fn next(&mut self) -> io::Result<Token<'_>> {
        loop {
            if self.in_comment {
                return self.comment();
            }
            if self.in_line_comment {
                return self.line_comment();
            }
            let bytes = self.peek(LOOKAHEAD)?;
            match bytes {
                [] | [b'\n', b'\n' | b'[', ..] | [b'\n', b'\r', b'\n', ..] => {
                    return Ok(Token::End(self.last_non_space));
                }
                _ if bytes.starts_with(MARKED_TAG_LINE.as_bytes()) => {
                    return Ok(Token::End(self.last_non_space));
                }
                [b'1'..=b'9', b'0'..=b'9', ..] => {
                    if self.long_number()? {
                        return Ok(Token::Skipped(self.skipped()));
                    }
                }
                [b';', ..] => {
                    self.take(1);
                    return self.line_comment();
                }
                [b'\n', b'%', ..] => {
                    self.take(1);
                    self.skip_line()?;
                    return Ok(Token::Skipped(self.skipped()));
                }
                // A game can follow without a line break.
                [b'[', ..] if starts_tag(bytes) => {
                    return Ok(Token::End(self.last_non_space));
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
                    return Ok(Token::Skipped(self.skipped()));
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
                            return Ok(Token::Move(
                                MoveWord::Written(WrittenMove::Castling(wing)),
                                self.take(length),
                            ));
                        }
                        if let Some(half) = half_point(bytes) {
                            self.take(length);
                            return Ok(Token::HalfPoint(half));
                        }
                        if self.short_number(length)? {
                            return Ok(Token::Skipped(self.skipped()));
                        }
                        continue;
                    }
                    let (length, word) = move_word(bytes);
                    if let Some(word) = word {
                        return Ok(Token::Move(word, self.take(length)));
                    }
                    let en_passant = is_en_passant(&bytes[..length]);
                    self.skip_word(length)?;
                    if !en_passant {
                        return Ok(Token::Skipped(self.skipped()));
                    }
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

fn starts_tag(bytes: &[u8]) -> bool {
    let is_name = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    let name = bytes[1..].iter().take_while(|byte| is_name(byte)).count();
    name > 0 && bytes[1 + name..].trim_ascii_start().starts_with(b"\"")
}

/// The parts of `e.p.` behind a capture.
fn is_en_passant(word: &[u8]) -> bool {
    matches!(word, b"e" | b"p" | b"ep")
}

/// The length of the first word if nothing in the moves of a game starts like it.
fn unreadable_word(bytes: &[u8]) -> Option<usize> {
    if bytes.first().is_none_or(|byte| ends_word(*byte)) || number_or_castling(bytes).is_some() {
        return None;
    }
    let (length, word) = move_word(bytes);
    (word.is_none() && !is_en_passant(&bytes[..length])).then_some(length)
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

fn half_point(bytes: &[u8]) -> Option<&'static str> {
    ["1/2", "½"].into_iter().find(|half| {
        bytes
            .strip_prefix(half.as_bytes())
            .is_some_and(|rest| rest.first().is_none_or(|byte| ends_word(*byte)))
    })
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

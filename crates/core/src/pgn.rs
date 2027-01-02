//! Reads and writes PGN at the boundary of the game model.
//!
//! No game is dropped. A problem in the main line costs the rest of the game, and a problem in a
//! variation only the rest of that variation. The first [`Problem`] travels next to the game in an
//! [`Entry::Game`]. Further ones and text that the reader passes over travel there too, as
//! [`LeftOut`].

use std::borrow::Cow;
use std::fmt;
use std::io::{self, Read, Write};
use std::mem;
use std::num::NonZeroU32;
use std::ops::Range;
use std::slice;
use std::str;

use crate::game::{
    AnnotationSymbol, Game, GameBuilder, MAX_GAME_SIZE, MAX_VARIATION_DEPTH, MainLine, MoveError,
    Node, Outcome, Steps, Tag, VariationError,
};

use crate::comment::{LITERAL, movetext, without_marker};
use crate::rules::{
    ChessPosition, Color, Fault, Piece, PieceMove, Square, WrittenMove, WrittenPosition,
};

mod scanner;

use scanner::{QUOTED_BYTES, Skipped, read_entries};

const MARKED_TAG_LINE: &str = "\u{feff}[";
/// Applies to a tag line in a file and to its written form, which takes up to twice the bytes.
/// Earlier versions accepted 64 KiB in a file, so every tag that they stored can be written.
const SUPPORTED_TAG_LINE_LENGTH: usize = 1 << 17;

/// Applies to the text of a comment in UTF-8, without the marker that [`movetext`] can put before
/// it, because an edit elsewhere can make one necessary. Earlier versions accepted 1 MiB in a file,
/// which takes up to twice the bytes in UTF-8, so every comment that they stored can be written.
pub(super) const MAX_COMMENT_LENGTH: usize = 1 << 21;

const MAX_QUOTED_CHARACTERS: usize = 40;

/// How many pieces of a game [`LeftOut`] names. It counts the rest.
const MAX_NAMED_PIECES: usize = 5;

/// Reads every game of a PGN byte source in file order and hands each entry to `each`.
/// Streams, memory stays flat.
///
/// Each entry comes with its range in the source, counted in the bytes of the source as they
/// are on disk. The range starts at the first byte of the entry and ends behind its last byte
/// that is not white space, so text that the reader skips at the end of a game belongs to that
/// game. White space and byte order marks around an entry belong to no entry.
///
/// Returns `Err` when the source fails, after every entry that was finished before the failure
/// has been handed out. Damage inside the PGN text never ends the reading. The reader buffers
/// on its own, so pass a `File` directly.
pub fn read_games<R: Read>(source: R, each: impl FnMut(Entry)) -> io::Result<()> {
    read_entries(source, each, Input::File, usize::MAX)
}

/// Reads entries like [`read_games`], but requires a final main-line result marker
/// and stops on malformed tag or comment syntax. Check each entry for move errors.
pub fn read_complete_games(source: impl Read, each: impl FnMut(Entry)) -> io::Result<()> {
    read_entries(source, each, Input::Complete, usize::MAX)
}

/// Reads a framed PGN export. A damaged tag or comment returns an error even when an
/// earlier unsupported variant move already supplied the entry's first problem.
pub fn read_export_record(source: &[u8], each: impl FnMut(Entry)) -> io::Result<()> {
    read_entries(source, each, Input::Export, usize::MAX)
}

/// Every ply, including one in a variation, costs at least a node. Stop building even
/// malformed analyses at that many moves without excluding a game that fits in memory.
const MAX_ANALYSIS_PLIES: usize = MAX_GAME_SIZE / size_of::<Node>();

/// Whether the source contains one game that [`read_single_game`] can open.
/// This can be true even when the reader skipped text. Use [`read_single_game`] to
/// inspect the omissions before editing or rewriting the game.
#[must_use]
pub fn is_single_game(source: &[u8]) -> bool {
    read_single_game(source).is_some()
}

/// One game and the report of what could not be included in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleGame {
    /// The game that can be opened and edited.
    pub game: Game,
    /// What the reader skipped in the game. Show this before replacing the source.
    pub left_out: LeftOut,
}

/// Reads one analysis, including a report of any skipped text. Returns `None` for
/// multiple games, stray text, a missing result, a [`Problem`] or a game over [`MAX_GAME_SIZE`].
/// Use [`read_games`] to also see `%` lines outside the game.
#[must_use]
pub fn read_single_game(source: &[u8]) -> Option<SingleGame> {
    read_single_game_within(source, MAX_ANALYSIS_PLIES)
}

fn read_single_game_within(source: &[u8], max_plies: usize) -> Option<SingleGame> {
    let mut single = None;
    let mut only_one = true;
    read_entries(
        source,
        |entry| match entry {
            Entry::Game {
                game,
                problem: None,
                left_out,
                ..
            } if single.is_none() => {
                single = Some(SingleGame {
                    game: *game,
                    left_out,
                });
            }
            Entry::Game { .. } | Entry::StrayText { .. } => only_one = false,
        },
        Input::Complete,
        max_plies,
    )
    .ok()?;
    single.filter(|_| only_one)
}

#[derive(Clone, Copy)]
enum Input {
    File,
    Export,
    Complete,
}

/// Writes a single game as UTF-8 PGN, including a final newline.
/// A line break (LF or CRLF) in a stored tag value becomes one space.
/// The caller separates consecutive games with a blank line. Returns an error if the tags
/// cannot reproduce the starting position, or the reader cannot retain the whole game.
pub fn write_game(game: &Game, output: impl Write) -> io::Result<()> {
    write_parts(game, output, &mut Unwritable::Refused)
}

/// Writes a single game like [`write_game`], but leaves out a tag or a comment that PGN cannot
/// hold instead of refusing the game. White space that PGN cannot hold is only changed. Returns
/// the reason why the first tag or comment was left out. Still returns an error if the tags cannot
/// reproduce the starting position or the game exceeds [`MAX_GAME_SIZE`].
pub fn write_game_partly(game: &Game, output: impl Write) -> io::Result<Option<String>> {
    let mut unwritable = Unwritable::LeftOut(None);
    write_parts(game, output, &mut unwritable)?;
    match unwritable {
        Unwritable::LeftOut(reason) => Ok(reason),
        Unwritable::Refused => Ok(None),
    }
}

/// What happens to a tag or a comment that PGN cannot hold.
enum Unwritable {
    /// The game is not written.
    Refused,
    /// The game is written without it. Keeps the first reason.
    LeftOut(Option<String>),
}

impl Unwritable {
    /// The part to write, or `None` if the game goes on without it.
    fn check<T>(&mut self, part: io::Result<T>) -> io::Result<Option<T>> {
        match (self, part) {
            (_, Ok(part)) => Ok(Some(part)),
            (Self::Refused, Err(error)) => Err(error),
            (Self::LeftOut(reason), Err(error)) => {
                reason.get_or_insert_with(|| error.to_string());
                Ok(None)
            }
        }
    }
}

fn write_parts(game: &Game, mut output: impl Write, unwritable: &mut Unwritable) -> io::Result<()> {
    if game.size() > MAX_GAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            Reason::GameTooLong.to_string(),
        ));
    }
    let actual = game.start_position();
    // Older readers could keep a line end after a backslash. Check the starting
    // position against the tags that will actually be written, including the FEN.
    let mut tags = Cow::Borrowed(game.tags());
    for (index, tag) in game.tags().iter().enumerate() {
        if tag.value.contains('\n') {
            tags.to_mut()[index].value = tag.value.replace("\r\n", " ").replace('\n', " ");
        }
    }
    // A game whose FEN tag was refused is stored without moves and with the standard position.
    let refused_fen = has_only_tags(game)
        && actual.written() == WrittenPosition::start()
        && start_position(&tags).is_none();
    if !refused_fen {
        check_start(&tags, actual)?;
    }

    let mut first = None;
    let mut written_fen = None;
    let mut fen_left_out = false;
    for tag in tags.iter() {
        let value = written_tag_value(first, &tag.name, &tag.value);
        let is_fen = tag.name == "FEN";
        let Some(value) = unwritable.check(value)? else {
            fen_left_out |= is_fen;
            continue;
        };
        writeln!(output, "[{} \"{value}\"]", tag.name)?;
        first.get_or_insert(tag.name.as_str());
        if is_fen {
            written_fen.get_or_insert(tag);
        }
    }
    if fen_left_out && !refused_fen {
        check_start(written_fen.map_or(&[], slice::from_ref), actual)?;
    }
    if first.is_some() {
        writeln!(output)?;
    }

    match game.main_line() {
        MainLine::Empty { comments } => {
            write_comments(comments, &mut output, "", " ", false, unwritable)?;
        }
        MainLine::Moves(_) => {
            write_line(game.steps(), &mut output, unwritable)?;
            output.write_all(b" ")?;
        }
    }
    writeln!(output, "{}", game.result())
}

/// Whether the game has neither a move nor a comment.
pub(super) fn has_only_tags(game: &Game) -> bool {
    matches!(game.main_line(), MainLine::Empty { comments } if comments.is_empty())
}

/// Where a game with only tags and the standard position starts if [`start_position`] corrects its
/// `FEN` tag. Earlier versions refused such a tag and stored the game like that.
pub(super) fn corrected_start(game: &Game) -> Option<ChessPosition> {
    let was_refused = has_only_tags(game)
        && game.start_position().written() == WrittenPosition::start()
        && written_position(game.tags(), &[]).is_none();
    was_refused.then(|| start_position(game.tags()))?
}

/// Lets the `FEN` tag name the start of a game that has more than tags, and returns what it said
/// if that was something else. The reader would leave out the moves behind such a tag or refuse
/// them.
pub(super) fn correct_fen(game: &mut Game) -> Option<String> {
    let tag = game.tags.iter().position(|tag| tag.name == "FEN")?;
    if has_only_tags(game) || check_start(&game.tags, game.start_position()).is_ok() {
        return None;
    }
    let start = game.start_position().written().to_string();
    Some(mem::replace(&mut game.tags[tag].value, start))
}

/// Refuses tags that do not reproduce the start position of the game.
fn check_start(tags: &[Tag], actual: &ChessPosition) -> io::Result<()> {
    let start = start_position(tags).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid FEN would discard the move text",
        )
    })?;
    if start.written() != actual.written() || start.castling_rules() != actual.castling_rules() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PGN tags do not give the game's starting position",
        ));
    }
    Ok(())
}

/// The value as it stands behind the name in a tag line, where `first` is the name of the first
/// tag of the game.
fn written_tag_value(first: Option<&str>, name: &str, value: &str) -> io::Result<String> {
    if first == Some(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "repeated first PGN tag would start a new game",
        ));
    }
    if name.trim_ascii() != name
        || name.contains(['"', ']', '\n'])
        || name.contains(MARKED_TAG_LINE)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PGN tag cannot be read back unchanged",
        ));
    }
    escaped_tag_value(name, value)
}

pub(super) fn escaped_tag_value(name: &str, value: &str) -> io::Result<String> {
    if value.contains(MARKED_TAG_LINE) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PGN tag cannot be read back unchanged",
        ));
    }
    if written_tag_length(name, value) > SUPPORTED_TAG_LINE_LENGTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("PGN tag {name} exceeds the supported UTF-8 tag length"),
        ));
    }
    Ok(value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The bytes from `[` through the closing quote of a written tag. The reader needs them in one
/// buffer. It also refuses a tag that would not fit once it is written, because Latin-1 letters
/// and lone backslashes take more bytes then.
fn written_tag_length(name: &str, value: &str) -> usize {
    let escapes = value
        .bytes()
        .filter(|byte| matches!(byte, b'\\' | b'"'))
        .count();
    name.len() + value.len() + escapes + 4
}

fn write_line(
    steps: Steps<'_>,
    output: &mut impl Write,
    unwritable: &mut Unwritable,
) -> io::Result<()> {
    let mut number_black = true;
    let mut uninterrupted = false;
    for (index, step) in steps.enumerate() {
        if index > 0 {
            output.write_all(b" ")?;
        }
        let node = step.node();
        write_comments(
            node.comments_before(),
            output,
            "",
            " ",
            uninterrupted,
            unwritable,
        )?;
        let position = step.position_before();
        if position.turn() == Color::White {
            write!(output, "{}. ", position.fullmoves())?;
        } else if number_black || !node.comments_before().is_empty() {
            write!(output, "{}... ", position.fullmoves())?;
        }
        write!(output, "{}", step.notation())?;
        for AnnotationSymbol(number) in node.annotation_symbols() {
            write!(output, " ${number}")?;
        }
        write_comments(node.comments_after(), output, " ", "", false, unwritable)?;
        for variation in step.variations() {
            output.write_all(b" (")?;
            write_line(variation, output, unwritable)?;
            output.write_all(b")")?;
        }
        uninterrupted = node.variations().is_empty();
        number_black = !uninterrupted
            || !node.comments_after().is_empty()
            || !node.annotation_symbols().is_empty();
    }
    Ok(())
}

fn write_comments(
    comments: &[String],
    output: &mut impl Write,
    before: &str,
    after: &str,
    needs_before_marker: bool,
    unwritable: &mut Unwritable,
) -> io::Result<()> {
    for comment in comments {
        let comment = match unwritable {
            Unwritable::LeftOut(_) => comment.trim(),
            Unwritable::Refused => comment,
        };
        let valid = validate_comment(comment)
            .map_err(|reason| io::Error::new(io::ErrorKind::InvalidData, reason));
        if unwritable.check(valid)?.is_some() {
            let comment = movetext(comment, needs_before_marker);
            write!(output, "{before}{{{comment}}}{after}")?;
        }
    }
    Ok(())
}

pub(super) fn validate_comment(comment: &str) -> Result<(), &'static str> {
    if comment.contains('}') || comment.trim() != comment || comment.contains(MARKED_TAG_LINE) {
        return Err("PGN comment cannot be read back unchanged");
    }
    if comment.len() > MAX_COMMENT_LENGTH {
        return Err("PGN comment exceeds 2 MiB in UTF-8");
    }
    Ok(())
}

/// One thing found in a PGN source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A game.
    Game {
        /// The number of the game in the source, counting from 1.
        number: u64,
        /// Every tag, and in each line every move before its first problem.
        game: Box<Game>,
        /// The first problem, when the game could not be read completely.
        problem: Option<Problem>,
        /// Where the game stands in the source, as [`read_games`] counts it. `None` for a game
        /// with only tags and the game that follows it, which share one tag section.
        range: Option<Range<u64>>,
        /// What the game lacks besides.
        left_out: LeftOut,
    },
    /// Text between two games that holds no tag, no move, no comment, and no result marker, or
    /// lines there that start with `%`. It is not a game.
    StrayText {
        /// The number of games before it.
        after_game: u64,
        /// Where the text stands in the source, as [`read_games`] counts it.
        range: Range<u64>,
        /// Whether the text is lines that start with `%`, which PGN sets apart for other programs.
        escaped: bool,
    },
}

/// Why a game could not be read completely. Not part of the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The number of the game in the source, counting from 1.
    pub game_number: u64,
    /// What went wrong, and where.
    pub reason: Reason,
}

/// What the reader left out of a game apart from its first problem: a line that starts with `%`,
/// a tag line without quotes, a word in the moves that is not a move, a comment behind `;` with a
/// closing brace in it, or the moves behind a further problem. A problem stands for everything
/// that it costs, except for a comment that is never closed. `Display` names the first five
/// pieces and gives the number of the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    named: Vec<Reason>,
    others: u64,
}

impl LeftOut {
    /// Whether nothing was left out.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.named.is_empty()
    }

    fn push(&mut self, reason: Reason) {
        if self.named.len() < MAX_NAMED_PIECES {
            self.named.push(reason);
        } else {
            self.others += 1;
        }
    }
}

impl fmt::Display for LeftOut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, reason) in self.named.iter().enumerate() {
            let separator = if index == 0 { "" } else { ", " };
            write!(formatter, "{separator}{reason}")?;
        }
        if self.others > 0 {
            write!(formatter, ", and {} more", self.others)?;
        }
        Ok(())
    }
}

/// What went wrong in a game. `Display` gives the text that `zobrist pgn check` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A move is not legal in its position. A null move is illegal in check.
    IllegalMove(MoveText),
    /// A move matches more than one legal move.
    AmbiguousMove(MoveText),
    /// A word that names a square or looks like castling is in no notation that the reader knows.
    UnreadableMove(MoveText),
    /// An annotation symbol came before the first move of a line.
    AnnotationWithoutMove(AnnotationSymbol),
    /// A variation came before the first move of a line, so it replaces nothing.
    VariationWithoutMove,
    /// A variation is nested inside more than [`MAX_VARIATION_DEPTH`] others.
    VariationTooDeep,
    /// The `FEN` tag cannot be read or is not a legal position. Castling rights and an en passant
    /// square that the board rules out are left out instead. The game starts from the
    /// standard position and keeps no moves. The tag stays in the tag list as written.
    InvalidFen,
    /// A tag line is longer than the reader accepts, as it stands in the source or as
    /// [`write_game`] would write it, or the source ends inside it. The game keeps its other
    /// tags.
    UnreadableTagLine,
    /// A comment is still open at the end of the source.
    UnclosedComment,
    /// A comment holds more than a mebibyte. It is not kept.
    CommentTooLong,
    /// The game takes more memory than [`MAX_GAME_SIZE`]. It keeps what came before that.
    GameTooLong,
    /// The reader passed over this text, of which it quotes no more than 40 characters.
    SkippedText(String),
}

/// A move that failed, with its place in the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveText {
    /// The move in standard notation, like `Ke3`. `0-0` in a file shows as `O-O`. An unreadable
    /// move is the word in the file.
    pub text: String,
    /// The fullmove number, like 2 in `2. Ke3`.
    pub number: NonZeroU32,
    /// The side that tried the move.
    pub side: Color,
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::IllegalMove(move_text) => write!(formatter, "illegal move {move_text}"),
            Reason::AmbiguousMove(move_text) => write!(formatter, "ambiguous move {move_text}"),
            Reason::UnreadableMove(move_text) => write!(formatter, "cannot read move {move_text}"),
            Reason::AnnotationWithoutMove(AnnotationSymbol(number)) => write!(
                formatter,
                "annotation symbol ${number} before the first move of a line"
            ),
            Reason::VariationWithoutMove => {
                formatter.write_str("variation before the first move of a line")
            }
            Reason::VariationTooDeep => write!(
                formatter,
                "variation is nested more than {MAX_VARIATION_DEPTH} deep"
            ),
            Reason::InvalidFen => formatter.write_str("FEN tag is not a legal position"),
            Reason::UnreadableTagLine => formatter.write_str("tag line is too long or not closed"),
            Reason::UnclosedComment => formatter
                .write_str("comment is not closed, the rest of the file was read as its text"),
            Reason::CommentTooLong => formatter.write_str("comment is too long to read"),
            Reason::GameTooLong => formatter.write_str("game is too long to read whole"),
            Reason::SkippedText(text) => write!(formatter, "skipped text \"{text}\""),
        }
    }
}

impl fmt::Display for MoveText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = match self.side {
            Color::White => "White's",
            Color::Black => "Black's",
        };
        write!(
            formatter,
            "\"{}\" at {side} move {}",
            self.text, self.number
        )
    }
}

/// Builds the game without what its problems cost. The result can still change after them.
struct Collector<F> {
    each: F,
    games: u64,
    phase: Phase,
    reading: Reading,
    problem: Option<Problem>,
    left_out: LeftOut,
    /// Where the last skipped text ends in the source.
    skipped_to: u64,
    result: Option<Outcome>,
    /// A lone `1/2` or `½` behind the last move so far. It is a draw if the game ends there.
    half_point: Option<&'static str>,
    invalid_ending: bool,
    /// Whether the entry holds more than words that cannot be read, so that it is a game and not
    /// stray text.
    holds_more_than_words: bool,
    comment: Vec<u8>,
    /// Repeating the first tag splits a tag section into games without separate ranges.
    start: Option<u64>,
    /// How many more moves the source may hold. `None` once it held one too many, and from
    /// then on no game grows.
    plies_left: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Moves,
    /// A problem in the open variation. The line that it replaces a move of goes on behind it.
    EndOfVariation,
    EndOfGame,
}

enum Phase {
    /// The tags so far and their size.
    Tags(Vec<Tag>, usize),
    Moves(Box<GameBuilder>),
}

impl Default for Phase {
    fn default() -> Phase {
        Phase::Tags(Vec::new(), 0)
    }
}

#[derive(Clone, Copy)]
enum MoveWord {
    Written(WrittenMove),
    Drop,
    Unreadable,
}

impl<F: FnMut(Entry)> Collector<F> {
    fn new(each: F, max_plies: usize) -> Collector<F> {
        Collector {
            each,
            games: 0,
            phase: Phase::default(),
            reading: Reading::Moves,
            problem: None,
            left_out: LeftOut::default(),
            skipped_to: 0,
            result: None,
            half_point: None,
            invalid_ending: false,
            holds_more_than_words: false,
            comment: Vec::new(),
            start: None,
            plies_left: Some(max_plies),
        }
    }

    fn unfrozen_builder(&mut self) -> Option<&mut GameBuilder> {
        match &mut self.phase {
            Phase::Moves(builder)
                if self.reading == Reading::Moves && self.plies_left.is_some() =>
            {
                Some(builder)
            }
            Phase::Moves(_) | Phase::Tags(..) => None,
        }
    }

    fn report(&mut self, reason: Reason) {
        if self.problem.is_none() {
            self.problem = Some(Problem {
                game_number: self.games + 1,
                reason,
            });
        } else {
            self.left_out.push(reason);
        }
    }

    fn end_game(&mut self, reason: Reason) {
        self.reading = Reading::EndOfGame;
        self.report(reason);
    }

    fn end_line(&mut self, reason: Reason) {
        if self.in_variation() {
            // A complete game has no broken variation.
            self.invalid_ending = true;
            self.reading = Reading::EndOfVariation;
            self.report(reason);
        } else {
            self.end_game(reason);
        }
    }

    fn skip_text(&mut self, skipped: &Skipped<'_>) {
        // The report of a problem in the moves covers what it costs.
        if matches!(self.phase, Phase::Moves(_)) && self.reading != Reading::Moves {
            return;
        }
        let continues = skipped.range.start <= self.skipped_to + 1;
        self.skipped_to = skipped.range.end;
        if continues && self.left_out.others > 0 {
            return;
        }
        if continues && let Some(Reason::SkippedText(text)) = self.left_out.named.last_mut() {
            let next = quoted(skipped.text);
            *text = quoted(format!("{text} {next}").as_bytes());
            return;
        }
        let text = quoted(skipped.text);
        self.left_out.push(Reason::SkippedText(text));
    }

    fn half_point(&mut self, text: &'static str) {
        // In a variation or behind the result it says nothing about how the game ends.
        if self.in_variation() || self.result.is_some() {
            self.skip_half_point(text);
            return;
        }
        self.leave_out_half_point();
        self.half_point = Some(text);
    }

    /// A half point in front of something else does not end the game.
    fn leave_out_half_point(&mut self) {
        if let Some(text) = self.half_point.take() {
            self.skip_half_point(text);
        }
    }

    fn skip_half_point(&mut self, text: &str) {
        if self.unfrozen_builder().is_some() {
            self.left_out.push(Reason::SkippedText(text.to_owned()));
        }
    }

    // An export is one record, so report the skipped bytes with the game. Its range
    // must still start at the same byte as when the record is appended to a file.
    fn leading_fragment(&mut self, input: Input, text: Skipped<'_>) {
        if matches!(input, Input::File) {
            self.stray_text(text.range, false);
        } else {
            self.skip_text(&text);
        }
    }

    fn stray_text(&mut self, range: Range<u64>, escaped: bool) {
        (self.each)(Entry::StrayText {
            after_game: self.games,
            range,
            escaped,
        });
    }

    /// Freezes a game that takes too much memory with what it holds.
    fn limit_size(&mut self) {
        if self
            .unfrozen_builder()
            .is_some_and(|builder| builder.size() > MAX_GAME_SIZE)
        {
            self.end_game(Reason::GameTooLong);
        }
    }

    fn start_moves(&mut self, tags: Vec<Tag>) -> GameBuilder {
        let start = start_position(&tags).unwrap_or_else(|| {
            self.end_game(Reason::InvalidFen);
            ChessPosition::default()
        });
        GameBuilder::new(tags, start)
    }

    fn unclosed_comment(&mut self, end: u64) {
        self.holds_more_than_words = true;
        let text = decode_utf8_or_latin1(&self.comment).trim().to_owned();
        if text.len() > MAX_COMMENT_LENGTH {
            self.end_line(Reason::CommentTooLong);
        } else if let Some(builder) = self.unfrozen_builder() {
            builder.comment(text);
        }
        self.report(Reason::UnclosedComment);
        self.finish(Some(end));
    }

    fn collect_comment(&mut self, bytes: &[u8]) {
        if self.unfrozen_builder().is_none() {
            return;
        }
        let mut rest = bytes;
        // Like `unix_line_ends`, but here, so that a comment with Windows line ends can be as long
        // as one without them.
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            self.comment.extend_from_slice(&rest[..end]);
            while self.comment.ends_with(b"\r") {
                self.comment.pop();
            }
            self.comment.push(b'\n');
            rest = &rest[end + 1..];
        }
        self.comment.extend_from_slice(rest);
        if self.comment.len() > MAX_COMMENT_LENGTH + LITERAL.len() {
            self.comment.clear();
            self.end_line(Reason::CommentTooLong);
        }
    }

    fn check_end(&self, input: Input) -> io::Result<()> {
        if self.plies_left.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "more moves than the ply budget allows",
            ));
        }
        if matches!(input, Input::Complete) && (self.result.is_none() || self.invalid_ending) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected one complete game with a final result on the main line",
            ));
        }
        Ok(())
    }

    fn finish(&mut self, end: Option<u64>) {
        let range = self.start.take().zip(end).map(|(start, end)| start..end);
        let mut builder = match mem::take(&mut self.phase) {
            Phase::Moves(builder) => *builder,
            Phase::Tags(tags, _) => self.start_moves(tags),
        };
        if self.reading == Reading::EndOfVariation {
            builder.end_broken_variation();
        }
        let holds_more_than_words = mem::take(&mut self.holds_more_than_words);
        let marker = self.result.take();
        let half_point = self.half_point.take();
        let draw = half_point.filter(|_| holds_more_than_words || !builder.tags.is_empty());
        let result = marker
            .or_else(|| draw.map(|_| Outcome::Draw))
            .or_else(|| result_tag(&builder.tags))
            .unwrap_or(Outcome::Unknown);
        let game = builder.finish(result);
        let problem = self.problem.take();
        self.reading = Reading::Moves;
        let left_out = mem::take(&mut self.left_out);
        self.comment.clear();
        let holds_nothing = marker.is_none()
            && problem.as_ref().is_none_or(|problem| {
                matches!(problem.reason, Reason::UnreadableMove(_)) && !holds_more_than_words
            })
            && game.tags().is_empty()
            && matches!(game.main_line(), MainLine::Empty { comments }
                if comments.is_empty() || !holds_more_than_words);
        match range {
            // An entry without a range has a tag, so it is never stray text.
            Some(range) if holds_nothing => self.stray_text(range, false),
            range => {
                self.games += 1;
                (self.each)(Entry::Game {
                    number: self.games,
                    game: Box::new(game),
                    problem,
                    range,
                    left_out,
                });
            }
        }
    }

    fn add_tag(&mut self, tag: Tag) {
        // A game without move text shares its tag section with the next game.
        if let Phase::Tags(tags, _) = &self.phase
            && tags.first().is_some_and(|first| first.name == tag.name)
        {
            self.finish(None);
        }
        if let Phase::Tags(tags, size) = &mut self.phase {
            let fitted = *size <= MAX_GAME_SIZE;
            *size += tag.size();
            if *size <= MAX_GAME_SIZE {
                tags.push(tag);
            } else if fitted {
                self.end_game(Reason::GameTooLong);
            }
        }
    }

    fn begin_moves(&mut self) {
        self.phase = match mem::take(&mut self.phase) {
            Phase::Tags(tags, _) => Phase::Moves(Box::new(self.start_moves(tags))),
            moves @ Phase::Moves(_) => moves,
        };
    }

    fn play(&mut self, word: MoveWord, quote: impl FnOnce() -> String) {
        if !self.in_variation() {
            self.leave_out_half_point();
        }
        self.invalid_ending |= self.result.is_some();
        self.plies_left = self.plies_left.and_then(|left| left.checked_sub(1));
        self.holds_more_than_words |= !matches!(word, MoveWord::Unreadable);
        let Some(builder) = self.unfrozen_builder() else {
            return;
        };
        let played = match word {
            MoveWord::Unreadable => {
                let position = builder.position();
                let (number, side) = (position.fullmoves(), position.turn());
                let text = quote();
                self.end_line(Reason::UnreadableMove(MoveText { text, number, side }));
                return;
            }

            MoveWord::Drop => Err(MoveError::IllegalMove),
            MoveWord::Written(written) => match builder.play(written) {
                Err(MoveError::IllegalMove) => builder.play(as_meant(written, builder.position())),
                played => played,
            },
        };
        if let Err(error) = played {
            let position = builder.position();
            let move_text = MoveText {
                text: quote(),
                number: position.fullmoves(),
                side: position.turn(),
            };
            self.end_line(match error {
                MoveError::IllegalMove => Reason::IllegalMove(move_text),
                MoveError::AmbiguousMove => Reason::AmbiguousMove(move_text),
            });
        }
        self.limit_size();
    }

    fn annotate(&mut self, symbol: AnnotationSymbol) {
        self.holds_more_than_words = true;
        if let Some(builder) = self.unfrozen_builder()
            && builder.annotate(symbol).is_err()
        {
            self.end_line(Reason::AnnotationWithoutMove(symbol));
        }
        self.limit_size();
    }

    /// The writer has no place for a closing brace in a comment, so the reader leaves out such
    /// a line. Without a move or a tag the lines are stray text, not a game.
    fn end_line_comment(&mut self) {
        if self.comment.contains(&b'}') {
            let text = quoted(&[b";", self.comment.as_slice()].concat());
            self.left_out.push(Reason::SkippedText(text));
            self.comment.clear();
            return;
        }
        if self.comment.trim_ascii().is_empty() {
            self.comment.clear();
            return;
        }
        let holds_more_than_words = self.holds_more_than_words;
        self.end_comment();
        self.holds_more_than_words = holds_more_than_words;
    }

    fn end_comment(&mut self) {
        self.holds_more_than_words = true;
        let comment = decode_utf8_or_latin1(&self.comment);
        let comment = comment.trim();
        // Behind a marker the text has an edge of its own, and a comment never starts with a space.
        let text = without_marker(comment);
        let marker = &comment[..comment.len() - text.len()];
        let text = text.trim_start();
        self.comment.clear();
        if text.len() > MAX_COMMENT_LENGTH {
            self.end_line(Reason::CommentTooLong);
        } else if let Some(builder) = self.unfrozen_builder() {
            builder.movetext_comment([marker, text].concat());
        }
        self.limit_size();
    }

    fn begin_variation(&mut self) -> bool {
        self.holds_more_than_words = true;
        self.invalid_ending |= self.result.is_some();
        let illegal_move = matches!(
            self.problem.as_ref().map(|problem| &problem.reason),
            Some(Reason::IllegalMove(_))
        );
        if let Some(builder) = self.unfrozen_builder() {
            let reason = match builder.begin_variation() {
                Ok(()) => return true,
                Err(VariationError::NoMove) => Reason::VariationWithoutMove,
                Err(VariationError::TooDeep) => Reason::VariationTooDeep,
            };
            self.end_line(reason);
        }
        // A discarded variation after an illegal main-line move can still precede
        // the final result of a complete game.
        self.invalid_ending |= !illegal_move && !self.in_variation();
        false
    }

    fn end_variation(&mut self) {
        self.invalid_ending |= !self.in_variation();
        if let Phase::Moves(builder) = &mut self.phase
            && self.reading != Reading::EndOfGame
        {
            if self.reading == Reading::EndOfVariation {
                builder.end_broken_variation();
            } else {
                builder.end_variation();
            }
            self.reading = Reading::Moves;
        }
    }

    fn in_variation(&self) -> bool {
        matches!(&self.phase, Phase::Moves(builder) if builder.in_variation())
    }

    fn set_result(&mut self, outcome: Outcome) {
        self.leave_out_half_point();
        self.invalid_ending |= self.result.is_some() || self.in_variation();
        self.result = Some(outcome);
    }
}

fn result_tag(tags: &[Tag]) -> Option<Outcome> {
    let tag = tags.iter().find(|tag| tag.name == "Result")?;
    tag.value.parse().ok()
}

fn start_position(tags: &[Tag]) -> Option<ChessPosition> {
    written_position(tags, &[Fault::CastlingRight, Fault::EnPassantSquare])
}

/// The start position as the tags give it, corrected only by the faults to forgive. `None` when
/// the `FEN` tag cannot be read or is not a legal position.
fn written_position(tags: &[Tag], forgiven: &[Fault]) -> Option<ChessPosition> {
    let Some(fen_tag) = tags.iter().find(|tag| tag.name == "FEN") else {
        return Some(ChessPosition::default());
    };
    let written: WrittenPosition = fen_tag.value.parse().ok()?;
    written.check(written.castling_rules(), forgiven).ok()
}

/// The notation of a move that some programs write without the letter of its piece, as in
/// `g1f3`, or with a missing or extra capture mark. A pawn move without a file stays as written,
/// because `d5` names no capture.
fn as_meant(written: WrittenMove, position: &ChessPosition) -> WrittenMove {
    let WrittenMove::Piece(parts) = written else {
        return written;
    };
    match parts {
        PieceMove {
            piece: Piece::Pawn,
            from_file: Some(file),
            from_rank: Some(rank),
            to,
            promotion,
            ..
        } => Square::at(file, rank)
            .and_then(|from| position.legal_move(from, to, promotion))
            .map_or(written, |named| WrittenMove::of(position, named)),
        PieceMove {
            piece: Piece::Pawn,
            from_file: None,
            ..
        } => written,
        _ => WrittenMove::Piece(PieceMove {
            captures: !parts.captures,
            ..parts
        }),
    }
}

/// The start of a text for a report. A control character could change the report itself.
fn quoted(bytes: &[u8]) -> String {
    let text = match str::from_utf8(bytes) {
        // The scanner can cut a letter in two.
        Err(error) if error.error_len().is_none() && bytes.len() == QUOTED_BYTES => {
            String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned()
        }
        _ => decode_utf8_or_latin1(bytes),
    };
    let text = text.trim_matches([' ', '\t', '\r', '\n']);
    let mut quoted: String = text
        .chars()
        .take(MAX_QUOTED_CHARACTERS)
        .map(|character| {
            if character.is_control() {
                char::REPLACEMENT_CHARACTER
            } else {
                character
            }
        })
        .collect();
    if text.chars().nth(MAX_QUOTED_CHARACTERS).is_some() {
        quoted.push('…');
    }
    quoted
}

fn decode_utf8_or_latin1(bytes: &[u8]) -> String {
    match str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::read_single_game_within;

    #[test]
    fn accepts_a_main_line_of_exactly_the_ply_budget_and_rejects_one_ply_more() {
        let source = b"1. e4 e5 2. Nf3 *";
        assert!(read_single_game_within(source, 3).is_some());
        assert!(read_single_game_within(source, 2).is_none());
    }

    #[test]
    fn counts_the_plies_of_variations_and_nested_variations_against_the_budget() {
        let source = b"1. e4 (1. d4 d5 (1... Nf6)) e5 *";
        assert!(read_single_game_within(source, 5).is_some());
        assert!(read_single_game_within(source, 4).is_none());
    }

    #[test]
    fn counts_no_comment_or_annotation_symbol_against_the_budget() {
        let source = b"{before} 1. e4 $1 {after} e5 {end} 1-0";
        assert!(read_single_game_within(source, 2).is_some());
        assert!(read_single_game_within(source, 1).is_none());
    }

    #[test]
    fn rejects_invalid_input_that_fits_the_budget() {
        assert!(read_single_game_within(b"1. e4 Ke3 *", 100).is_none());
        assert!(read_single_game_within(b"1. e4 e5", 100).is_none());
        assert!(read_single_game_within(b"1. e4 * 1. d4 *", 100).is_none());
        assert!(read_single_game_within(b"1. e4 {open", 100).is_none());
        assert!(read_single_game_within(b"", 100).is_none());
    }
}

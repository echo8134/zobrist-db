//! Text with letters of one to four bytes at every place where the library cuts, limits, counts
//! or compares it. A limit in bytes can fall on any byte inside a letter.

#![expect(
    clippy::unwrap_used,
    reason = "a helper that cannot read its own fixture fails the test"
)]

use std::collections::BTreeSet;
use std::io::Read;

use zobrist_core::comment::{Evaluation, MoveReadings};
use zobrist_core::editor::{AnnotationError, EditableTag, GameEditor, Place, TagError};
use zobrist_core::game::{Game, GameBuilder, MainLine, Outcome, Tag, pgn_year};
use zobrist_core::pgn::{Entry, Reason, read_games, read_single_game, write_game};
use zobrist_core::rules::{ChessPosition, Coordinates, Square, WrittenMove, WrittenPosition};
use zobrist_core::shapes::{Shapes, split};

#[path = "shared/letters.rs"]
mod letters;

use letters::{Cuts, LETTERS, ending_with, with_another_letter};

/// The most bytes of a comment in UTF-8 without a mark, and of a tag from its bracket to the closing
/// quote.
const COMMENT: usize = 2_097_152;
const TAG: usize = 131_072;
/// What the reader takes from its source at once.
const BUFFER: usize = 8192;

type Edit = fn(&mut GameEditor, &Place, &str) -> Result<(), AnnotationError>;

/// A game with one tag and one move with a comment behind it.
fn game(tag: &str, comment: &str) -> Game {
    let white = Tag {
        name: "White".to_owned(),
        value: tag.to_owned(),
    };
    let mut game = GameBuilder::new(vec![white], ChessPosition::default());
    game.play("e4".parse().unwrap()).unwrap();
    game.comment(comment.to_owned());
    game.finish(Outcome::Unknown)
}

fn written(game: &Game) -> Option<String> {
    let mut pgn = Vec::new();
    write_game(game, &mut pgn).ok()?;
    Some(String::from_utf8(pgn).unwrap())
}

#[track_caller]
fn read_written(pgn: &str) -> Game {
    let read = read_single_game(pgn.as_bytes()).unwrap();
    assert!(read.left_out.is_empty());
    read.game
}

/// The game can be written, and is the same when it is read again.
#[track_caller]
fn assert_kept(game: &Game) {
    let pgn = written(game).unwrap();
    let again = read_written(&pgn);
    assert!(again == *game, "another game of {} bytes", pgn.len());
}

/// The games with their first problem and the text that the reader passed over.
fn read(source: impl Read) -> Vec<(Game, Option<Reason>, String)> {
    let mut games = Vec::new();
    read_games(source, |entry| {
        if let Entry::Game {
            game,
            problem,
            left_out,
            ..
        } = entry
        {
            let problem = problem.map(|problem| problem.reason);
            let left_out = left_out.to_string();
            let quote = left_out.strip_prefix("skipped text \"");
            let quote = quote.and_then(|quote| quote.strip_suffix('"'));
            games.push((*game, problem, quote.unwrap_or(&left_out).to_owned()));
        }
    })
    .unwrap();
    games
}

/// The comments behind the first move.
fn comments(game: &Game) -> Vec<String> {
    let mut steps = game.steps();
    steps.next().unwrap().node().comments_after().to_vec()
}

/// Hands out a few bytes at a time.
struct Pieces<'bytes>(&'bytes [u8], usize);

impl Read for Pieces<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.1.min(buffer.len());
        self.0.read(&mut buffer[..count])
    }
}

#[test]
fn a_comment_holds_two_mebibytes_of_any_letters_and_no_byte_more() {
    let first = Place(vec![0]);
    let mut cuts = Cuts::default();
    for letter in ['x', 'é', '棋', '🙂'] {
        for length in COMMENT..=COMMENT + letter.len_utf8() {
            let text = ending_with(letter, length);
            let fits = length == COMMENT;
            if !fits {
                cuts.note(&text, COMMENT);
            }
            let accepted = if fits {
                Ok(())
            } else {
                Err(AnnotationError::InvalidComment)
            };
            let expected = if fits { vec![text.clone()] } else { Vec::new() };
            let edits: [Edit; 3] = [
                |editor, _, text| editor.set_comment(text),
                |editor, place, text| editor.set_move_comment_at(place, text),
                |editor, _, text| editor.mark_novelty(0, text),
            ];
            for edit in edits {
                let mut editor = GameEditor::new(game("", ""));
                editor.set_move_comment_at(&first, "").unwrap();
                editor.go_to(first.clone()).unwrap();
                assert_eq!(edit(&mut editor, &first, &text), accepted);
                assert!(comments(editor.game()) == expected, "{letter} {length}");
            }
            let with_comment = game("", &text);
            let pgn = written(&with_comment);
            assert_eq!(pgn.is_some(), fits, "{letter} {length}");
            if let Some(pgn) = pgn {
                let again = read_written(&pgn);
                assert!(again == with_comment, "{letter} {length}");
            }
            let source = format!("1. e4 {{{text}}} e5 *\n\n1. d4 *");
            let games = read(source.as_bytes());
            let problem = (!fits).then_some(Reason::CommentTooLong);
            assert_eq!(games[0].1, problem, "{letter} {length}");
            assert!(comments(&games[0].0) == expected, "{letter} {length}");
            assert_eq!(games[1].0.steps().next().unwrap().notation(), "d4");
        }
    }
    cuts.assert_complete();
}

#[test]
fn a_mark_takes_no_room_from_a_comment() {
    let (first, second) = (Place(vec![0]), Place(vec![0, 0]));
    for start in ["", "[%zobrist before] ", "[%zobrist literal] "] {
        for letter in ['x', 'é', '棋', '🙂'] {
            for fits in [true, false] {
                let length = COMMENT + usize::from(!fits) - start.len();
                let text = format!("{start}{}", ending_with(letter, length));
                let edits: [Edit; 4] = [
                    |editor, _, text| editor.set_comment(text),
                    |editor, _, text| editor.mark_novelty(0, text),
                    GameEditor::set_move_comment_at,
                    GameEditor::set_comment_before_at,
                ];
                for (number, edit) in edits.into_iter().enumerate() {
                    let mut editor = GameEditor::new(read_single_game(b"1. e4 e5 *").unwrap().game);
                    editor.go_to(first.clone()).unwrap();
                    let answer = edit(&mut editor, &second, &text);
                    assert_eq!(answer.is_ok(), fits, "{number} {start}{letter}");
                    assert_eq!(editor.game().counts().comments, usize::from(fits));
                    assert_kept(editor.game());
                }
            }
        }
    }
}

#[test]
fn a_comment_that_needs_a_mark_later_can_still_be_written() {
    for start in ["", "[%zobrist before] ", "[%zobrist literal] "] {
        let text = format!("{start}{}", ending_with('é', COMMENT - start.len()));
        let mark = if start.is_empty() {
            ""
        } else {
            "[%zobrist literal] "
        };
        let source = format!("1. e4 (1. d4) {{{mark}{text}}} 1... e5 *");
        let edits: [fn(&mut GameEditor, &Place) -> _; 2] =
            [GameEditor::delete_variation_at, GameEditor::promote_at];
        for edit in edits {
            let mut editor = GameEditor::new(read_single_game(source.as_bytes()).unwrap().game);
            edit(&mut editor, &Place(vec![1])).unwrap();
            assert_eq!(editor.game().counts().comments, 1);
            assert!(written(editor.game()).is_some_and(|pgn| pgn.contains(&text)));
            assert_kept(editor.game());
        }
    }
}

#[test]
fn a_comment_of_another_encoding_counts_as_it_is_written_later() {
    // Each letter takes one byte in the file and two bytes in UTF-8.
    for (count, fits) in [(COMMENT / 2, true), (COMMENT / 2 + 1, false)] {
        for (end, reason) in [("} e5 *", None), ("", Some(Reason::UnclosedComment))] {
            let source = [b"1. e4 {", &vec![0xe9; count][..], end.as_bytes()].concat();
            let (read, problem, _) = read(&source[..]).remove(0);
            let too_long = (!fits).then_some(Reason::CommentTooLong);
            assert_eq!(problem, too_long.or(reason));
            assert_eq!(read.counts().comments, usize::from(fits));
            assert_kept(&read);
        }
    }
}

#[test]
fn a_comment_that_an_evaluation_makes_too_long_is_divided() {
    let longer = Evaluation::Centipawns(-1040);
    for (before, behind) in [("", "é"), ("é", ""), ("é ", " é"), ("é", "é")] {
        let room = COMMENT - before.len() - behind.len() - "[%eval 0.3]".len();
        let fill = ending_with('é', room);
        let (before, behind) = if behind.is_empty() {
            (format!("{before}{fill}"), behind.to_owned())
        } else {
            (before.to_owned(), format!("{behind}{fill}"))
        };
        let text = format!("{before}[%eval 0.3]{behind}");
        assert_eq!(text.len(), COMMENT);
        let mut editor = GameEditor::new(game("", &text));
        editor.record_evaluations(&[Some(longer)]);
        let pieces = [before.trim(), "[%eval -10.40]", behind.trim()];
        let pieces: Vec<&str> = pieces
            .into_iter()
            .filter(|piece| !piece.is_empty())
            .collect();
        assert!(
            comments(editor.game()) == pieces,
            "{} {}",
            before.len(),
            behind.len()
        );
        assert_kept(editor.game());
    }
}

#[test]
fn a_tag_holds_the_same_number_of_bytes_of_any_letters() {
    // The bracket, the space and both quotes belong to the line.
    let room = TAG - "[White \"\"".len();
    let mut cuts = Cuts::default();
    for letter in ['x', 'é', '棋', '🙂', '"', '\\'] {
        let is_escaped = matches!(letter, '"' | '\\');
        let width = if is_escaped { 2 } else { letter.len_utf8() };
        for length in room..=room + width {
            let mut value = "x".repeat(length % width);
            value.extend(std::iter::repeat_n(letter, length / width));
            let fits = length == room;
            if !fits && !is_escaped {
                cuts.note(&value, room);
            }
            let mut editor = GameEditor::new(game("Ada", "good"));
            let expected = if fits {
                Ok(())
            } else {
                Err(TagError::UnwritableValue)
            };
            assert_eq!(editor.set_tag(EditableTag::White, &value), expected);
            let kept = if fits { value.as_str() } else { "Ada" };
            assert!(
                editor.game().tag("White") == Some(kept),
                "{letter} {length}"
            );

            let pgn = written(&game(&value, "good"));
            assert_eq!(pgn.is_some(), fits, "{letter} {length}");
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            let source = format!("[White \"{escaped}\"]\n[Black \"Zoë\"]\n\n1. e4 {{good}} *\n");
            if let Some(pgn) = pgn {
                let expected = source.replace("[Black \"Zoë\"]\n", "");
                assert!(pgn == expected, "{letter} {length}");
            }
            let (read, problem, _) = read(source.as_bytes()).remove(0);
            assert!(read.tag("White") == fits.then_some(&value), "{fits}");
            assert_eq!(read.tag("Black"), Some("Zoë"));
            assert_eq!(problem, (!fits).then_some(Reason::UnreadableTagLine));
        }
    }
    cuts.assert_complete();
}

#[test]
fn a_tag_of_another_encoding_counts_as_it_is_written_later() {
    // Each letter takes one byte in the file and two bytes in UTF-8.
    let most = (TAG - "[White \"\"".len()) / 2;
    for (count, fits) in [(most, true), (most + 1, false)] {
        let source = [b"[White \"", &vec![0xe9; count][..], b"\"]\n\n1. e4 *\n"].concat();
        let (read, problem, _) = read(&source[..]).remove(0);
        let value = "é".repeat(count);
        assert!(read.tag("White") == fits.then_some(&value), "{fits}");
        assert_eq!(problem, (!fits).then_some(Reason::UnreadableTagLine));
        assert_eq!(written(&read).unwrap().contains(&value), fits);
    }
}

#[test]
fn a_report_quotes_forty_letters_of_any_length() {
    let mut cuts = Cuts::default();
    for letter in LETTERS {
        for ones in 0..4 {
            for count in [
                0, 1, 2, 7, 8, 9, 10, 31, 36, 37, 38, 39, 40, 41, 42, 54, 55, 82, 200,
            ] {
                // A word with a tilde is no move.
                let word = format!("~{}{}", "x".repeat(ones), letter.to_string().repeat(count));
                // The reader keeps the start of a long text, and that can end inside a letter.
                if word.len() > 164 {
                    cuts.note(&word, 164);
                }
                let mut quote: String = word.chars().take(40).collect();
                if word.chars().count() > 40 {
                    quote.push('…');
                }
                let source = format!("1. e4 {word} e5 2. Nf3 *");
                let (read, problem, left_out) = read(source.as_bytes()).remove(0);
                assert_eq!((problem, left_out), (None, quote), "{word}");
                assert_eq!(read.steps().count(), 3, "{word}");
            }
        }
    }
    cuts.assert_complete();
}

#[test]
fn letters_across_two_readings_of_the_source_stay_whole() {
    let mut cuts = Cuts::default();
    for letter in LETTERS {
        let text = format!("a{}[b", letter.to_string().repeat(5));
        for (before, behind) in [
            ("1. e4 {", "} *"),
            ("1. e4 ;", "\n*"),
            ("[White \"", "\"]\n\n1. e4 *"),
            ("1. e4 ~", " *"),
        ] {
            for start in BUFFER - text.len() - before.len() - 2..BUFFER - before.len() + 2 {
                let source = format!("{}{before}{text}{behind}", " ".repeat(start));
                if (source.find(&text).unwrap()..source.find("[b").unwrap()).contains(&BUFFER) {
                    cuts.note(&source, BUFFER);
                }
                let (read, problem, left_out) = read(source.as_bytes()).remove(0);
                assert_eq!(problem, None, "{text} {before}");
                let found = match before {
                    "[White \"" => read.tag("White").unwrap().to_owned(),
                    "1. e4 ~" => left_out.strip_prefix('~').unwrap().to_owned(),
                    _ => comments(&read).concat(),
                };
                assert_eq!(found, text, "{before}");
            }
            for size in 1..=5 {
                let source = format!("{before}{text}{behind}");
                let pieces = read(Pieces(source.as_bytes(), size));
                assert_eq!(pieces, read(source.as_bytes()), "{source} {size}");
            }
        }
    }
    cuts.assert_complete();
}

#[test]
fn a_byte_order_mark_begins_the_next_file_wherever_the_first_one_ends() {
    let mut cuts = BTreeSet::new();
    for end in [
        "1. e4 ~棋",
        "1. e4 ;é",
        "1. e4\n%🙂",
        "1. e4 $1",
        "1. e4 {é}",
        "1. e4 *",
        "[White \"Ada\"]\n\n1. e4",
        "[White \"Ada\"] é",
    ] {
        for start in BUFFER - end.len() - 5..=BUFFER - end.len() {
            let source = " ".repeat(start) + end + "\u{feff}[White \"Zoë\"]\n\n1. d4 *";
            cuts.insert(BUFFER - start - end.len());
            let games = read(source.as_bytes());
            let whites: Vec<_> = games.iter().map(|(game, ..)| game.tag("White")).collect();
            let ada = end.contains("Ada").then_some("Ada");
            assert_eq!(whites, [ada, Some("Zoë")], "{end}");
            assert_eq!(games[1].0.steps().next().unwrap().notation(), "d4");
        }
    }
    assert_eq!(cuts, (0..=5).collect());
}

#[test]
fn only_tag_line_breaks_change_when_written() {
    let spaces = [
        " ", "\t", "\n", "\r", "\u{a0}", "\u{85}", "\u{2003}", "\u{3000}",
    ];
    let marks = ["\u{feff}", "\u{200b}", "", "[", "%", ";", "\u{feff}["];
    let letters = LETTERS.map(String::from);
    let parts = letters
        .iter()
        .map(String::as_str)
        .chain(spaces)
        .chain(marks);
    let parts: Vec<&str> = parts.collect();
    let mut refused = BTreeSet::new();
    for first in &parts {
        for middle in ["", "é", "x y"] {
            for last in &parts {
                let text = format!("{first}{middle}{last}");
                let has_mark = text.contains("\u{feff}[");
                let blank = |letter: Option<char>| letter.is_some_and(char::is_whitespace);
                let trimmed = blank(text.chars().next()) || blank(text.chars().last());
                for (tag, comment, is_refused) in [
                    (text.as_str(), "", has_mark),
                    ("", text.as_str(), has_mark || trimmed),
                ] {
                    let original = game(tag, comment);
                    let pgn = written(&original);
                    assert_eq!(pgn.is_none(), is_refused, "{tag:?} {comment:?}");
                    if let Some(pgn) = pgn {
                        let again = read_written(&pgn);
                        let expected = game(&tag.replace("\r\n", " ").replace('\n', " "), comment);
                        assert_eq!(again, expected, "{tag:?} {comment:?}");
                    }
                    refused.insert((tag.is_empty(), is_refused));
                }
                // The editor takes the white space away and then agrees with the writer.
                let mut editor = GameEditor::new(game("", "old"));
                editor.forward();
                let kept = text.trim();
                let answer = editor.set_comment(&text);
                assert_eq!(answer.is_err(), kept.contains("\u{feff}["), "{text:?}");
                let expected = match (answer, kept) {
                    (Err(_), _) => vec!["old".to_owned()],
                    (Ok(()), "") => Vec::new(),
                    (Ok(()), kept) => vec![kept.to_owned()],
                };
                assert_eq!(comments(editor.game()), expected, "{text:?}");
                let pgn = written(editor.game()).unwrap();
                let again = read_written(&pgn);
                assert_eq!(&again, editor.game(), "{text:?}");
            }
        }
    }
    assert_eq!(refused.len(), 4);
}

#[test]
fn a_command_with_one_wrong_letter_stays_text() {
    for command in [
        "[%clk 1:02:03]",
        "[%emt 0:00:59.5]",
        "[%eval -1.25,20]",
        "[%eval #-3]",
        "[%csl Ge4,Rd5]",
        "[%cal Ge2e4,Yh8a1]",
    ] {
        let mut readings = MoveReadings::default();
        assert_eq!(readings.read_comment(command), "");
        for (_, wrong) in with_another_letter(command) {
            let mut readings = MoveReadings::default();
            assert_eq!(readings.read_comment(&wrong), wrong);
            assert_eq!(readings, MoveReadings::default(), "{wrong}");
            assert_eq!(split(&wrong), (wrong.clone(), Shapes::default()));
        }
    }
}

#[test]
fn a_command_between_any_letters_is_found_and_replaced() {
    let place = Place(vec![0]);
    for first in LETTERS {
        for last in LETTERS {
            let mut editor = GameEditor::new(game("", &format!("{first}[%clk 1:02:03]{last}")));
            editor.forward();
            assert_eq!(editor.comment().0, format!("{first} {last}"));
            editor.set_move_times_at(&place, "0:05:07", "").unwrap();
            let changed = format!("{first}[%clk 0:05:07]{last}");
            assert_eq!(comments(editor.game()), [changed]);
            editor.set_move_times_at(&place, "", "").unwrap();
            assert_eq!(comments(editor.game()), [format!("{first} {last}")]);
        }
    }
}

#[test]
fn a_date_or_time_with_one_wrong_letter_is_refused() {
    let citation = |date: &str| {
        let tags = [("White", "Ada"), ("Black", "Zoë"), ("Date", date)];
        let tags = tags.map(|(name, value)| Tag {
            name: name.to_owned(),
            value: value.to_owned(),
        });
        let game = GameBuilder::new(tags.to_vec(), ChessPosition::default());
        game.finish(Outcome::Unknown).citation()
    };
    assert_eq!(citation("1999.12.31"), "Ada – Zoë, 1999.12.31");
    // Some of these have ten bytes, like a day.
    let dates = ["1999.12.31", "1999.12.3", "1999.12.", "1999.1."];
    for (index, wrong) in dates.into_iter().flat_map(with_another_letter) {
        let mut editor = GameEditor::new(game("Ada", "good"));
        let answer = editor.set_tag(EditableTag::Date, &wrong);
        assert_eq!(answer, Err(TagError::InvalidDate), "{wrong}");
        // The year stands alone only if the letter comes behind the dot that ends it.
        let year = (index > 4).then_some(1999);
        assert_eq!(pgn_year(&wrong), year, "{wrong}");
        let year = year.map_or("", |_| ", 1999");
        assert_eq!(citation(&wrong), format!("Ada – Zoë{year}"), "{wrong}");
    }
    for (_, wrong) in ["1:02:03", "90:00"]
        .into_iter()
        .flat_map(with_another_letter)
    {
        let mut editor = GameEditor::new(game("Ada", "good"));
        let answer = editor.set_move_times_at(&Place(vec![0]), &wrong, "");
        assert_eq!(answer, Err(AnnotationError::InvalidComment), "{wrong}");
        assert_eq!(comments(editor.game()), ["good"]);
    }
}

#[test]
fn a_move_or_position_with_one_wrong_letter_is_refused() {
    for (_, wrong) in with_another_letter("e2e4").chain(with_another_letter("e7e8q")) {
        assert!(wrong.parse::<Coordinates>().is_err(), "{wrong}");
    }
    for (_, wrong) in with_another_letter("e4") {
        assert!(wrong.parse::<Square>().is_err(), "{wrong}");
    }
    for text in ["Nf3", "R1a3", "O-O-O", "e8=Q", "exd5"] {
        let wrong = with_another_letter(text).filter(|(_, wrong)| !wrong.is_ascii());
        for (_, wrong) in wrong {
            assert!(wrong.parse::<WrittenMove>().is_err(), "{wrong}");
        }
    }
    let fen = "r3k2r/8/8/3pP3/8/8/8/R3K2R w KQkq d6 0 12";
    assert!(fen.parse::<WrittenPosition>().is_ok());
    for (_, wrong) in with_another_letter(fen) {
        assert!(wrong.parse::<WrittenPosition>().is_err(), "{wrong}");
    }
}

#[test]
fn a_byte_that_is_no_utf8_is_one_letter_of_latin_1() {
    for byte in 0x80..=0xff_u8 {
        let letter = char::from(byte);
        let source = [
            b"[White \"a",
            &[byte][..],
            b"b\"]\n\n1. e4 {c",
            &[byte],
            b"d} ~",
            &[byte],
        ];
        let source = [&source.concat()[..], b"e *"].concat();
        let (read, problem, left_out) = read(&source[..]).remove(0);
        assert_eq!(problem, None);
        assert_eq!(read.tag("White"), Some(format!("a{letter}b").as_str()));
        assert_eq!(comments(&read), [format!("c{letter}d")]);
        // A report shows no control characters.
        let shown = if letter.is_control() {
            '\u{fffd}'
        } else {
            letter
        };
        assert_eq!(left_out, format!("~{shown}e"));
    }
    let empty = read(&b"{} *"[..]).remove(0).0;
    assert!(matches!(empty.main_line(), MainLine::Empty { comments } if comments == &[""]));
}

//! Recovery and notation checks for the native PGN reader.

use std::io;

use zobrist_core::game::{AnnotationSymbol, Outcome};
use zobrist_core::pgn::{self, Entry, Problem, Reason};

fn read(source: &[u8]) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    pgn::read_games(source, |entry| entries.push(entry))?;
    Ok(entries)
}

#[test]
fn preserves_escaped_backslashes_before_a_quote() {
    let source = br#"[Event "a\\\"b"] 1. e4 *"#;
    let game = pgn::read_single_game(source).unwrap();
    assert_eq!(game.tag("Event"), Some(r#"a\"b"#));
}

#[test]
fn reads_a_complete_game_even_when_an_illegal_move_precedes_a_variation() {
    let mut entries = Vec::new();
    pgn::read_complete_games(&b"1. e4 Ke3 (1... e5) 1-0"[..], |entry| entries.push(entry)).unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { game, problem: Some(problem), .. }]
        if game.result() == Outcome::WhiteWin
            && problem.reason.to_string() == "illegal move \"Ke3\" at Black's move 1"
    ));
}

#[test]
fn rejects_an_open_comment_inside_a_discarded_variation() {
    let source = b"1. e4 Ke3 (1... e5 {";
    let error = pgn::read_export_record(source, |_| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "unterminated comment");
}

#[test]
fn reads_castling_with_check_without_skipping_text() {
    let entries = read(b"[FEN \"5k2/8/8/8/8/8/8/4K2R w K - 0 1\"] 1. 0-0+ *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { game, problem: None, skips_text: false, .. }]
        if game.steps().count() == 1
    ));
}

#[test]
fn reports_an_annotation_on_the_tag_line_before_the_first_move() {
    let entries = read(b"[Event \"A\"] $1").unwrap();
    assert!(matches!(
        entries.as_slice(),
        [Entry::Game {
            problem: Some(Problem {
                reason: Reason::AnnotationWithoutMove(AnnotationSymbol(1)),
                ..
            }),
            ..
        }]
    ));
}

#[test]
fn quotes_the_pawn_drop_as_written() {
    let entries = read(b"1. P@a3 *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { problem: Some(problem), .. }]
        if problem.reason.to_string() == "illegal move \"P@a3\" at White's move 1"
    ));
}

#[test]
fn keeps_an_unreadable_move_and_a_final_open_brace_as_a_game() {
    let entries = read(b"Cf3 {").unwrap();
    assert!(
        matches!(entries.as_slice(), [Entry::Game { problem: Some(Problem { reason: Reason::UnreadableMove(_), .. }), range: Some(range), .. }] if *range == (0..5))
    );
}

#[test]
fn hands_out_a_complete_game_before_a_source_failure_in_the_next_one() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("lost connection"))
        }
    }

    let source = io::Read::chain(&b"1. e4 *\n\n1. d4"[..], Broken);
    let mut entries = Vec::new();
    let error = pgn::read_games(source, |entry| entries.push(entry)).unwrap_err();
    assert_eq!(error.to_string(), "lost connection");
    assert!(
        matches!(entries.as_slice(), [Entry::Game { range: Some(range), problem: None, .. }] if *range == (0..7))
    );
}

#[test]
fn does_not_treat_a_partial_draw_as_skipped_text_or_a_complete_result() {
    let source = b"1. e4 e5 *\n\n[Event \"Second\"]\n1. Nf3 Nf6 1/2-1";
    let entries = read(source).unwrap();
    assert!(matches!(entries.as_slice(),
        [_, Entry::Game { game, problem: None, skips_text: false, .. }]
        if game.result() == Outcome::Unknown && game.steps().count() == 2
    ));
    assert!(pgn::read_complete_games(&source[..], |_| {}).is_err());
}

#[test]
fn reads_long_castling_with_unicode_dashes() {
    let source = "[FEN \"4k3/8/8/8/8/8/8/R3K3 w Q - 0 1\"] 1. 0–0—0 *";
    let game = pgn::read_single_game(source.as_bytes()).unwrap();
    assert_eq!(game.steps().next().unwrap().notation(), "O-O-O");
}

#[test]
fn skips_a_broken_symbol_as_a_whole_word() {
    let entries = read(b"1. e4 $12e5 *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { game, problem: None, skips_text: true, .. }]
        if game.steps().count() == 1
    ));
}

#[test]
fn reports_a_drop_with_check_as_illegal() {
    let entries = read(b"1. N@a4+ *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { problem: Some(problem), .. }]
        if problem.reason.to_string() == "illegal move \"N@a4+\" at White's move 1"
    ));
}

#[test]
fn a_tag_closed_by_a_newline_leaves_a_bracket_on_the_next_line_as_text() {
    let entries = read(b"[Event \"A\n]\n[White \"B\"]\n\n1. e4 *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { skips_text: true, .. }, Entry::Game { game, skips_text: false, .. }]
        if game.tag("White") == Some("B")
    ));
}

#[test]
fn keeps_a_symbol_with_many_leading_zeroes_across_buffer_refills() {
    struct SingleBytes<'a>(&'a [u8]);
    impl io::Read for SingleBytes<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.0.read(&mut out[..1])
        }
    }

    let source = b"1. e4 $0000000000000000000000000000000000000000000001 *";
    let mut entries = Vec::new();
    pgn::read_games(SingleBytes(source), |entry| entries.push(entry)).unwrap();
    assert_eq!(entries, read(source).unwrap());
    assert!(matches!(entries.as_slice(),
        [Entry::Game { game, problem: None, skips_text: false, .. }]
        if game.steps().next().unwrap().node().annotation_symbols() == [AnnotationSymbol(1)]
    ));
}

#[test]
fn does_not_take_a_result_out_of_a_broken_word_or_number() {
    for suffix in ["c0-1", "b1-0", "\\1/2-1/2", "71/2-1/2"] {
        let source = format!("1. d4 e5 2. dxe5 {suffix}");
        let entries = read(source.as_bytes()).unwrap();
        assert!(
            matches!(entries.as_slice(),
                [Entry::Game { game, problem: None, .. }]
                if game.result() == Outcome::Unknown && game.steps().count() == 3
            ),
            "{suffix}"
        );
        assert!(
            pgn::read_complete_games(source.as_bytes(), |_| {}).is_err(),
            "{suffix}"
        );
    }
}

#[test]
fn form_feed_is_part_of_the_source_range() {
    let entries = read(b"\x0c e4 * \x0c").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { range: Some(range), skips_text: true, .. }] if *range == (0..8)
    ));
}

#[test]
fn a_leading_zero_does_not_hide_a_result() {
    for (marker, expected) in [
        ("00-1", Outcome::BlackWin),
        ("01-0", Outcome::WhiteWin),
        ("01/2-1/2", Outcome::Draw),
    ] {
        let source = format!("1. e4 {marker}");
        assert_eq!(
            pgn::read_single_game(source.as_bytes()).unwrap().result(),
            expected
        );
    }
}

#[test]
fn a_broken_tag_name_can_end_with_a_bracket_on_the_next_line() {
    let entries = read(b"[Event A\n  ]\n[White \"B\"] *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { game, skips_text: true, .. }] if game.tag("White") == Some("B")
    ));
}

#[test]
fn ignores_percent_lines_between_tags_even_after_a_missing_quote() {
    for source in [
        "[Event \"A\n%ignore\n[White \"B\"] *",
        "[Event \"A\"]\n  %ignore\n[White \"B\"] *",
    ] {
        let entries = read(source.as_bytes()).unwrap();
        assert!(matches!(entries.as_slice(),
            [Entry::Game { game, skips_text: true, .. }]
                if game.tag("Event") == Some("A") && game.tag("White") == Some("B")
        ));
    }
}

#[test]
fn an_unterminated_tag_ends_the_preceding_skipped_text() {
    let entries = read(b"[Event \"A\"]\n%ignore\n[White \"B").unwrap();
    assert!(matches!(
        entries.as_slice(),
        [Entry::Game {
            skips_text: false,
            problem: Some(Problem {
                reason: Reason::UnreadableTagLine,
                ..
            }),
            ..
        }]
    ));
}

#[test]
fn a_broken_variation_cannot_supply_a_complete_game() {
    for text in ["1. (d4) *", "1. Cf3 (d4) *", "1. e4 (d4 Ke3) *"] {
        assert_eq!(
            pgn::read_complete_games(text.as_bytes(), |_| {})
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
            "{text}"
        );
    }
}

#[test]
fn a_marked_tag_line_ends_a_line_comment_or_annotation() {
    for ending in [";ignored", "$1", "%ignored"] {
        let text = format!("1. e4\n{ending}\u{feff}[Event \"B\"] *");
        let entries = read(text.as_bytes()).unwrap();
        assert!(matches!(entries.as_slice(),
            [Entry::Game { range: Some(first), .. }, Entry::Game { game, range: Some(second), .. }]
                if first.end == 6 + ending.len() as u64 && second.start == first.end + 3 && game.tag("Event") == Some("B")
        ));
    }
}

#[test]
fn does_not_take_castling_or_a_move_from_a_broken_number() {
    for word in ["10-0", "101-0", "31-e5", "31-daga2", "71/2-1/2"] {
        let source = format!("1. e4 {word} *");
        let game = pgn::read_single_game(source.as_bytes()).unwrap();
        assert_eq!(game.steps().count(), 1, "{word}");
    }
}

#[test]
fn a_lowercase_b_right_after_a_square_is_a_file() {
    let entries = read(b"1. h8b *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { problem: Some(Problem {reason: Reason::UnreadableMove(text), ..}), .. }]
            if text.text == "h8b"
    ));
}

#[test]
fn a_second_bracket_after_an_unquoted_tag_stays_in_the_tag_section() {
    let entries = read(b"[Event A]]\n[White \"B\"] *").unwrap();
    assert!(matches!(entries.as_slice(),
        [Entry::Game { game, skips_text: true, .. }] if game.tag("White") == Some("B")
    ));
}

#[test]
fn a_mark_before_a_tag_acts_as_a_line_break_even_inside_text() {
    let text = "[Event \"A\u{feff}[White \"B\"] 1. e4 {one\u{feff}[two} *";
    let game = pgn::read_single_game(text.as_bytes()).unwrap();
    assert_eq!(game.tag("Event"), Some("A"));
    assert_eq!(game.tag("White"), Some("B"));
    assert_eq!(
        game.steps().next().unwrap().node().comments_after(),
        ["one\n[two"]
    );
}

#[test]
fn the_half_point_of_a_damaged_score_does_not_count_as_skipped_text() {
    for word in ["71/2-1/2", "1/2-91/2"] {
        let source = format!("1. e4 {word}");
        let entries = read(source.as_bytes()).unwrap();
        assert!(
            matches!(entries.as_slice(),
                [Entry::Game { game, skips_text: false, .. }] if game.result() == Outcome::Unknown
            ),
            "{word}"
        );
    }
}

#[test]
fn marks_a_stray_slash_in_a_broken_score() {
    for word in ["11/2-/2", "21/2-1/"] {
        let source = format!("1. e4 {word}");
        let entries = read(source.as_bytes()).unwrap();
        assert!(
            matches!(entries.as_slice(),
                [Entry::Game { game, skips_text: true, .. }] if game.result() == Outcome::Unknown
            ),
            "{word}"
        );
    }
}

#[test]
fn preserves_the_skipped_mark_for_mate_and_long_castling_in_digits() {
    for word in ["0-0#", "0-0-0+", "0-0-0#"] {
        let source = format!("1. {word} *");
        let entries = read(source.as_bytes()).unwrap();
        assert!(
            matches!(
                entries.as_slice(),
                [Entry::Game {
                    skips_text: true,
                    problem: Some(Problem {
                        reason: Reason::IllegalMove(_),
                        ..
                    }),
                    ..
                }]
            ),
            "{word}"
        );
    }
}

#[test]
fn a_mark_at_the_start_of_a_comment_line_adds_no_second_line_break() {
    let source = "e4 {one\n\u{feff}[two} *";
    let game = pgn::read_single_game(source.as_bytes()).unwrap();
    assert_eq!(
        game.steps().next().unwrap().node().comments_after(),
        ["one\n[two"]
    );
}

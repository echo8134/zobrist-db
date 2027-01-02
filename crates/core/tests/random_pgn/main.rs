//! Reads random PGN texts, writes every game in them and reads it again. Nothing may be lost or
//! changed on the way, however damaged the text is.
//!
//! A failure names its seed and a shortened text that still shows it. These variables repeat it
//! or try other texts:
//!
//! ```text
//! RANDOM_PGN_SEED=17 RANDOM_PGN_TEXTS=1 cargo test -p zobrist-core --test random_pgn
//! ```

#![expect(
    clippy::unwrap_used,
    reason = "a source in memory cannot fail, and the numbers are small"
)]

use std::env;
use std::panic::{AssertUnwindSafe, catch_unwind};

use checks::{Fault, KINDS, Tally};
use random::Random;

mod checks;
#[path = "../shared/random.rs"]
mod random;
mod texts;

const TEXTS: u64 = 20_000;

fn fault(text: &[u8], tally: &mut Tally) -> Option<Fault> {
    let checked = catch_unwind(AssertUnwindSafe(|| checks::check(text, tally)));
    let panic = ("a panic, which is printed above", String::new());
    checked.unwrap_or(Err(panic)).err()
}

/// Leaves out bytes as long as the text still shows the same fault.
fn reduced(mut text: Vec<u8>, what: &str) -> Vec<u8> {
    let mut length = text.len().div_ceil(2);
    while length > 0 {
        let mut start = 0;
        while start < text.len() {
            let mut shorter = text.clone();
            shorter.drain(start..text.len().min(start + length));
            if fault(&shorter, &mut Tally::new()).is_some_and(|(found, _)| found == what) {
                text = shorter;
            } else {
                start += length;
            }
        }
        length /= 2;
    }
    text
}

fn number(name: &str, usual: u64) -> u64 {
    env::var(name).map_or(usual, |value| value.parse().unwrap())
}

#[test]
fn games_in_random_texts_are_written_and_read_again_unchanged() {
    let first = number("RANDOM_PGN_SEED", 1);
    let count = number("RANDOM_PGN_TEXTS", TEXTS);
    assert!(count > 0, "RANDOM_PGN_TEXTS=0 would check nothing");
    let mut tally = Tally::new();
    for seed in (0..count).map(|step| first.wrapping_add(step)) {
        let text = texts::text(&mut Random(seed));
        let report = fault(&text, &mut tally).map(|(what, _)| {
            let text = reduced(text, what);
            let details = fault(&text, &mut Tally::new()).map(|(_, details)| details);
            format!(
                "{what}\ntext: b\"{}\"\n{}",
                text.escape_ascii(),
                details.unwrap_or_default()
            )
        });
        assert!(
            report.is_none(),
            "seed {seed}, repeat it with RANDOM_PGN_SEED={seed} RANDOM_PGN_TEXTS=1\n{}",
            report.unwrap_or_default()
        );
    }
    // With fewer texts than usual, a kind can be missing.
    if count >= TEXTS {
        let missing = KINDS.iter().filter(|kind| !tally.contains_key(*kind));
        let missing: Vec<_> = missing.collect();
        assert!(
            missing.is_empty(),
            "{missing:?} never came up in {tally:#?}"
        );
    }
}

/// The random texts reach these cases only now and then. Here each one is certain.
#[test]
fn a_tag_that_is_cut_off_behind_a_backslash_ends_with_its_line() {
    for (text, value) in [
        (&b"[\"\\\n\n"[..], "\\"),
        (b"[White \"A\\\n\n1. e4 *\n", "A\\"),
        (b"[White \"A\\\r\n\r\n1. e4 *\r\n", "A\\"),
    ] {
        let shown = text.escape_ascii();
        let fault = checks::check(text, &mut Tally::new());
        assert_eq!(fault, Ok(()), "{shown}");
        assert_eq!(
            checks::first_tag_value(text).as_deref(),
            Some(value),
            "{shown}"
        );
    }
}

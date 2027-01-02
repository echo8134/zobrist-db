//! A reference database that is built from PGN exports which name their source and licence.

use std::path::PathBuf;
use std::{env, fs, io, process, slice};

use zobrist_store::{Database, build_reference};

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-reference-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }

    fn file(&self, name: &str, games: &[String]) -> io::Result<PathBuf> {
        let path = self.0.join(name);
        fs::write(&path, games.concat())?;
        Ok(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// One game of an export, with every tag that a reference needs. `Event` comes first, because a
/// second tag with the name of the first one would start a new game.
fn record(number: u32, moves: &str) -> String {
    let url = format!("https://example.org/{number}");
    let tags = [
        ("Event", "Reference"),
        ("Result", "1-0"),
        ("GameURL", &url),
        ("Source", "generated"),
        ("SourceURL", "https://example.org"),
        ("License", "CC0"),
        ("LicenseURL", "https://example.org/license"),
    ];
    let tags = tags.map(|(name, value)| format!("[{name} \"{value}\"]\n"));
    format!("{}\n{moves} 1-0\n\n", tags.concat())
}

#[test]
fn a_reference_holds_every_game_once_and_counts_identical_copies() -> io::Result<()> {
    let directory = Directory::new("copies")?;
    let games = [record(1, "1. e4"), record(2, "1. d4"), record(3, "1. c4")];
    let first = directory.file("first.pgn", &games[..2])?;
    let second = directory.file("second.pgn", &games[1..])?;
    // A copy is the same game, however its text is spaced.
    let spaced = directory.file("spaced.pgn", &[record(1, "1.e4  ")])?;
    let reference = directory.0.join("reference.zobrist");
    assert_eq!(
        build_reference(&[first, second, spaced], &reference)?,
        (3, 2)
    );
    assert_eq!(Database::open(&reference).unwrap().game_count(), 3);
    Ok(())
}

#[test]
fn a_refused_export_names_its_file_and_game_and_leaves_no_reference() -> io::Result<()> {
    let directory = Directory::new("refused")?;
    let known = record(2, "1. d4 {solid} d5");
    let good = directory.file("good.pgn", &[record(1, "1. e4"), known.clone()])?;
    let unlicensed = record(5, "1. c4").replace("[License \"CC0\"]\n", "");
    let unfinished = "[White \"Ada\"]\n\n1. e4 e5\n".to_owned();
    let lost = record(3, "1. e4").replace("[Result \"1-0\"]", "[Result \"0-1\"]");
    let open = record(3, "1. e4").replace("1-0", "*");
    for (name, games, expected) in [
        (
            "licence.pgn",
            vec![record(3, "1. e4"), record(4, "1. d4"), unlicensed],
            "at game 3: expected one nonempty License tag",
        ),
        (
            "changed.pgn",
            vec![record(3, "1. e4"), record(2, "1. d4 {solid} Nf6")],
            "at game 2: conflict for GameURL https://example.org/2",
        ),
        (
            "relicensed.pgn",
            vec![known.replace("CC0", "CC BY")],
            "at game 1: conflict for GameURL https://example.org/2",
        ),
        (
            "commented.pgn",
            vec![known.replace("solid", "sound")],
            "at game 1: conflict for GameURL https://example.org/2",
        ),
        (
            "result.pgn",
            vec![lost],
            "at game 1: expected a finished game with matching Result",
        ),
        (
            "open.pgn",
            vec![open],
            "at game 1: expected a finished game with matching Result",
        ),
        (
            "pass.pgn",
            vec![record(3, "1. e4 --")],
            "at game 1: null move in main line",
        ),
        (
            "word.pgn",
            vec![record(3, "1. e4 +/-")],
            "at game 1: game 1 (? - ?): skipped text \"+/-\"",
        ),
        (
            "notes.pgn",
            vec![record(3, "1. e4"), "my old notes\n\n".to_owned()],
            "at game 2: expected one complete game with a final result on the main line",
        ),
        (
            "unfinished.pgn",
            vec![record(3, "1. e4"), record(4, "1. d4"), unfinished],
            "at game 3: expected one complete game with a final result on the main line",
        ),
        (
            "comment.pgn",
            vec![record(3, "1. e4"), record(4, "1. d4 {open")],
            "at game 2: unterminated comment",
        ),
        (
            "illegal.pgn",
            vec![record(3, "1. e4"), record(4, "1. Ke2")],
            "at game 2: game 2 (? - ?): illegal move \"Ke2\" at White's move 1, 0 moves kept",
        ),
        (
            "moves.pgn",
            vec![record(3, "")],
            "at game 1: game has no moves",
        ),
        ("empty.pgn", Vec::new(), "is empty"),
    ] {
        let export = directory.file(name, &games)?;
        let reference = directory.0.join("reference.zobrist");
        let error = build_reference(&[good.clone(), export.clone()], &reference).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("{} {expected}", export.display())
        );
        assert!(!reference.try_exists()?, "{name}");
    }
    Ok(())
}

#[test]
fn a_reference_needs_each_of_its_tags_once_and_with_a_value() -> io::Result<()> {
    let directory = Directory::new("tags")?;
    let reference = directory.0.join("reference.zobrist");
    let game = record(1, "1. e4");
    for name in [
        "Result",
        "GameURL",
        "Source",
        "SourceURL",
        "License",
        "LicenseURL",
    ] {
        let tag = game
            .lines()
            .find(|line| line.starts_with(&format!("[{name} \"")));
        let tag = format!("{}\n", tag.unwrap());
        // Without the tag, with an empty and with an unknown value, and with the tag twice.
        let instead = [
            String::new(),
            format!("[{name} \"\"]\n"),
            format!("[{name} \"?\"]\n"),
            tag.repeat(2),
        ];
        for (number, instead) in instead.iter().enumerate() {
            let games = [game.replace(&tag, instead)];
            let export = directory.file(&format!("{name}{number}.pgn"), &games)?;
            let error = build_reference(slice::from_ref(&export), &reference).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!(
                    "{} at game 1: expected one nonempty {name} tag",
                    export.display()
                )
            );
            assert!(!reference.try_exists()?, "{name}{number}");
        }
    }
    Ok(())
}

#[test]
fn a_reference_never_takes_the_place_of_an_existing_file() -> io::Result<()> {
    let directory = Directory::new("existing")?;
    let first = directory.file("first.pgn", &[record(1, "1. e4"), record(2, "1. d4")])?;
    let second = directory.file("second.pgn", &[record(3, "1. c4")])?;
    let reference = directory.0.join("reference.zobrist");
    assert_eq!(
        build_reference(slice::from_ref(&first), &reference)?,
        (2, 0)
    );
    let before = fs::read(&reference)?;
    let error = build_reference(&[first, second], &reference).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&reference)?, before);
    Ok(())
}

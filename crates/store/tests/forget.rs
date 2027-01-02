//! What a player has removed from a game can no longer be read in the files of a collection.

use std::error::Error;
use std::io::Read as _;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{env, fs, io, process};

use zobrist_core::game::{Game, GameBuilder, Outcome, Tag};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{
    Database, DatabaseWriter, PendingWrite, append_database_game, back_up_database,
    compose_collection, replace_database_game, upgrade_database,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-forget-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

const NOTES: [&str; 2] = [
    "My secret plan is the Grob attack",
    "Never show this to the club",
];
const TAGS: [(&str, &str); 3] = [
    ("White", "Zanzibar Quillfeather"),
    ("Event", "Club night"),
    ("Psychologist", "Doctor Wolkenstein"),
];
const SECRETS: [&str; 5] = [NOTES[0], NOTES[1], TAGS[0].1, TAGS[2].0, TAGS[2].1];

/// What takes the place of the secrets.
const PLAIN_NOTES: [&str; 2] = ["Fine", "So"];
const PLAIN_TAGS: [(&str, &str); 2] = [("White", "Ben"), ("Event", "Club night")];

fn game(tags: &[(&str, &str)], notes: [&str; 2]) -> Result<Game> {
    let tags = tags.iter().map(|(name, value)| Tag {
        name: (*name).to_owned(),
        value: (*value).to_owned(),
    });
    let mut game = GameBuilder::new(tags.collect(), ChessPosition::default());
    let play = |game: &mut GameBuilder, san: &str, note: &str| {
        let played = game.play(san.parse().map_err(|error| format!("{error}"))?);
        played.map_err(|error| format!("{error:?}"))?;
        game.comment(note.to_owned());
        Result::Ok(())
    };
    play(&mut game, "e4", notes[0])?;
    game.begin_variation()
        .map_err(|error| format!("{error:?}"))?;
    play(&mut game, "g4", notes[1])?;
    game.end_variation();
    Ok(game.finish(Outcome::Unknown))
}

/// A collection whose first games were stored at once and the others one by one. The one at
/// `secret` has the secrets.
fn collection(path: &Path, stored: usize, added: usize, secret: usize) -> Result<Vec<Game>> {
    let games: Result<Vec<_>> = (0..stored + added)
        .map(|number| {
            if number == secret {
                return game(&TAGS, NOTES);
            }
            let white = format!("Player {number}");
            game(&[("White", &white), ("Event", "Club night")], PLAIN_NOTES)
        })
        .collect();
    let games = games?;
    fs::remove_file(path).ok();
    let mut writer = DatabaseWriter::create(path)?;
    for game in &games[..stored] {
        writer.push(game)?;
    }
    writer.finish()?;
    for game in &games[stored..] {
        append_database_game(path, game)?;
    }
    Ok(games)
}

/// Those of the secrets that somebody can read in a file, also in packed blocks that nothing
/// names any more.
fn secrets_in(path: &Path) -> Result<Vec<&'static str>> {
    const PACKED: [u8; 4] = 0xfd2f_b528_u32.to_le_bytes();
    let file = fs::read(path)?;
    let mut text = file.clone();
    for (place, start) in file.windows(4).enumerate() {
        if start == PACKED {
            let block = zstd::Decoder::with_buffer(&file[place..])?.single_frame();
            // What is no block after all ends with an error.
            block.take(1 << 20).read_to_end(&mut text).ok();
        }
    }
    let text = String::from_utf8_lossy(&text);
    let found = SECRETS.into_iter().filter(|secret| text.contains(secret));
    Ok(found.collect())
}

/// Saves a game in the place of another one.
fn replace(path: &Path, games: &mut [Game], place: usize, game: Game) -> Result<()> {
    let id = Database::open(path)?.id();
    let number = NonZeroU64::MIN.saturating_add(place as u64);
    replace_database_game(path, id, number, &game, &games[place])?;
    games[place] = game;
    Ok(())
}

fn back_up(path: &Path) -> Result<PathBuf> {
    let backup = path.with_extension("backup");
    fs::remove_file(&backup).ok();
    back_up_database(path, &backup, &PendingWrite::default())?;
    Ok(backup)
}

fn holds(path: &Path, games: &[Game]) -> Result<bool> {
    let mut database = Database::open(path)?;
    database.verify()?;
    database.verify_index()?;
    let last = NonZeroU64::new(games.len() as u64).ok_or("no games")?;
    let last = database.game(last)?;
    let held: std::result::Result<Vec<_>, _> = database.games()?.collect();
    Ok(held? == games && last.as_ref() == games.last())
}

/// The secrets that collections of several shapes and their backups still hold after the game was
/// changed.
fn left_after(test: &str, after: &Game) -> Result<[Vec<&'static str>; 2]> {
    let directory = Directory::new(test)?;
    let path = directory.0.join("games");
    let mut left = [Vec::new(), Vec::new()];
    for (stored, added, secret) in [
        (1, 0, 0),
        (3, 0, 1),
        (1, 5, 0),
        (1, 5, 3),
        // With position indexes that end before, at and after the secrets.
        (300, 0, 150),
        (200, 3, 201),
        (130, 140, 20),
    ] {
        let mut games = collection(&path, stored, added, secret)?;
        assert_eq!(secrets_in(&path)?, SECRETS);
        replace(&path, &mut games, secret, after.clone())?;
        for (path, left) in [path.clone(), back_up(&path)?].iter().zip(&mut left) {
            assert!(holds(path, &games)?);
            left.extend(secrets_in(path)?);
        }
        assert_eq!(fs::read_dir(&directory.0)?.count(), 2);
    }
    for left in &mut left {
        left.sort_unstable();
        left.dedup();
    }
    Ok(left)
}

#[test]
fn a_removed_note_is_gone_from_the_file_and_its_backup() -> Result<()> {
    let left = left_after("note", &game(&TAGS, PLAIN_NOTES)?)?;
    let kept = vec![
        "Doctor Wolkenstein",
        "Psychologist",
        "Zanzibar Quillfeather",
    ];
    assert_eq!(left, [kept.clone(), kept]);
    Ok(())
}

#[test]
fn a_changed_name_is_gone_from_the_file_and_its_backup() -> Result<()> {
    let left = left_after("name", &game(&PLAIN_TAGS, NOTES)?)?;
    assert_eq!(left, [NOTES.to_vec(), NOTES.to_vec()]);
    Ok(())
}

#[test]
fn a_text_stays_while_another_game_uses_it() -> Result<()> {
    let directory = Directory::new("shared")?;
    let path = directory.0.join("games");
    let mut games = collection(&path, 3, 0, 1)?;
    append_database_game(&path, &games[1])?;
    games.push(games[1].clone());
    let plain = game(&PLAIN_TAGS, PLAIN_NOTES)?;
    for (place, left) in [(1, 5), (3, 0)] {
        replace(&path, &mut games, place, plain.clone())?;
        for path in [&path, &back_up(&path)?] {
            assert!(holds(path, &games)?);
            assert_eq!(secrets_in(path)?.len(), left);
        }
    }
    // The secrets come back, and go again.
    for (game, left) in [(game(&TAGS, NOTES)?, 5), (plain, 0)] {
        replace(&path, &mut games, 1, game)?;
        assert!(holds(&path, &games)?);
        assert_eq!(secrets_in(&path)?.len(), left);
    }
    Ok(())
}

#[test]
fn a_name_of_zeros_does_not_pass_as_a_cleared_one() -> Result<()> {
    let directory = Directory::new("zeros")?;
    let path = directory.0.join("games");
    let zeros = game(&[("\0\0", "\0\0\0"), ("White", "Anna")], PLAIN_NOTES)?;
    let mut games = vec![zeros, game(&TAGS, NOTES)?];
    let mut writer = DatabaseWriter::create(&path)?;
    for game in &games {
        writer.push(game)?;
    }
    writer.finish()?;
    replace(&path, &mut games, 1, game(&PLAIN_TAGS, PLAIN_NOTES)?)?;
    for path in [&path, &back_up(&path)?] {
        assert!(holds(path, &games)?);
        assert_eq!(secrets_in(path)?, <[&str; 0]>::default());
    }
    Ok(())
}

#[test]
fn an_added_game_removes_what_a_stopped_save_left() -> Result<()> {
    let directory = Directory::new("stopped")?;
    let path = directory.0.join("games");
    collection(&path, 3, 0, 1)?;
    let left = directory.0.join(".zobrist-1-0");
    fs::create_dir(&left)?;
    fs::write(left.join("lock"), "")?;
    fs::copy(&path, left.join("games"))?;
    let opened = Database::open(&path)?;
    append_database_game(&path, &game(&PLAIN_TAGS, PLAIN_NOTES)?)?;
    // The game went into the same file, so this save had no folder of its own.
    let grown = Database::open(&path)?;
    assert_eq!(grown.file_identity()?, opened.file_identity()?);
    assert!(!left.exists());
    Ok(())
}

#[test]
fn what_a_stopped_removal_left_goes_with_the_next_save() -> Result<()> {
    let directory = Directory::new("half-removed")?;
    let path = directory.0.join("games");
    collection(&path, 3, 0, 1)?;
    // Its lock is gone already.
    let left = directory.0.join(".zobrist-1-0-removed");
    fs::create_dir(&left)?;
    fs::copy(&path, left.join("database"))?;
    append_database_game(&path, &game(&PLAIN_TAGS, PLAIN_NOTES)?)?;
    assert!(!left.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_a_left_folder_leads_to_no_removal_elsewhere() -> Result<()> {
    let directory = Directory::new("linked")?;
    let shared = directory.0.join("shared");
    let elsewhere = directory.0.join("elsewhere");
    fs::create_dir(&shared)?;
    fs::create_dir(&elsewhere)?;
    for name in ["lock", "database", "games.pgn"] {
        fs::write(elsewhere.join(name), "")?;
    }
    let links = [".zobrist-1-0", ".zobrist-1-1-removed"].map(|name| shared.join(name));
    for link in &links {
        std::os::unix::fs::symlink(&elsewhere, link)?;
    }
    collection(&shared.join("games"), 3, 0, 1)?;
    assert!(links.iter().all(|link| link.symlink_metadata().is_err()));
    assert_eq!(elsewhere.read_dir()?.count(), 3);
    Ok(())
}

/// Text that hardly gets shorter when it is packed.
fn noise(length: usize) -> String {
    let mut state = 1_u64;
    let characters = std::iter::repeat_with(|| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        char::from(b'0' + (state >> 58) as u8)
    });
    characters.take(length).collect()
}

#[test]
fn a_backup_forgets_what_a_large_collection_still_holds() -> Result<()> {
    let directory = Directory::new("large")?;
    let path = directory.0.join("games");
    let large = game(&[], [&noise(3_000_000), ""])?;
    let mut games = vec![large; 8];
    let mut writer = DatabaseWriter::create(&path)?;
    for game in &games {
        writer.push(game)?;
    }
    writer.finish()?;
    games.push(game(&TAGS, NOTES)?);
    append_database_game(&path, &games[8])?;
    let opened = Database::open(&path)?;
    replace(&path, &mut games, 8, game(&PLAIN_TAGS, PLAIN_NOTES)?)?;
    // The player would wait if so large a file was written again.
    let grown = Database::open(&path)?;
    assert_eq!(grown.file_identity()?, opened.file_identity()?);
    assert_eq!(secrets_in(&path)?, SECRETS);

    let backup = back_up(&path)?;
    assert!(holds(&backup, &games)?);
    assert_eq!(secrets_in(&backup)?, <[&str; 0]>::default());
    // It can take the place of the collection, in which nothing was saved since.
    let copy = Database::open(&backup)?;
    let saves = |database: &Database| database.saves().collect::<std::result::Result<Vec<_>, _>>();
    assert_eq!(saves(&copy)?, saves(&grown)?);
    assert!(copy.continues(&grown) && copy.continues(&opened) && grown.continues(&copy));
    Ok(())
}

#[test]
fn a_tag_name_that_was_removed_can_come_back_with_an_added_game() -> Result<()> {
    let directory = Directory::new("back")?;
    let path = directory.0.join("games");
    let large = game(&[], [&noise(3_000_000), ""])?;
    let mut games = vec![large; 5];
    let mut writer = DatabaseWriter::create(&path)?;
    for game in &games {
        writer.push(game)?;
    }
    writer.finish()?;
    games.push(game(&TAGS, NOTES)?);
    append_database_game(&path, &games[5])?;
    // So large a file grows in place and keeps the name that no game uses any more.
    replace(&path, &mut games, 5, game(&PLAIN_TAGS, PLAIN_NOTES)?)?;
    assert_eq!(secrets_in(&path)?, SECRETS);
    // A file with a second name gets a new file, without that name.
    fs::hard_link(&path, directory.0.join("second"))?;
    let back = game(&TAGS[2..], PLAIN_NOTES)?;
    append_database_game(&path, &back)?;
    games.push(back);
    assert!(holds(&path, &games)?);
    assert_eq!(secrets_in(&path)?, [TAGS[2].0, TAGS[2].1]);
    Ok(())
}

/// Three games. The second one had the secrets until it was replaced.
const VERSION_5: &[u8] = include_bytes!("fixtures/version-5.zobrist");

#[test]
fn an_upgrade_forgets_what_was_removed_before() -> Result<()> {
    let directory = Directory::new("upgrade")?;
    let path = directory.0.join("games");
    let mut games = collection(&path, 3, 0, 1)?;
    games[1] = game(&PLAIN_TAGS, PLAIN_NOTES)?;
    fs::write(&path, VERSION_5)?;
    assert_eq!(secrets_in(&path)?, SECRETS);
    upgrade_database(&path, &PendingWrite::default())?;
    assert!(holds(&path, &games)?);
    assert_eq!(secrets_in(&path)?, <[&str; 0]>::default());
    let saves: std::result::Result<Vec<_>, _> = Database::open(&path)?.saves().collect();
    let games: Vec<_> = saves?.into_iter().map(|(_, games)| games).collect();
    assert_eq!(games, [3, 3, 3]);
    Ok(())
}

/// Changes the date of the save before the newest one, which makes its record unreadable.
fn damage_earlier_save(path: &Path) -> Result<()> {
    let mut bytes = fs::read(path)?;
    let number = |at: usize| -> Result<usize> {
        let number = bytes.get(at..at + 8).ok_or("cut")?;
        Ok(usize::try_from(u64::from_le_bytes(number.try_into()?))?)
    };
    let earlier = number(number(12)?)?;
    assert_ne!(earlier, 0, "only one save");
    bytes[earlier + 8] ^= 1;
    Ok(fs::write(path, bytes)?)
}

#[test]
fn a_damaged_record_of_a_save_brings_back_nothing_that_was_removed() -> Result<()> {
    let directory = Directory::new("record")?;
    let path = directory.0.join("games");
    let plain = || game(&PLAIN_TAGS, PLAIN_NOTES);
    let mut upgraded = collection(&path, 3, 0, 1)?;
    upgraded[1] = plain()?;
    fs::write(&path, VERSION_5)?;
    damage_earlier_save(&path)?;
    assert_eq!(secrets_in(&path)?, SECRETS);
    upgrade_database(&path, &PendingWrite::default())?;
    assert!(holds(&path, &upgraded)?);
    assert_eq!(secrets_in(&path)?, <[&str; 0]>::default());

    // So large a file grows in place and keeps what was removed.
    let large = game(&[], [&noise(3_000_000), ""])?;
    let mut games = vec![large; 5];
    fs::remove_file(&path)?;
    let mut writer = DatabaseWriter::create(&path)?;
    for game in &games {
        writer.push(game)?;
    }
    writer.finish()?;
    games.push(game(&TAGS, NOTES)?);
    append_database_game(&path, &games[5])?;
    replace(&path, &mut games, 5, plain()?)?;
    damage_earlier_save(&path)?;
    assert_eq!(secrets_in(&path)?, SECRETS);
    let backup = back_up(&path)?;
    // No earlier save is left in the backup, as in a file that was saved once.
    assert_eq!(Database::open(&backup)?.saves().count(), 1);
    let composed = directory.0.join("composed");
    compose_collection(
        std::slice::from_ref(&backup),
        &composed,
        &PendingWrite::default(),
    )?;
    // A file with a second name gets a new file.
    fs::hard_link(&path, directory.0.join("second"))?;
    append_database_game(&path, &plain()?)?;
    for copy in [&backup, &composed] {
        assert!(holds(copy, &games)?);
        assert_eq!(secrets_in(copy)?, <[&str; 0]>::default());
    }
    games.push(plain()?);
    assert!(holds(&path, &games)?);
    assert_eq!(secrets_in(&path)?, <[&str; 0]>::default());
    Ok(())
}

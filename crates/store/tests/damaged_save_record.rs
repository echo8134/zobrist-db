//! A database keeps when it was saved and how many games it had then. No game needs such a record
//! of an earlier save, so a damaged one must not keep the player from the games.

use std::error::Error;
use std::num::NonZeroU64;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::{env, fs, io, process};

use zobrist_core::game::Game;
use zobrist_core::pgn;
use zobrist_store::{
    Database, DatabaseWriter, OpenError, PendingWrite, append_database_game, back_up_database,
    export_pgn, replace_database_game, upgrade_database,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
/// What a file says about its saves, from the last to the first.
type Saves = Vec<(u64, u64)>;

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-save-record-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn number(bytes: &[u8], at: usize) -> Result<usize> {
    let number = bytes.get(at..at + 8).ok_or("cut")?;
    Ok(usize::try_from(u64::from_le_bytes(number.try_into()?))?)
}

/// Where the records of the saves lie, from the last to the first. Each has this many bytes.
fn records(bytes: &[u8], length: usize) -> Result<Vec<Range<usize>>> {
    let mut records = Vec::new();
    let mut at = number(bytes, 12)?;
    while at != 0 {
        records.push(at..at + length);
        at = number(bytes, at)?;
    }
    Ok(records)
}

/// The games of a file in which everything is sound, and its saves.
fn sound(path: &Path) -> Result<(Vec<Game>, Saves)> {
    let mut database = Database::open(path)?;
    database.verify()?;
    database.verify_index()?;
    let games = database
        .games()?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let saves = database
        .saves()
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((games, saves))
}

fn backed_up(path: &Path) -> Result<(Vec<Game>, Saves)> {
    let backup = path.with_extension("backup");
    fs::remove_file(&backup).ok();
    back_up_database(path, &backup, &PendingWrite::default())?;
    sound(&backup)
}

fn exported(path: &Path) -> Result<Vec<u8>> {
    let target = path.with_extension("pgn");
    fs::remove_file(&target).ok();
    export_pgn(
        &mut Database::open(path)?,
        &target,
        &PendingWrite::default(),
    )?;
    Ok(fs::read(target)?)
}

#[test]
fn a_damaged_record_is_reported_and_keeps_nobody_from_the_games() -> Result<()> {
    let directory = Directory::new("current")?;
    let path = directory.0.join("games");
    let mut all = Vec::new();
    for moves in ["1. e4 *", "1. d4 {Good} *", "1. c4 (1. b3) *", "1. f4 *"] {
        all.push(
            pgn::read_single_game(moves.as_bytes())
                .ok_or("no game")?
                .game,
        );
    }
    // The last one is saved later.
    let (games, extra) = (&all[..3], &all[3]);
    let mut writer = DatabaseWriter::create(&path)?;
    writer.push(&games[0])?;
    writer.finish()?;
    append_database_game(&path, &games[1])?;
    append_database_game(&path, &games[2])?;
    let bytes = fs::read(&path)?;
    let (read, saves) = sound(&path)?;
    assert_eq!(read, games);
    assert_eq!(saves.len(), 3);
    let pgn = exported(&path)?;

    let mut tried = 0;
    for (place, record) in records(&bytes, 36)?.into_iter().enumerate().skip(1) {
        for (at, change) in record.flat_map(|at| [(at, 1), (at, 0x80), (at, 0xff)]) {
            let case = format!("save {place}, byte {at} changed by {change}");
            let mut changed = bytes.clone();
            changed[at] ^= change;
            fs::write(&path, &changed)?;
            let database = Database::open(&path)?;
            assert!(
                matches!(database.verify(), Err(OpenError::Damaged)),
                "{case}"
            );
            database
                .verify_games()
                .map_err(|error| format!("{case}: {error}"))?;
            // Nobody can read the saves before the damaged one, and nothing takes their place.
            let mut listed = database.saves();
            for save in &saves[..place] {
                assert_eq!(listed.next().ok_or("no save")??, *save, "{case}");
            }
            assert!(
                matches!(listed.next(), Some(Err(OpenError::Damaged))),
                "{case}"
            );
            assert!(listed.next().is_none(), "{case}");
            drop(listed);

            assert!(exported(&path)? == pgn, "{case}");
            let backup = backed_up(&path).map_err(|error| format!("{case}: {error}"))?;
            assert!(
                backup == (games.to_vec(), saves[..place].to_vec()),
                "{case}"
            );

            let replaced =
                replace_database_game(&path, database.id(), NonZeroU64::MIN, extra, &games[0]);
            replaced.map_err(|error| format!("{case}: {error}"))?;
            let (read, later) = sound(&path)?;
            assert!(read == [&all[3..], &games[1..]].concat(), "{case}");
            assert_eq!(later[1..], saves[..place], "{case}");

            // A save into the same file keeps the damage there.
            fs::write(&path, &changed)?;
            append_database_game(&path, extra)?;
            let mut grown = Database::open(&path)?;
            assert!(matches!(grown.verify(), Err(OpenError::Damaged)), "{case}");
            let read: std::result::Result<Vec<_>, _> = grown.games()?.collect();
            assert!(read? == all, "{case}");
            tried += 1;
        }
    }
    assert_eq!(tried, 2 * 36 * 3);

    // With a damaged game as well, nothing is exported.
    let mut changed = bytes.clone();
    changed[records(&bytes, 36)?[1].start] ^= 1;
    // The newest state names the offset of its first segment behind its 68 other bytes.
    let segment = number(&bytes, number(&bytes, 12)? + 68)?;
    for at in segment..segment + 8 {
        let mut changed = changed.clone();
        changed[at] ^= 1;
        fs::write(&path, &changed)?;
        let checked = Database::open(&path)?.verify_games();
        assert!(matches!(checked, Err(OpenError::Damaged)), "byte {at}");
        assert!(exported(&path).is_err(), "byte {at}");
        assert!(!path.with_extension("pgn").exists(), "byte {at}");
    }
    Ok(())
}

#[test]
fn an_earlier_version_with_a_damaged_record_can_be_upgraded() -> Result<()> {
    let directory = Directory::new("earlier")?;
    let path = directory.0.join("games");
    let mut tried = 0;
    for (version, bytes) in [
        (3, &include_bytes!("fixtures/version-3.zobrist")[..]),
        (4, include_bytes!("fixtures/version-4.zobrist")),
        (5, include_bytes!("fixtures/version-5.zobrist")),
    ] {
        fs::write(&path, bytes)?;
        upgrade_database(&path, &PendingWrite::default())?;
        let (games, saves) = sound(&path)?;
        let records = records(bytes, 28)?;
        // The upgrade is a save of its own.
        assert_eq!(saves.len(), records.len() + 1);
        for (place, record) in records.into_iter().enumerate() {
            for at in record {
                let case = format!("version {version}, save {place}, byte {at}");
                let mut changed = bytes.to_vec();
                changed[at] ^= 1;
                fs::write(&path, &changed)?;
                let upgraded = upgrade_database(&path, &PendingWrite::default());
                tried += 1;
                if place == 0 {
                    // The newest record also says where the games are.
                    assert!(upgraded.is_err(), "{case}");
                    assert!(fs::read(&path)? == changed, "{case}");
                    continue;
                }
                upgraded.map_err(|error| format!("{case}: {error}"))?;
                let (read, later) = sound(&path)?;
                assert!(read == games, "{case}");
                assert_eq!(later[1..], saves[1..=place], "{case}");
            }
        }
    }
    assert_eq!(tried, (2 + 3 + 2) * 28);
    Ok(())
}

//! A file keeps its name while it is saved. For a moment after a file has taken the place of
//! another one, macOS still resolves its path to the name that it had before.

use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{env, fs, io, process, thread};

use zobrist_core::game::{Game, GameBuilder, Outcome, Tag};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{
    Database, DatabaseWriter, add_pgn_game, add_pgn_games, replace_database_game, resolve_file,
};

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-names-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }

    /// The files other than locks in the folders for unfinished files.
    fn unfinished(&self) -> io::Result<Vec<String>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                for file in fs::read_dir(entry.path())? {
                    files.push(file?.file_name().to_string_lossy().into_owned());
                }
            }
        }
        files.retain(|name| name != "lock");
        Ok(files)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn game(white: &str) -> Game {
    let white = Tag {
        name: "White".to_owned(),
        value: white.to_owned(),
    };
    GameBuilder::new(vec![white], ChessPosition::default()).finish(Outcome::Unknown)
}

#[test]
fn an_unfinished_file_has_the_name_of_its_target() -> io::Result<()> {
    let directory = Directory::new("unfinished")?;
    let pgn = directory.0.join("Club.pgn");
    for _ in 0..2 {
        add_pgn_games(&pgn, None, |add| {
            add(&game("Ada"))?;
            assert_eq!(directory.unfinished()?, ["Club.pgn"]);
            io::Result::Ok(())
        })?;
    }
    let mut writer = DatabaseWriter::create(&directory.0.join("Club.zobrist"))?;
    writer.push(&game("Ada"))?;
    assert_eq!(directory.unfinished()?, ["Club.zobrist"]);
    writer.finish()
}

#[test]
fn a_file_can_have_the_name_of_a_lock() -> io::Result<()> {
    let directory = Directory::new("locks")?;
    for name in ["lock", "new-lock", "Kept-Lock"] {
        let path = directory.0.join(name);
        let mut writer = DatabaseWriter::create(&path)?;
        writer.push(&game("Ada"))?;
        writer.finish()?;
        assert_eq!(Database::open(&path).unwrap().game_count(), 1);
        fs::remove_file(&path)?;
        for games in 1..=2 {
            let (number, _) = add_pgn_game(&path, &game("Ada"), None)?;
            assert_eq!(number.get(), games);
        }
        fs::remove_file(&path)?;
    }
    Ok(())
}

/// Saves over and over, and returns every path that the file had in the meantime. Fails if it was
/// missing once.
fn paths_during(path: &Path, save: impl Fn(usize) -> io::Result<()>) -> io::Result<Vec<PathBuf>> {
    let saving = AtomicBool::new(true);
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut paths = BTreeSet::new();
            let mut found = false;
            start.wait();
            while saving.load(Ordering::Relaxed) {
                match resolve_file(path) {
                    Ok(path) => {
                        found = true;
                        paths.insert(path);
                    }
                    // In the moment it is replaced, Windows can refuse to open a file.
                    Err(_) if cfg!(windows) => {}
                    Err(error) => return Err(error),
                }
                // Other programs ask the system, and only Windows names another place then.
                if !cfg!(windows) {
                    paths.insert(path.canonicalize()?);
                }
            }
            if found {
                Ok(paths)
            } else {
                Err(io::Error::other("the library never found the file"))
            }
        });
        start.wait();
        let saved = (0..300).try_for_each(save);
        saving.store(false, Ordering::Relaxed);
        saved?;
        let paths = reader.join().map_err(|_| io::Error::other("no paths"))??;
        Ok(paths.into_iter().collect())
    })
}

#[test]
fn a_path_resolves_to_the_same_name_during_every_save() -> io::Result<()> {
    let directory = Directory::new("resolved")?;
    let pgn = directory.0.join("Club.pgn");
    add_pgn_game(&pgn, &game("Ada"), None)?;
    let paths = paths_during(&pgn, |_| add_pgn_game(&pgn, &game("Ben"), None).map(drop))?;
    assert_eq!(paths, [pgn.canonicalize()?]);

    let database = directory.0.join("Club.zobrist");
    let mut writer = DatabaseWriter::create(&database)?;
    let games = ["Ada", "Ben"].map(game);
    writer.push(&games[0])?;
    writer.finish()?;
    let id = Database::open(&database).unwrap().id();
    let paths = paths_during(&database, |save| {
        let [old, new] = [&games[save % 2], &games[(save + 1) % 2]];
        replace_database_game(&database, id, NonZeroU64::MIN, new, old).map(drop)
    })?;
    assert_eq!(paths, [database.canonicalize()?]);
    Ok(())
}

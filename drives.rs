//! Which of the library's ways to write a file work on the drive in DRIVE.
use std::path::{Path, PathBuf};
use std::{env, fs, io};
use zobrist_core::game::{Game, GameBuilder, Outcome};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{Database, DatabaseWriter, PendingWrite, add_pgn_game, append_database_game, export_pgn};

fn game() -> Game {
    GameBuilder::new(Vec::new(), ChessPosition::default()).finish(Outcome::Unknown)
}
fn say<T, E: std::fmt::Display>(what: &str, result: Result<T, E>) {
    match result {
        Ok(_) => println!("DRIVE   {what}: ok"),
        Err(error) => println!("DRIVE   {what}: FAILS {error}"),
    }
}
fn database(path: &Path) -> io::Result<PathBuf> {
    fs::remove_file(path).ok();
    DatabaseWriter::create(path)?.finish()?;
    append_database_game(path, &game())?;
    Ok(path.to_owned())
}
#[test]
fn drive() {
    let drive = PathBuf::from(env::var_os("DRIVE").unwrap());
    let home = env::temp_dir().join("drives-home.zobrist");
    database(&home).unwrap();
    let export = |name: &str| {
        let task = PendingWrite::default();
        export_pgn(&mut Database::open(&home).unwrap(), &drive.join(name), &task)
    };
    fs::write(drive.join("a"), "a").unwrap();
    say("hard link", fs::hard_link(drive.join("a"), drive.join("b")));
    say("lock", fs::File::open(drive.join("a")).and_then(|file| file.try_lock().map_err(io::Error::from)));
    say("export to a new PGN", export("new.pgn"));
    println!("DRIVE   size of it: {:?}", fs::metadata(drive.join("new.pgn")).map(|data| data.len()).ok());
    fs::write(drive.join("there.pgn"), "mine").unwrap();
    println!("DRIVE   export over a file that is there: {:?}", export("there.pgn").map(|_| ()).map_err(|error| error.to_string()));
    assert_eq!(fs::read(drive.join("there.pgn")).unwrap(), b"mine");
    say("first game into a new PGN", add_pgn_game(&drive.join("club.pgn"), &game(), None));
    say("second game", add_pgn_game(&drive.join("club.pgn"), &game(), None));
    say("new database and a game", database(&drive.join("games.zobrist")));
    let left: Vec<_> = fs::read_dir(&drive).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    println!("DRIVE   in the folder: {left:?}");
}

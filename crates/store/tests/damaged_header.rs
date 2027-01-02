//! The place in the header that names the newest state, and its copies at the end of the file.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::{env, io, process};

use zobrist_core::game::{Game, GameBuilder, Outcome, Tag};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{Database, DatabaseWriter, OpenError, append_database_game};

/// The bytes of the header that name the newest state.
const NAMED: Range<usize> = 12..28;
/// Behind each state: what the header named before it, and what it names since.
const PLACES: usize = 32;

struct Folder(PathBuf);

impl Drop for Folder {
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

fn names(count: usize) -> Vec<String> {
    (1..=count)
        .map(|number| format!("Player {number}"))
        .collect()
}

fn folder(test: &str) -> io::Result<(Folder, PathBuf)> {
    let folder = env::temp_dir().join(format!("zobrist-header-{test}-{}", process::id()));
    fs::create_dir(&folder)?;
    let path = folder.join("games.zobrist");
    Ok((Folder(folder), path))
}

/// A file with ten games that were saved one at a time.
struct Saved {
    _folder: Folder,
    path: PathBuf,
    bytes: Vec<u8>,
    /// The size of the file when it was new, and after each save.
    ends: Vec<usize>,
}

fn saved(test: &str) -> io::Result<Saved> {
    let (folder, path) = folder(test)?;
    DatabaseWriter::create(&path)?.finish()?;
    let mut ends = vec![fs::read(&path)?.len()];
    for name in names(10) {
        append_database_game(&path, &game(&name))?;
        ends.push(fs::read(&path)?.len());
    }
    let bytes = fs::read(&path)?;
    // The file ends with the places of its last save, and the header names the same state.
    assert_eq!(bytes[NAMED], bytes[bytes.len() - 16..]);
    Ok(Saved {
        _folder: folder,
        path,
        bytes,
        ends,
    })
}

fn players(database: &mut Database) -> Result<Vec<String>, OpenError> {
    let white = |game: Game| game.tag("White").unwrap_or_default().to_owned();
    database.games()?.map(|game| game.map(white)).collect()
}

/// Whether the file opens with these games while the check of the whole file reports damage. The
/// text says why not.
fn shown_and_noticed(path: &Path, count: usize) -> Result<(), String> {
    let text = |error: OpenError| error.to_string();
    let mut database = Database::open(path).map_err(text)?;
    database.verify_games().map_err(text)?;
    let shown = players(&mut database).map_err(text)?;
    if shown != names(count) {
        return Err(format!("it shows {shown:?}"));
    }
    match database.verify() {
        Err(OpenError::Damaged) => Ok(()),
        verified => Err(format!("the check of the whole file says {verified:?}")),
    }
}

/// Whether each of these bytes of the header is the one from before the last save or the one
/// since. A crash can leave that, so it is no damage.
fn is_torn(header: &[u8], places: &[u8]) -> bool {
    let (before, since) = places.split_at(16);
    let mut bytes = header.iter().zip(before.iter().zip(since));
    bytes.all(|(byte, (old, new))| byte == old || byte == new)
}

#[test]
fn every_changed_bit_where_the_header_names_the_state_hides_no_game_and_is_noticed() {
    let saved = saved("bit").unwrap();
    let places = &saved.bytes[saved.bytes.len() - PLACES..];
    for bit in 0..8 * NAMED.len() {
        let mut changed = saved.bytes.clone();
        changed[NAMED.start + bit / 8] ^= 1 << (bit % 8);
        fs::write(&saved.path, &changed).unwrap();
        let opened = Database::open(&saved.path).map_err(|error| format!("bit {bit}: {error}"));
        let mut database = opened.unwrap();
        assert_eq!(players(&mut database).unwrap(), names(10), "bit {bit}");
        database.verify_games().unwrap();
        let noticed = matches!(database.verify(), Err(OpenError::Damaged));
        assert_eq!(noticed, !is_torn(&changed[NAMED], places), "bit {bit}");
        let newest = Database::newest_state(&saved.path).unwrap();
        assert_eq!(newest, database.state().unwrap(), "bit {bit}");
    }
}

#[test]
fn every_changed_bit_in_the_header_of_a_new_file_hides_no_game_and_is_noticed() {
    let (_folder, path) = folder("new").unwrap();
    let mut writer = DatabaseWriter::create(&path).unwrap();
    for name in names(3) {
        writer.push(&game(&name)).unwrap();
    }
    writer.finish().unwrap();
    let bytes = fs::read(&path).unwrap();
    // No state came before, so no crash can have left any of these headers.
    assert_eq!(bytes[bytes.len() - PLACES..bytes.len() - 16], [0; 16]);
    Database::open(&path).unwrap().verify().unwrap();
    for bit in 0..8 * NAMED.len() {
        let mut changed = bytes.clone();
        changed[NAMED.start + bit / 8] ^= 1 << (bit % 8);
        fs::write(&path, &changed).unwrap();
        assert_eq!(shown_and_noticed(&path, 3), Ok(()), "bit {bit}");
    }
}

#[test]
fn a_header_with_one_byte_from_before_the_last_save_is_a_torn_one() {
    let saved = saved("torn").unwrap();
    let places = &saved.bytes[saved.bytes.len() - PLACES..];
    let differs = |index: &usize| places[*index] != places[16 + *index];
    for index in (0..16).filter(differs) {
        let mut torn = saved.bytes.clone();
        torn[NAMED.start + index] = places[index];
        fs::write(&saved.path, &torn).unwrap();
        let mut database = Database::open(&saved.path).unwrap();
        assert_eq!(players(&mut database).unwrap(), names(10), "byte {index}");
        // A crash leaves this, and the next save writes the header again.
        database.verify().unwrap();
    }
}

#[test]
fn the_next_save_writes_the_header_anew() {
    let mut saved = saved("anew").unwrap();
    saved.bytes[25] ^= 1;
    fs::write(&saved.path, &saved.bytes).unwrap();
    append_database_game(&saved.path, &game("Player 11")).unwrap();
    let bytes = fs::read(&saved.path).unwrap();
    assert_eq!(bytes[NAMED], bytes[bytes.len() - 16..]);
    let mut database = Database::open(&saved.path).unwrap();
    database.verify().unwrap();
    assert_eq!(players(&mut database).unwrap(), names(11));
}

#[test]
fn a_changed_header_is_damage_unless_the_end_names_the_same_state() {
    let saved = saved("unsound").unwrap();
    let mut header = saved.bytes.clone();
    header[25] ^= 1;
    let end = header.len();
    // A save that did not finish has left something behind the places.
    let unfinished = [header.as_slice(), &[0; 40]].concat();
    // The places are not whole.
    let cut = &header[..end - 1];
    // The newest state itself is damaged too.
    let mut state = header.clone();
    state[end - PLACES - 1] ^= 1;
    // Two bytes have changed.
    let mut two = header.clone();
    two[14] ^= 1;
    // The header names nothing.
    let mut nothing = saved.bytes.clone();
    nothing[NAMED].fill(0);
    let files = [
        (unfinished.as_slice(), "unfinished"),
        (cut, "cut"),
        (&state, "state"),
        (&two, "two bytes"),
        (&nothing, "nothing"),
    ];
    for (file, what) in files {
        fs::write(&saved.path, file).unwrap();
        let opened = Database::open(&saved.path);
        assert!(matches!(opened, Err(OpenError::Damaged)), "{what}");
    }
}

#[test]
fn a_file_that_lost_its_last_saves_never_shows_an_earlier_state() {
    let saved = saved("lost").unwrap();
    for (saves, end) in saved.ends.iter().enumerate().take(10) {
        let file = &saved.bytes[..*end];
        // The file ends as that save left it: its last place names the state right before.
        let offset = u64::from_le_bytes(file[end - 16..end - 8].try_into().unwrap());
        let length = u32::from_le_bytes(file[end - 8..end - 4].try_into().unwrap());
        assert_eq!(
            offset + u64::from(length),
            (end - PLACES) as u64,
            "{saves} saves"
        );
        fs::write(&saved.path, file).unwrap();
        let opened = Database::open(&saved.path);
        assert!(matches!(opened, Err(OpenError::Damaged)), "{saves} saves");
    }
}

/// Something lies behind the last save, and its last bytes are almost the place of that save.
#[test]
fn an_end_that_names_no_state_right_before_it_never_decides() -> Result<(), OpenError> {
    let saved = saved("foreign-end")?;
    let mut bytes = saved.bytes.clone();
    bytes.extend([0; 40]);
    bytes.extend_from_slice(&saved.bytes[NAMED]);
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&saved.path, bytes)?;
    let mut database = Database::open(&saved.path)?;
    assert_eq!(players(&mut database)?, names(10));
    Ok(())
}

#[test]
fn a_header_that_names_the_state_before_the_last_save_still_decides() {
    let mut saved = saved("before").unwrap();
    // As after a crash right before the header was written: the end has the new state already.
    let end = saved.bytes.len();
    let before = saved.bytes[end - PLACES..end - 16].to_vec();
    saved.bytes[NAMED].copy_from_slice(&before);
    fs::write(&saved.path, &saved.bytes).unwrap();
    let mut database = Database::open(&saved.path).unwrap();
    assert_eq!(players(&mut database).unwrap(), names(9));
    database.verify().unwrap();
}

#[test]
fn what_a_save_that_did_not_finish_left_is_no_damage() {
    let saved = saved("unfinished").unwrap();
    for length in [1, 15, 16, 31, 32, 33, 40, 1000] {
        for byte in [0, 0xff] {
            let file = [saved.bytes.as_slice(), &vec![byte; length]].concat();
            fs::write(&saved.path, file).unwrap();
            let mut database = Database::open(&saved.path).unwrap();
            assert_eq!(players(&mut database).unwrap(), names(10), "{length}");
            database.verify().unwrap();
        }
    }
}

#[test]
fn a_file_without_places_behind_its_first_state_verifies_also_after_a_crash() {
    let (_folder, path) = folder("first").unwrap();
    let mut writer = DatabaseWriter::create(&path).unwrap();
    for name in names(3) {
        writer.push(&game(&name)).unwrap();
    }
    writer.finish().unwrap();
    // The first files of this version end with their state.
    let bytes = fs::read(&path).unwrap();
    let first = &bytes[..bytes.len() - PLACES];
    fs::write(&path, first).unwrap();
    let mut database = Database::open(&path).unwrap();
    assert_eq!(players(&mut database).unwrap(), names(3));
    database.verify().unwrap();
    drop(database);
    // A save adds its state and the places. A crash right before the header was written leaves the
    // header with the first state, which has a part of that save behind it where places would be.
    append_database_game(&path, &game("Player 4")).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[NAMED].copy_from_slice(&first[NAMED]);
    fs::write(&path, &bytes).unwrap();
    let mut database = Database::open(&path).unwrap();
    assert_eq!(players(&mut database).unwrap(), names(3));
    database.verify().unwrap();
}

#[test]
fn a_database_that_was_opened_before_a_later_save_still_verifies() {
    let saved = saved("later").unwrap();
    let mut database = Database::open(&saved.path).unwrap();
    append_database_game(&saved.path, &game("Player 11")).unwrap();
    database.verify().unwrap();
    assert_eq!(players(&mut database).unwrap(), names(10));
}

#[test]
fn a_header_that_changes_after_the_database_was_opened_is_noticed() {
    let saved = saved("after").unwrap();
    let database = Database::open(&saved.path).unwrap();
    database.verify().unwrap();
    let mut changed = saved.bytes.clone();
    changed[NAMED].fill(0);
    // The same file, not a new one in its place.
    let mut file = OpenOptions::new().write(true).open(&saved.path).unwrap();
    file.write_all(&changed[..NAMED.end]).unwrap();
    assert!(matches!(database.verify(), Err(OpenError::Damaged)));
}

#[test]
fn every_changed_bit_in_the_places_at_the_end_hides_no_game_and_is_noticed() {
    let saved = saved("places").unwrap();
    let start = saved.bytes.len() - PLACES;
    for bit in 0..8 * PLACES {
        let mut changed = saved.bytes.clone();
        changed[start + bit / 8] ^= 1 << (bit % 8);
        fs::write(&saved.path, &changed).unwrap();
        assert_eq!(shown_and_noticed(&saved.path, 10), Ok(()), "bit {bit}");
    }
}

#[test]
fn a_cut_inside_the_places_at_the_end_hides_no_game_and_is_noticed() {
    let saved = saved("cut").unwrap();
    for cut in 1..PLACES {
        fs::write(&saved.path, &saved.bytes[..saved.bytes.len() - cut]).unwrap();
        assert_eq!(shown_and_noticed(&saved.path, 10), Ok(()), "{cut} bytes");
    }
}

/// The last 32 bytes of the file.
fn places(path: &Path) -> io::Result<[u8; PLACES]> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::End(-32))?;
    let mut places = [0; PLACES];
    file.read_exact(&mut places)?;
    Ok(places)
}

#[test]
fn a_changed_byte_at_the_end_that_lets_the_header_look_torn_hides_no_game() {
    let (_folder, path) = folder("looks-torn").unwrap();
    DatabaseWriter::create(&path).unwrap().finish().unwrap();
    // Save until the checksums of the last two states have one byte in common. If that byte
    // changes in the last place, the header has there what the place before has, as if a crash
    // had torn it.
    let mut count = 0;
    let shared = loop {
        count += 1;
        assert!(
            count < 3000,
            "no two states in a row share a byte of their checksums"
        );
        append_database_game(&path, &game(&format!("Player {count}"))).unwrap();
        let places = places(&path).unwrap();
        if let Some(index) = (12..16).find(|index| places[*index] == places[16 + *index]) {
            break index;
        }
    };
    let mut bytes = fs::read(&path).unwrap();
    let end = bytes.len();
    bytes[end - 16 + shared] ^= 1;
    assert!(is_torn(&bytes[NAMED], &bytes[end - PLACES..]));
    fs::write(&path, &bytes).unwrap();
    assert_eq!(shown_and_noticed(&path, count), Ok(()));
}

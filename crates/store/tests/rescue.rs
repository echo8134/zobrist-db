//! Takes the readable games out of damaged databases. Every game has to come out as it was saved, or
//! the report has to name it.

#[path = "../../core/tests/shared/random.rs"]
#[expect(dead_code, reason = "other tests use the rest")]
mod random;

use std::error::Error;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{env, fs, io, process};

use random::Random;
use zobrist_core::game::{Game, GameBuilder, Outcome};
use zobrist_core::pgn;
use zobrist_core::rules::ChessPosition;
use zobrist_store::{
    Database, DatabaseWriter, IncompleteGame, MissingGames, OpenError, PendingWrite, Rescue,
    RescuedSave, append_database_game, back_up_database, export_pgn, replace_database_game,
    rescue_games,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("zobrist-rescue-{test}-{}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// Three of four games have a comment and a variation or a start of their own. The others are long.
/// The tags fill several blocks as well.
fn game(number: u64) -> Result<Game> {
    let mut random = Random(number);
    let mut noise = |words| -> String {
        let words = (0..words).map(|_| format!("{:x} ", random.number()));
        words.collect()
    };
    let names = format!(
        "[White \"Player {number}\"]\n[Annotator \"{}\"]\n",
        noise(24)
    );
    let tags = (0..70).map(|tag| format!("[Tag{tag} \"{}\"]\n", number % 7));
    let tags = tags.collect::<Vec<_>>().concat();
    let comment = noise(12);
    let moves = match number % 4 {
        0 => format!("\n{} 1-0", "Nf3 Nf6 Ng1 Ng8 ".repeat(100)),
        1 => format!(
            "[SetUp \"1\"]\n[FEN \"4k3/8/8/8/8/8/4P3/4K3 w - - 0 1\"]\n\n1. e4 {{{comment}}} Kd7 *"
        ),
        _ => format!("\n1. d4 d5 {{{comment}}} (1... Nf6 2. c4) 2. c4 $1 e6 1/2-1/2"),
    };
    let text = [names, tags, moves].concat();
    Ok(pgn::read_single_game(text.as_bytes())
        .ok_or("no game")?
        .game)
}

/// Saves the first of these games at once and the last ones one by one.
fn saved(path: &Path, at_once: usize, games: &[Game]) -> Result<Vec<u8>> {
    let mut writer = DatabaseWriter::create(path)?;
    for game in &games[..at_once] {
        writer.push(game)?;
    }
    writer.finish()?;
    for game in &games[at_once..] {
        append_database_game(path, game)?;
    }
    Ok(fs::read(path)?)
}

/// Rescues the games. A backup gives out either all games or none, whatever a rescue can do.
fn rescued(path: &Path) -> Result<(Rescue, Vec<Game>)> {
    let target = path.with_extension("rescued");
    fs::remove_file(&target).ok();
    let damaged = fs::read(path)?;
    let rescue = rescue_games(path, &target, &PendingWrite::default())?;
    assert!(fs::read(path)? == damaged, "the damaged file has changed");
    let mut database = Database::open(&target)?;
    database.verify()?;
    let games = database
        .games()?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let copy = path.with_extension("backup");
    if back_up_database(path, &copy, &PendingWrite::default()).is_ok() {
        assert!(rescue.is_complete(), "a backup of a part: {rescue:?}");
        let mut copied = Database::open(&copy)?;
        let copied = copied
            .games()?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert!(copied == games, "the backup differs");
        fs::remove_file(&copy)?;
    }
    assert!(!copy.exists());
    Ok((rescue, games))
}

/// The moves of the main line, and whether the game has more than these.
fn moves(game: &Game) -> (Vec<String>, bool) {
    let counts = game.counts();
    let more = counts.comments + counts.variations > 0;
    (game.steps().map(|step| step.notation()).collect(), more)
}

/// Whether the game is the original without exactly what the report names.
fn lacks_only(game: &Game, original: &Game, report: &IncompleteGame) -> bool {
    let mut left = game.tags().iter().peekable();
    let (mut named, mut unnamed) = (Vec::new(), 0);
    for tag in original.tags() {
        if left.next_if_eq(&tag).is_some() {
        } else if report.lacks.tags.contains(&tag.name) {
            named.push(tag.name.clone());
        } else {
            unnamed += 1;
        }
    }
    let same_moves = if report.lacks.annotations {
        moves(original).1 && moves(game) == (moves(original).0, false)
    } else {
        game.main_line() == original.main_line()
    };
    left.next().is_none()
        && named == report.lacks.tags
        && unnamed == report.lacks.unnamed_tags
        && same_moves
        && game.start_position() == original.start_position()
        && game.result() == original.result()
}

/// Compares what came out with the first games that were saved. Returns how many are complete.
fn compare(rescue: &Rescue, found: &[Game], games: &[Game]) -> Result<u64> {
    let mut found = found.iter();
    let mut incomplete = rescue.incomplete.iter().peekable();
    let (mut complete, mut new_number, mut gone) = (0, 0, 0);
    for (number, original) in (1..).zip(games) {
        let missing = |missing: &&MissingGames| missing.numbers.contains(&number);
        if let Some(missing) = rescue.missing.iter().find(missing) {
            let mut tags = original.tags().iter();
            assert!(
                missing
                    .known_tags
                    .iter()
                    .all(|tag| tags.any(|own| own == tag))
            );
            gone += 1;
            continue;
        }
        new_number += 1;
        let game = found.next().ok_or("too few games")?;
        if let Some(report) = incomplete.next_if(|report| report.number == number) {
            assert_eq!(report.new_number, new_number);
            assert!(lacks_only(game, original, report), "game {number}");
        } else {
            assert!(game == original, "game {number} differs without a word");
            complete += 1;
        }
    }
    assert!(found.next().is_none() && incomplete.next().is_none());
    assert_eq!((rescue.games, rescue.missing_games()), (new_number, gone));
    Ok(complete)
}

/// Changes a byte at this many places all over a file, and for every second one also another byte.
/// Returns how often each case was seen.
fn change_all_over(name: &str, at_once: usize, count: u64, places: usize) -> Result<[usize; 9]> {
    let directory = Directory::new(name)?;
    let path = directory.0.join("games.zobrist");
    let games: Vec<_> = (0..count).map(game).collect::<Result<_>>()?;
    let first = saved(&path, at_once, &games[..at_once])?.len();
    fs::remove_file(&path)?;
    let sound = saved(&path, at_once, &games)?;
    let (rescue, found) = rescued(&path)?;
    assert!(rescue.is_complete() && found == games);

    let mut seen = [0; 9];
    let length = sound.len() - 28;
    for turn in 0..places {
        let (start, twice) = (turn * length / places, turn % 2 == 1);
        let place = 28 + start;
        let mut bytes = sound.clone();
        bytes[place] ^= 1 << (place % 8);
        if twice {
            bytes[28 + (start + length / 4) % length] ^= 1;
        }
        fs::write(&path, &bytes)?;
        let (rescue, found) = rescued(&path)?;
        let count = match rescue.save {
            RescuedSave::Last => games.len(),
            // The record of the last save is damaged.
            RescuedSave::Earlier { .. } => games.len() - 1,
            RescuedSave::AtTheEnd { .. } => return Err("the header is sound".into()),
        };
        let complete = compare(&rescue, &found, &games[..count])?;
        let has = |lacks: fn(&IncompleteGame) -> bool| rescue.incomplete.iter().any(lacks);
        let unnamed = has(|game| game.lacks.unnamed_tags > 0);
        // Damage in the first save costs the games of later ones at most the names of their tags.
        if place < first && !twice && !unnamed {
            let lacking = rescue.incomplete.last().map_or(0, |game| game.number);
            let gone = rescue.missing.last().map_or(0, |last| *last.numbers.end());
            assert!(lacking.max(gone) <= at_once as u64, "byte {place}");
        }
        let misses = |games: fn(&MissingGames) -> bool| rescue.missing.iter().any(games);
        for (seen, now) in seen.iter_mut().zip([
            rescue.is_complete(),
            // Only an index knows where the games behind a damaged row are.
            misses(|games| games.known_tags.is_empty() && *games.numbers.end() < 140),
            misses(|games| !games.known_tags.is_empty()),
            has(|game| game.new_number != game.number),
            has(|game| game.lacks.annotations),
            has(|game| !game.lacks.tags.is_empty()),
            unnamed,
            complete > 0 && !rescue.is_complete(),
            // Each game has a value of its own, and only an index finds those behind damage.
            !twice
                && has(|game| !game.lacks.tags.is_empty() && game.number < 100)
                && !has(|game| game.number == 140),
        ]) {
            *seen += usize::from(now);
        }
    }
    Ok(seen)
}

#[test]
fn a_game_comes_out_as_it_was_saved_or_the_report_names_it() -> Result<()> {
    let seen = change_all_over("with-an-index", 140, 142, 28)?;
    assert!(seen.iter().all(|seen| *seen > 0), "{seen:?}");
    Ok(())
}

#[test]
fn games_without_an_index_come_out_too() -> Result<()> {
    let seen = change_all_over("without-an-index", 100, 101, 12)?;
    // Nothing finds the games behind a damaged row here, and the values share a block with the names.
    assert!([4, 6, 7].iter().all(|case| seen[*case] > 0), "{seen:?}");
    Ok(())
}

#[test]
fn a_damaged_last_save_costs_no_earlier_game() -> Result<()> {
    let directory = Directory::new("last-save")?;
    let path = directory.0.join("games.zobrist");
    let games: Vec<_> = (0..61).map(game).collect::<Result<_>>()?;
    let before = saved(&path, 60, &games[..60])?.len();
    append_database_game(&path, &games[60])?;
    let sound = fs::read(&path)?;
    let saves = Database::open(&path)?
        .saves()
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut seen = [0; 2];
    let length = sound.len() - before;
    for place in (0..16).map(|place| before + place * length / 16) {
        let mut bytes = sound.clone();
        bytes[place] ^= 1;
        fs::write(&path, &bytes)?;
        let (rescue, found) = rescued(&path)?;
        let count = if rescue.save == RescuedSave::Last {
            61
        } else {
            let before = RescuedSave::Earlier { saved: saves[1].0 };
            assert_eq!(rescue.save, before);
            60
        };
        seen[61 - count] += 1;
        let complete = compare(&rescue, &found, &games[..count])?;
        assert!(complete >= 60, "byte {place}");
    }
    assert!(seen.iter().all(|seen| *seen > 2), "{seen:?}");
    Ok(())
}

#[test]
fn a_game_that_was_replaced_in_a_lost_save_comes_out_as_it_was_before() -> Result<()> {
    let directory = Directory::new("replaced")?;
    let path = directory.0.join("games.zobrist");
    // Only a file of more than 10 MiB keeps the earlier game, and only if the large one can stay.
    let mut random = Random(0);
    let mut large = GameBuilder::new(Vec::new(), ChessPosition::default());
    let letters = (0..15_000_000).map(|_| char::from(b'0' + (random.number() >> 58) as u8));
    large.comment(letters.collect());
    let games = [large.finish(Outcome::Unknown), game(0)?, game(1)?, game(2)?];
    let before = saved(&path, 1, &games)?;
    let database = Database::open(&path)?;
    let (id, first) = (database.id(), database.saves().next().ok_or("no save")??);
    drop(database);
    let (second, new) = (NonZeroU64::new(2).ok_or("zero")?, game(9)?);
    replace_database_game(&path, id, second, &new, &games[1])?;
    let mut bytes = fs::read(&path)?;
    assert!(bytes[28..before.len()] == before[28..], "a new file");
    let state = u64::from_le_bytes(bytes[12..20].try_into()?);
    bytes[usize::try_from(state)? + 20] ^= 1;
    fs::write(&path, &bytes)?;

    let (rescue, found) = rescued(&path)?;
    assert!(found == games, "another game");
    // No list can name the game, but the report does not call this the last save.
    assert!(rescue.incomplete.is_empty() && rescue.missing.is_empty() && !rescue.is_complete());
    assert_eq!(rescue.save, RescuedSave::Earlier { saved: first.0 });
    Ok(())
}

#[test]
fn a_damaged_header_costs_no_game() -> Result<()> {
    let directory = Directory::new("header")?;
    let path = directory.0.join("games.zobrist");
    let games: Vec<_> = (0..5).map(game).collect::<Result<_>>()?;
    let sound = saved(&path, 2, &games)?;
    let (saved, _) = Database::open(&path)?.saves().next().ok_or("no save")??;
    let mut at_the_end = 0;
    for place in 0..28 {
        let mut bytes = sound.clone();
        bytes[place] ^= 0x10;
        fs::write(&path, &bytes)?;
        if (8..12).contains(&place) {
            // The file can come from a later version, whose games this one could read wrongly.
            assert!(rescued(&path).is_err());
            continue;
        }
        let (rescue, found) = rescued(&path)?;
        assert_eq!(compare(&rescue, &found, &games)?, 5, "byte {place}");
        // The changed byte can be that of the save before, as after a crash. Then the file opens.
        if Database::open(&path).is_err() {
            assert_eq!(rescue.save, RescuedSave::AtTheEnd { saved });
            assert!(!rescue.is_complete());
            at_the_end += 1;
        }
    }
    assert!(at_the_end > 20, "{at_the_end}");

    // A file without its end still has the saves before that.
    fs::write(&path, &sound[..sound.len() - 40])?;
    let (rescue, found) = rescued(&path)?;
    assert!(matches!(rescue.save, RescuedSave::Earlier { .. }));
    assert_eq!(compare(&rescue, &found, &games[..4])?, 4);
    Ok(())
}

#[test]
fn only_a_rescue_gives_out_a_part_of_the_games() -> Result<()> {
    let directory = Directory::new("only")?;
    let path = directory.0.join("games.zobrist");
    let target = directory.0.join("target");
    let games: Vec<_> = (0..4).map(game).collect::<Result<_>>()?;
    let mut bytes = saved(&path, 4, &games)?;
    bytes[40] ^= 1;
    fs::write(&path, &bytes)?;
    let task = PendingWrite::default();
    assert!(back_up_database(&path, &target, &task).is_err());
    assert!(export_pgn(&mut Database::open(&path)?, &target, &task).is_err());
    assert!(!target.exists());

    // Everything lies in the damaged block, so there is nothing to write.
    let refused = rescue_games(&path, &target, &task).unwrap_err();
    let refused = refused.get_ref().and_then(|error| error.downcast_ref());
    assert!(matches!(refused, Some(OpenError::Damaged)));
    assert!(!target.exists());

    fs::write(&target, "other")?;
    let kept = rescue_games(&path, &target, &task).unwrap_err();
    assert_eq!(kept.kind(), io::ErrorKind::AlreadyExists);
    assert!(rescue_games(&path, &path, &task).is_err());
    assert_eq!(fs::read(&target)?, b"other");
    assert!(fs::read(&path)? == bytes);
    assert_eq!(fs::read_dir(&directory.0)?.count(), 2);
    Ok(())
}

//! What the player does, and which games every file has to hold then. The library has no part in
//! the second, so that it cannot agree with its own mistakes.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{fs, io};

use zobrist_core::game::{Game, GameBuilder, Outcome, Tag};
use zobrist_core::pgn::{self, Entry};
use zobrist_core::rules::{CastlingRules, ChessPosition, Coordinates};
use zobrist_store::{
    Database, DatabaseWriter, GameKey, OpenError, PendingWrite, PgnBatch, PgnHistory, StoredGame,
    add_pgn_game, add_pgn_games, append_database_game, back_up_database, compose_collection,
    copy_games, delete_pgn_game, export_pgn, import_pgn, list_pgn_games, pgn_states,
    prepare_pgn_restore, replace_database_game, replace_pgn_game, restore_pgn_state,
    upgrade_database,
};

use crate::trace::Refusal;
use crate::{Directory, Random, Result, Tree, read_tree, write_tree};

pub const DATABASE: &str = "games.zobrist";
pub const COPY: &str = "copy.zobrist";
const OTHER: &str = "other.zobrist";
pub const PGN: &str = "club.pgn";
/// Two PGN files whose history folders have the same key. That holds in every folder.
pub const SAME_KEY: [&str; 2] = ["587fd3befe5c6ffa.pgn", "e2f3679cc5968d27.pgn"];
/// A symbolic link to the database, in the folder above that of the player.
pub const LINK: &str = "link.zobrist";
/// Where the history of PGN files lies. The library creates both folders.
pub const DATA: &str = "data/app";
/// The same for another program.
pub const OTHER_DATA: &str = "other-data";

/// What a file of the player has to hold.
#[derive(Clone, PartialEq)]
pub enum Content {
    Database(Vec<Game>),
    /// A database of an earlier format version with exactly these bytes, and its games.
    Earlier(Vec<u8>, Vec<Game>),
    /// The games, and those that the file had before each of its changes.
    Pgn(Vec<Game>, Vec<Vec<Game>>),
}

impl Content {
    pub fn games(&self) -> &[Game] {
        match self {
            Self::Database(games) | Self::Earlier(_, games) | Self::Pgn(games, _) => games,
        }
    }
}

/// The player's files. What is not here does not exist.
pub type Files = BTreeMap<&'static str, Content>;

#[derive(Clone)]
pub enum Action {
    Create(&'static str, Vec<Game>),
    Import(&'static str, &'static str),
    Append(&'static str, Game),
    /// Also creates the database.
    Batch(&'static str, Vec<Game>),
    CopyGames(&'static str, Vec<Game>),
    /// The same through the symbolic link.
    CopyThroughLink(Vec<Game>),
    /// The number counts from zero.
    Replace(&'static str, usize, Game),
    Compose(Vec<&'static str>, &'static str),
    BackUp(&'static str, &'static str),
    Upgrade(&'static str),
    /// Opens a database and reads all games.
    Read(&'static str),
    Export(&'static str, &'static str),
    /// Puts a database of an earlier format version there.
    Earlier(&'static str, Vec<u8>, Vec<Game>),
    /// Leaves behind the games what a crash leaves there just before the header names it: a whole
    /// save with all of its checksums.
    Unfinished(&'static str, Game),
    /// Leaves a header of which a crash has kept one half of the earlier one.
    Tear(&'static str),
    /// Gives a file a second name.
    Link(&'static str, &'static str),
    PgnAdd(&'static str, Game),
    /// By a program that has its history in another folder, or none.
    PgnAddBy(Option<&'static str>, &'static str, Game),
    PgnAddMany(&'static str, Vec<Game>),
    PgnBatch(&'static str, Vec<Game>),
    PgnReplace(&'static str, usize, Game),
    PgnDelete(&'static str, usize),
    /// Goes back to the last version with other games.
    PgnRestore(&'static str),
    /// Goes back to the first version that is kept, also if the file holds it already.
    PgnRestoreFirst(&'static str),
}

/// What the library has said about a save.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    /// It is done, and the earlier state of a PGN file is kept.
    Done,
    /// It is done, but the earlier state is not kept.
    Warned(String),
    /// The games are there, but may not survive a crash yet.
    Unsynced(String),
}

impl From<StoredGame> for Saved {
    fn from(stored: StoredGame) -> Self {
        let error = stored.sync_error;
        error.map_or(Self::Done, |error| Self::Unsynced(error.to_string()))
    }
}

impl From<Option<String>> for Saved {
    fn from(warning: Option<String>) -> Self {
        match warning {
            None => Self::Done,
            Some(warning) if warning.contains("power cut") => Self::Unsynced(warning),
            Some(warning) => Self::Warned(warning),
        }
    }
}

const KEY: GameKey = GameKey(&[("Site", |site| Some(site.into()))]);

fn one_based(number: usize) -> NonZeroU64 {
    NonZeroU64::MIN.saturating_add(number as u64)
}

impl Action {
    /// What the files have to hold after this.
    pub fn expect(&self, files: &mut Files) -> Result<()> {
        let games = |files: &Files, name| -> Result<Vec<Game>> {
            Ok(files.get(name).ok_or("no such file")?.games().to_vec())
        };
        if let Self::Batch(name, _) = self {
            files.entry(name).or_insert(Content::Database(vec![]));
        }
        let mut change = |name, change: &dyn Fn(&mut Vec<Game>)| -> Result<()> {
            match files.entry(name).or_insert(Content::Pgn(vec![], vec![])) {
                Content::Database(games) => change(games),
                Content::Pgn(games, earlier) => {
                    let before = games.clone();
                    change(games);
                    // A new file has no earlier state, and one that stays as it is gets no other.
                    if *games != before && (!before.is_empty() || !earlier.is_empty()) {
                        earlier.push(before);
                    }
                }
                Content::Earlier(..) => return Err("needs an upgrade".into()),
            }
            Ok(())
        };
        match self {
            Self::Append(name, game) | Self::PgnAdd(name, game) | Self::PgnAddBy(_, name, game) => {
                change(name, &|games| games.push(game.clone()))?;
            }
            // A database does not take a game twice.
            Self::Batch(name, new) | Self::CopyGames(name, new) => {
                change(name, &|games| {
                    let held = games.clone();
                    games.extend(new.iter().filter(|game| !held.contains(game)).cloned());
                })?;
            }
            Self::CopyThroughLink(new) => {
                Self::CopyGames(DATABASE, new.clone()).expect(files)?;
            }
            Self::PgnAddMany(name, new) | Self::PgnBatch(name, new) => {
                change(name, &|games| games.extend_from_slice(new))?;
            }
            Self::Replace(name, number, game) | Self::PgnReplace(name, number, game) => {
                change(name, &|games| games[*number] = game.clone())?;
            }
            Self::PgnDelete(name, number) => {
                change(name, &|games| {
                    games.remove(*number);
                })?;
            }
            Self::PgnRestore(name) => {
                let Some(Content::Pgn(games, earlier)) = files.get_mut(name) else {
                    return Err("no such file".into());
                };
                let other = earlier.iter().rev().find(|other| *other != games);
                let other = other.ok_or("no earlier state")?.clone();
                earlier.push(std::mem::replace(games, other));
            }
            Self::PgnRestoreFirst(name) => {
                let Some(Content::Pgn(games, earlier)) = files.get_mut(name) else {
                    return Err("no such file".into());
                };
                let first = earlier.first().ok_or("no earlier state")?.clone();
                if *games != first {
                    earlier.push(std::mem::replace(games, first));
                }
            }
            Self::Create(name, games) => {
                files.insert(name, Content::Database(games.clone()));
            }
            Self::Earlier(name, bytes, games) => {
                files.insert(name, Content::Earlier(bytes.clone(), games.clone()));
            }
            Self::Upgrade(name) => {
                files.insert(name, Content::Database(games(files, name)?));
            }
            Self::Import(from, to) | Self::BackUp(from, to) => {
                files.insert(to, Content::Database(games(files, from)?));
            }
            Self::Unfinished(..) | Self::Tear(_) | Self::Read(_) => {}
            Self::Link(from, to) => {
                files.insert(to, files[from].clone());
            }
            Self::Export(from, to) => {
                files.insert(to, Content::Pgn(games(files, from)?, vec![]));
            }
            Self::Compose(from, to) => {
                let games: Result<Vec<_>> = from.iter().map(|from| games(files, from)).collect();
                files.insert(to, Content::Database(games?.concat()));
            }
        }
        Ok(())
    }

    /// Lets the library do it. The files are those before.
    #[expect(clippy::too_many_lines, reason = "one arm for each action")]
    pub fn run(&self, root: &Path, files: &Files) -> Result<Saved> {
        let task = PendingWrite::default();
        let data = root.join(DATA);
        let history = PgnHistory {
            root: &data,
            captured_at: 1_798_800_000,
        };
        let held = |name, number: usize| -> Result<Game> {
            Ok(files.get(name).ok_or("no such file")?.games()[number].clone())
        };
        let id = |path: &Path| Database::open(path).map(|database| database.id());
        let batch = |games: &[Game]| -> io::Result<PgnBatch> {
            let mut batch = PgnBatch::new()?;
            games.iter().try_for_each(|game| batch.push_game(game))?;
            Ok(batch)
        };
        match self {
            Self::Create(name, games) => {
                let mut writer = DatabaseWriter::create(&root.join(name))?;
                games.iter().try_for_each(|game| writer.push(game))?;
                writer.finish()?;
            }
            Self::Import(from, to) => {
                let imported = import_pgn(&root.join(from), &root.join(to), |_| Ok(()));
                imported.map_err(|error| format!("{error:?}"))?;
            }
            Self::Append(name, game) => {
                return Ok(append_database_game(&root.join(name), game)?.into());
            }
            Self::Batch(name, games) => {
                let path = root.join(name);
                let database = path.exists().then(|| id(&path)).transpose()?;
                let report = batch(games)?.add_new_to_database(&path, database, KEY, |_| Ok(()))?;
                if report.added + report.skipped != games.len() as u64 {
                    return Err("a game was left out".into());
                }
            }
            Self::CopyGames(name, games) => {
                copy_games(games, &root.join(name), &task)?;
            }
            Self::CopyThroughLink(games) => {
                copy_games(games, &root.with_file_name(LINK), &task)?;
            }
            Self::Replace(name, number, game) => {
                let path = root.join(name);
                let held = held(name, *number)?;
                let number = one_based(*number);
                return Ok(replace_database_game(&path, id(&path)?, number, game, &held)?.into());
            }
            Self::Compose(from, to) => {
                let from: Vec<PathBuf> = from.iter().map(|from| root.join(from)).collect();
                compose_collection(&from, &root.join(to), &task)?;
            }
            Self::BackUp(from, to) => {
                back_up_database(&root.join(from), &root.join(to), &task)?;
            }
            Self::Upgrade(name) => upgrade_database(&root.join(name), &task)?,
            Self::Export(from, to) => {
                export_pgn(
                    &mut Database::open(&root.join(from))?,
                    &root.join(to),
                    &task,
                )?;
            }
            Self::Earlier(name, bytes, _) => fs::write(root.join(name), bytes)?,
            Self::Unfinished(name, game) => {
                let path = root.join(name);
                let before = fs::read(&path)?;
                append_database_game(&path, game)?;
                let mut bytes = fs::read(&path)?;
                bytes[..before.len()].copy_from_slice(&before);
                fs::write(path, bytes)?;
            }
            Self::Tear(name) => {
                let mut bytes = fs::read(root.join(name))?;
                // The file ends with both headers.
                let earlier = bytes.len() - 32;
                bytes.copy_within(earlier..earlier + 8, 12);
                fs::write(root.join(name), bytes)?;
            }
            Self::Read(name) => {
                let found = read_database(&root.join(name))?;
                if !found.starts_with(files[name].games()) {
                    return Err("other games".into());
                }
            }
            Self::Link(from, to) => fs::hard_link(root.join(from), root.join(to))?,
            Self::PgnAdd(name, game) => {
                return Ok(add_pgn_game(&root.join(name), game, Some(history))?
                    .1
                    .into());
            }
            Self::PgnAddBy(data, name, game) => {
                let data = data.map(|data| root.join(data));
                let history = data.as_deref().map(|root| PgnHistory { root, ..history });
                return Ok(add_pgn_game(&root.join(name), game, history)?.1.into());
            }
            Self::PgnAddMany(name, games) => {
                let supply =
                    |add: &mut dyn FnMut(&Game) -> io::Result<()>| games.iter().try_for_each(add);
                return Ok(add_pgn_games(&root.join(name), Some(history), supply)?
                    .1
                    .into());
            }
            Self::PgnBatch(name, games) => {
                let batch = batch(games)?;
                return Ok(batch.append_to(&root.join(name), Some(history))?.1.into());
            }
            Self::PgnReplace(name, number, game) => {
                let held = held(name, *number)?;
                let number = one_based(*number);
                let path = root.join(name);
                let history = Some(history);
                return Ok(replace_pgn_game(&path, number, game, Some(&held), history)?.into());
            }
            Self::PgnDelete(name, number) => {
                let path = root.join(name);
                let (_, _, version) = list_pgn_games(&path)?;
                delete_pgn_game(&path, one_based(*number), &version, history)?;
            }
            Self::PgnRestore(name) => {
                let path = root.join(name);
                let now = read_pgn(&fs::read(&path)?)?;
                // A crash can leave the current games as an earlier state too.
                for state in pgn_states(&path, &data)? {
                    let stamp = prepare_pgn_restore(&path, &data, state.number)?;
                    restore_pgn_state(&path, history, state.number, &stamp)?;
                    if read_pgn(&fs::read(&path)?)? != now {
                        return Ok(Saved::Done);
                    }
                }
                return Err("no state with other games".into());
            }
            Self::PgnRestoreFirst(name) => {
                let path = root.join(name);
                let stamp = prepare_pgn_restore(&path, &data, 1)?;
                restore_pgn_state(&path, history, 1, &stamp)?;
            }
        }
        Ok(Saved::Done)
    }
}

/// All games of a PGN, which must hold nothing else.
pub fn read_pgn(bytes: &[u8]) -> Result<Vec<Game>> {
    let mut games = Vec::new();
    let mut other = None;
    pgn::read_games(bytes, |entry| match entry {
        Entry::Game {
            game,
            problem: None,
            left_out,
            ..
        } if left_out.is_empty() => games.push(*game),
        Entry::Game { number, .. } => other = Some(format!("game {number} is not whole")),
        Entry::StrayText { .. } => other = Some("text without a game".to_owned()),
    })?;
    other.map_or(Ok(games), |other| Err(other.into()))
}

/// All games of a database, each read in order and some of them also by their number, after every
/// checksum was compared.
pub fn read_database(path: &Path) -> Result<Vec<Game>, OpenError> {
    let mut database = Database::open(path)?;
    database.verify()?;
    database.verify_index()?;
    let games: Vec<_> = database.games()?.collect::<Result<_, _>>()?;
    for number in [games.len() / 2, games.len().saturating_sub(1)] {
        let found = database.games_starting_at(one_based(number))?.next();
        if found.transpose()?.as_ref() != games.get(number) {
            return Err(OpenError::Damaged);
        }
    }
    Ok(games)
}

/// Whether the player still finds the same games in the files.
pub fn is_unchanged(root: &Path, files: &Files) -> bool {
    files.iter().all(|(name, content)| {
        let path = root.join(name);
        let games = match content {
            Content::Pgn(..) => fs::read(path).ok().and_then(|bytes| read_pgn(&bytes).ok()),
            Content::Database(_) | Content::Earlier(..) => read_database(&path).ok(),
        };
        games.as_deref() == Some(content.games())
    })
}

/// Fails if one of the last three versions of a PGN file is not among its earlier states. The folder
/// is written once more.
pub fn check_history(root: &Path, name: &str, content: &Content) -> Result<()> {
    let Content::Pgn(_, earlier) = content else {
        return Err("no PGN file".into());
    };
    let (path, data) = (root.join(name), root.join(DATA));
    let history = PgnHistory {
        root: &data,
        captured_at: 1_798_800_000,
    };
    let tree = read_tree(root)?;
    let mut wanted: Vec<_> = earlier.iter().rev().take(3).collect();
    let states = pgn_states(&path, &data)?;
    for state in &states {
        if wanted.is_empty() {
            break;
        }
        let found = read_state(root, name, history, state.number, &tree)?;
        wanted.retain(|wanted| **wanted != found);
    }
    if wanted.is_empty() {
        return Ok(());
    }
    Err(format!("the {} earlier states lack a version", states.len()).into())
}

/// All earlier states of a PGN file in the history of this folder. The folder is written once more.
pub fn earlier_states(root: &Path, name: &str, data: &str) -> Result<Vec<Vec<Game>>> {
    let data = root.join(data);
    let history = PgnHistory {
        root: &data,
        captured_at: 1_798_800_000,
    };
    let tree = read_tree(root)?;
    let states = pgn_states(&root.join(name), &data)?;
    let states = states.iter().map(|state| state.number);
    states
        .map(|number| read_state(root, name, history, number, &tree))
        .collect()
}

fn read_state(
    root: &Path,
    name: &str,
    history: PgnHistory<'_>,
    number: u64,
    tree: &Tree,
) -> Result<Vec<Game>> {
    let path = root.join(name);
    let stamp = prepare_pgn_restore(&path, history.root, number)?;
    restore_pgn_state(&path, history, number, &stamp)?;
    let found = read_pgn(&fs::read(&path)?)?;
    // This change has added a state as well, and only the last 20 stay.
    write_tree(root, tree)?;
    Ok(found)
}

/// Every game differs from every other one, also from other versions of itself.
pub fn game(number: u64, version: u64, noise: usize) -> Result<Game> {
    let mut random = Random::new(number * 1000 + version);
    let tags = [
        ("Event", format!("Club night {}", number % 3)),
        ("Site", format!("https://example.org/{number}/{version}")),
        ("White", format!("Player {}", random.below(40))),
        ("Black", format!("Player {}", random.below(40))),
    ];
    let tags = tags.map(|(name, value)| Tag {
        name: name.to_owned(),
        value,
    });
    let mut game = GameBuilder::new(tags.into(), ChessPosition::default());
    for _ in 0..10 + random.below(20) {
        let moves = game.position().legal_moves();
        if moves.is_empty() {
            break;
        }
        let chosen = moves[random.below(moves.len())];
        let chosen = Coordinates::of(chosen, CastlingRules::Standard);
        game.play_uci(chosen).map_err(|_| "an illegal move")?;
    }
    let letter = |_| char::from(b'0' + u8::try_from(random.below(64)).unwrap_or_default());
    let text: String = (0..8 + noise).map(letter).collect();
    game.comment(text.replace(['{', '}', ';', '\\', '[', ']'], "-"));
    Ok(game.finish(Outcome::Unknown))
}

/// The files at the start, and the saves that are tried.
pub struct Plan {
    pub prepare: Vec<Action>,
    pub steps: Vec<Action>,
    /// What the player saves if the only step has failed and changed nothing.
    pub instead: Option<Action>,
    /// Calls that this drive does not know, and the error that it returns.
    pub unknown: Vec<Refusal>,
}

impl Plan {
    /// The plan with this name. What follows the slash is the size or the kind.
    pub fn named(name: &str) -> Result<Self> {
        let (operation, size) = name.split_once('/').ok_or("no size")?;
        if operation == "interrupted" || operation == "following" {
            return Self::of_two(size, operation == "following");
        }
        if operation == "pgn-one" || operation == "pgn-other" {
            return Self::of_one(operation == "pgn-one", size);
        }
        let games = |count: u64, noise| -> Result<Vec<Game>> {
            (0..count).map(|number| game(number, 0, noise)).collect()
        };
        // From 128 games on a database has an index. More than 10 MiB take another way to replace
        // a game, and then a part of 64 MiB that holds the game decides whether the file grows.
        let many = match size {
            "index" => games(200, 0)?,
            // A damaged first block can hide later games without hiding the tag dictionary.
            "unindexed" => games(1, 20_000)?,
            "large" => games(40, 300_000)?,
            _ => games(6, 0)?,
        };
        // After a failed save the next game is a little shorter. It covers only a part of each write
        // of the first one.
        let noise = |number: u16| match size {
            "after-failure" => 1200 - 50 * usize::from(number),
            _ => 40,
        };
        let new = |number| game(1000 + u64::from(number), 1, noise(number));
        let some = vec![new(0)?, new(1)?, new(2)?];
        let mut instead = None;
        let mut unknown = Vec::new();
        let refuse = |call: &str, error| Refusal {
            call: call.to_owned(),
            number: None,
            error,
        };
        let mut prepare = vec![Action::Create(DATABASE, many.clone())];
        let mut steps = match operation {
            "create" => vec![prepare.remove(0)],
            "import" => {
                prepare.push(Action::Export(DATABASE, "source.pgn"));
                vec![Action::Import("source.pgn", COPY)]
            }
            "append" => vec![
                Action::Append(DATABASE, new(3)?),
                Action::Append(DATABASE, new(4)?),
            ],
            "batch" if size == "new" => vec![Action::Batch(COPY, some)],
            "batch" => vec![
                Action::Batch(DATABASE, some),
                Action::Batch(DATABASE, vec![new(5)?]),
            ],
            "copy-games" => vec![Action::CopyGames(DATABASE, some)],
            "replace" => {
                prepare.push(Action::Append(DATABASE, new(3)?));
                prepare.push(Action::Append(DATABASE, new(4)?));
                // The last games of a large file have a small part of their own.
                vec![
                    Action::Replace(DATABASE, many.len() + 1, new(6)?),
                    Action::Replace(DATABASE, 1, new(7)?),
                ]
            }
            "copy" => vec![Action::Compose(vec![DATABASE], COPY)],
            "merge" => {
                prepare.push(Action::Create(OTHER, some));
                vec![Action::Compose(vec![DATABASE, OTHER], COPY)]
            }
            "backup" => {
                prepare.push(Action::Append(DATABASE, new(3)?));
                prepare.push(Action::Replace(DATABASE, 0, new(4)?));
                vec![Action::BackUp(DATABASE, COPY)]
            }
            "upgrade" => {
                prepare = vec![earlier(size, many)?];
                vec![Action::Upgrade(DATABASE)]
            }
            "open" => {
                prepare.push(Action::Append(DATABASE, new(3)?));
                vec![Action::Read(DATABASE)]
            }
            "export" => vec![Action::Export(DATABASE, PGN)],
            "two-names" => {
                prepare.push(Action::Link(DATABASE, OTHER));
                vec![Action::Append(DATABASE, new(3)?)]
            }
            _ if operation.starts_with("pgn-") => {
                let pgn = pgn_plan(operation, many, [new(0)?, new(1)?], some)?;
                prepare = pgn.0;
                pgn.1
            }
            _ => return Err("no such plan".into()),
        };
        match size {
            "after-failure" => instead = steps.pop(),
            "after-crash" => prepare.push(Action::Unfinished(DATABASE, new(8)?)),
            "torn" => prepare.push(Action::Tear(DATABASE)),
            "no-exchange" => unknown.push(refuse("renameat2", "EINVAL")),
            "no-links" => unknown.push(refuse("linkat", "EPERM")),
            // Nothing there gives a file a name that is free only.
            "plain" => unknown.extend([refuse("renameat2", "EINVAL"), refuse("linkat", "EPERM")]),
            _ => {}
        }
        Ok(Self {
            prepare,
            steps,
            instead,
            unknown,
        })
    }

    /// One program adds a game to a PGN file, or another one does the same, where files cannot be
    /// exchanged.
    fn of_one(first: bool, size: &str) -> Result<Self> {
        let (number, data) = if first {
            (1000, DATA)
        } else {
            (9000, OTHER_DATA)
        };
        let prepare = if size == "new" {
            vec![]
        } else {
            let many = (0..6).map(|number| game(number, 0, 0));
            vec![Action::PgnAddMany(PGN, many.collect::<Result<_>>()?)]
        };
        let refuse = |call: &str, error| Refusal {
            call: call.to_owned(),
            number: None,
            error,
        };
        Ok(Self {
            prepare,
            steps: vec![Action::PgnAddBy(
                (size == "history").then_some(data),
                PGN,
                game(number, 1, 40)?,
            )],
            instead: None,
            unknown: vec![refuse("renameat2", "EINVAL"), refuse("linkat", "EPERM")],
        })
    }

    /// A save that gives a file its name, or the one that follows if a program was killed during the
    /// first. That one relies on a name that nobody may have synced.
    fn of_two(name: &str, following: bool) -> Result<Self> {
        let [one, two, three] = [game(1001, 1, 40)?, game(1002, 1, 40)?, game(1003, 1, 40)?];
        let some = vec![one.clone(), two];
        let many: Vec<_> = (0..6)
            .map(|number| game(number, 0, 0))
            .collect::<Result<_>>()?;
        let mut prepare = match name {
            "create" => vec![],
            "upgrade" => vec![earlier("5", vec![])?],
            _ if name.starts_with("pgn-") => vec![Action::PgnAddMany(PGN, many.clone())],
            "rewritten-again" => vec![Action::Create(DATABASE, vec![])],
            _ => vec![Action::Create(DATABASE, many.clone())],
        };
        let append = Action::Append(DATABASE, three.clone());
        let (first, second) = match name {
            "create" => (Action::Create(DATABASE, many), append),
            "upgrade" => (Action::Upgrade(DATABASE), append),
            "replace" => (Action::Replace(DATABASE, 1, one), append),
            // A file with two names is not changed in place.
            "import" | "import-again" | "copy-games-again" => {
                prepare.push(Action::Link(DATABASE, OTHER));
                match name {
                    "import" => (Action::Batch(DATABASE, some), append),
                    "import-again" => (
                        Action::Batch(DATABASE, some.clone()),
                        Action::Batch(DATABASE, some),
                    ),
                    _ => (
                        Action::CopyGames(DATABASE, some.clone()),
                        Action::CopyGames(DATABASE, some),
                    ),
                }
            }
            "linked" => (
                Action::Replace(DATABASE, 1, one),
                Action::CopyThroughLink(vec![three]),
            ),
            "added-again" | "second-name-again" => (
                Action::CopyGames(DATABASE, some.clone()),
                Action::CopyGames(DATABASE, some),
            ),
            // The sixth of these games still goes into the file. What the earlier saves left there
            // is then so much that the next save writes a new file.
            "rewritten-again" => {
                for number in 0..5 {
                    prepare.push(Action::Append(DATABASE, game(number, 0, 300_000)?));
                }
                let last = vec![game(5, 0, 300_000)?];
                (
                    Action::CopyGames(DATABASE, last.clone()),
                    Action::CopyGames(DATABASE, last),
                )
            }
            "pgn-add" => (
                Action::PgnAdd(PGN, one),
                Action::PgnAdd(PGN, game(1004, 1, 40)?),
            ),
            "pgn-replace-again" => (
                Action::PgnReplace(PGN, 2, one.clone()),
                Action::PgnReplace(PGN, 2, one),
            ),
            "pgn-restore-again" => {
                prepare.push(Action::PgnDelete(PGN, 1));
                (Action::PgnRestoreFirst(PGN), Action::PgnRestoreFirst(PGN))
            }
            _ => return Err("no such plan".into()),
        };
        let step = if following {
            prepare.push(first);
            if name == "second-name-again" {
                prepare.push(Action::Link(DATABASE, OTHER));
            }
            second
        } else {
            first
        };
        Ok(Self {
            prepare,
            steps: vec![step],
            instead: None,
            unknown: Vec::new(),
        })
    }

    /// Puts the files there that the player has before the first save.
    pub fn start(&self, root: &Path) -> Result<Tree> {
        fs::create_dir(root.join("tmp"))?;
        let mut files = Files::new();
        for action in &self.prepare {
            action.run(root, &files)?;
            action.expect(&mut files)?;
        }
        read_tree(root)
    }

    /// What the files have to hold before the first save and after each one, and at last what they
    /// hold after the one that the player does instead.
    pub fn expected(&self) -> Result<Vec<Files>> {
        let mut files = Files::new();
        for action in &self.prepare {
            action.expect(&mut files)?;
        }
        let mut expected = vec![files.clone()];
        for action in &self.steps {
            action.expect(&mut files)?;
            expected.push(files.clone());
        }
        if let Some(instead) = &self.instead {
            let mut files = expected[0].clone();
            instead.expect(&mut files)?;
            expected.push(files);
        }
        Ok(expected)
    }
}

/// What a player does with a PGN file before the saves, and the saves.
fn pgn_plan(
    operation: &str,
    many: Vec<Game>,
    [first, second]: [Game; 2],
    some: Vec<Game>,
) -> Result<(Vec<Action>, Vec<Action>)> {
    let mut prepare = vec![Action::PgnAddMany(PGN, many.clone())];
    let steps = match operation {
        "pgn-create" => {
            prepare.clear();
            vec![Action::PgnAdd(PGN, first), Action::PgnAdd(PGN, second)]
        }
        "pgn-add" => vec![Action::PgnAdd(PGN, first), Action::PgnAdd(PGN, second)],
        // The file is there, but nobody has kept an earlier state of it yet.
        "pgn-first-history" => {
            prepare = vec![
                Action::Create(DATABASE, many),
                Action::Export(DATABASE, PGN),
            ];
            let adds = some.into_iter().map(|game| Action::PgnAdd(PGN, game));
            adds.collect()
        }
        // The first file has a folder without a state, and the second one has one with a state.
        "pgn-same-key" => {
            prepare = vec![
                Action::PgnAdd(SAME_KEY[0], first.clone()),
                Action::PgnAdd(SAME_KEY[1], first),
                Action::PgnAdd(SAME_KEY[1], second.clone()),
            ];
            vec![Action::PgnAdd(SAME_KEY[0], second)]
        }
        "pgn-add-many" => vec![Action::PgnAddMany(PGN, some)],
        "pgn-batch" => vec![Action::PgnBatch(PGN, some)],
        "pgn-replace" => vec![
            Action::PgnReplace(PGN, 2, first),
            Action::PgnReplace(PGN, 2, second),
        ],
        "pgn-delete" => vec![Action::PgnDelete(PGN, 1), Action::PgnDelete(PGN, 0)],
        "pgn-restore" => {
            prepare.push(Action::PgnDelete(PGN, 1));
            vec![Action::PgnRestore(PGN), Action::PgnRestore(PGN)]
        }
        _ => return Err("no such plan".into()),
    };
    Ok((prepare, steps))
}

/// A database of an earlier version. The large ones and those with an index have version 5.
fn earlier(version: &str, games: Vec<Game>) -> Result<Action> {
    let stored: Option<(&[u8], usize)> = match version {
        "1" => Some((include_bytes!("../fixtures/version-1.zobrist"), 2)),
        "2" => Some((include_bytes!("../fixtures/version-2.zobrist"), 130)),
        "3" => Some((include_bytes!("../fixtures/version-3.zobrist"), 201)),
        "4" => Some((include_bytes!("../fixtures/version-4.zobrist"), 201)),
        "5" => Some((include_bytes!("../fixtures/version-5.zobrist"), 3)),
        _ => None,
    };
    let folder = Directory::new(&format!("earlier-{version}"))?;
    let path = folder.beside("games");
    if let Some((bytes, count)) = stored {
        fs::write(&path, bytes)?;
        upgrade_database(&path, &PendingWrite::default())?;
        let games = read_database(&path)?;
        if games.len() != count {
            return Err(format!("version {version} has {} games", games.len()).into());
        }
        return Ok(Action::Earlier(DATABASE, bytes.to_vec(), games));
    }
    let mut writer = DatabaseWriter::create(&path)?;
    games.iter().try_for_each(|game| writer.push(game))?;
    writer.finish()?;
    let mut bytes = fs::read(&path)?;
    as_version_5(&mut bytes)?;
    Ok(Action::Earlier(DATABASE, bytes, games))
}

/// Takes the name of the only save out of a database and makes the checksums fit.
fn as_version_5(bytes: &mut Vec<u8>) -> Result<()> {
    let state = usize::try_from(u64::from_le_bytes(bytes[12..20].try_into()?))?;
    // Later versions keep more behind the state.
    let length = u32::from_le_bytes(bytes[20..24].try_into()?);
    bytes.truncate(state + usize::try_from(length)?);
    bytes.drain(state + 24..state + 32);
    let checksum = crc32fast::hash(&bytes[state..state + 24]);
    bytes[state + 24..state + 28].copy_from_slice(&checksum.to_le_bytes());
    let length = u32::try_from(bytes.len() - state)?;
    let checksum = crc32fast::hash(&bytes[state..]);
    bytes[8..12].copy_from_slice(&5_u32.to_le_bytes());
    bytes[20..24].copy_from_slice(&length.to_le_bytes());
    bytes[24..28].copy_from_slice(&checksum.to_le_bytes());
    Ok(())
}

/// Saves in every file that is there once more, as a player does after the crash, and compares all
/// games again.
pub fn save_again(root: &Path, files: &Files) -> Result<()> {
    let extra = game(5000, 0, 20)?;
    for name in files.keys() {
        let action = match &files[name] {
            Content::Database(_) => Action::Append(name, extra.clone()),
            Content::Earlier(..) => Action::Upgrade(name),
            Content::Pgn(..) => Action::PgnAdd(name, extra.clone()),
        };
        let mut after = files.clone();
        action.expect(&mut after)?;
        if action.run(root, files)? != Saved::Done {
            return Err("the next save is not done".into());
        }
        let path = root.join(name);
        let games = match &after[name] {
            Content::Pgn(..) => read_pgn(&fs::read(&path)?)?,
            Content::Database(_) | Content::Earlier(..) => read_database(&path)?,
        };
        if games != after[name].games() {
            return Err(format!("{name} has other games after the next save").into());
        }
    }
    Ok(())
}

/// Endless random saves for a program that somebody kills. They depend only on the step.
pub fn random_action(name: &'static str, step: u64, files: &Files) -> Result<Action> {
    let mut random = Random::new(step);
    let (held, earlier) = match files.get(name) {
        Some(Content::Pgn(games, earlier)) => (games.as_slice(), earlier.as_slice()),
        Some(content) => (content.games(), Default::default()),
        None => Default::default(),
    };
    let new = |place| game(10 * step + place, 2, 60);
    let some = || -> Result<Vec<_>> { (1..4).map(new).collect() };
    let place = random.below(held.len().max(1));
    let pgn = Path::new(name).extension().is_some_and(|own| own == "pgn");
    let kind = random.below(20);
    if !pgn {
        return Ok(match kind {
            0..9 => Action::Append(name, new(0)?),
            9..12 => Action::Batch(name, some()?),
            12 => Action::CopyGames(name, some()?),
            _ => Action::Replace(name, place, new(0)?),
        });
    }
    Ok(match kind {
        0..8 => Action::PgnAdd(name, new(0)?),
        8..10 => Action::PgnBatch(name, some()?),
        10..14 if !held.is_empty() => Action::PgnReplace(name, place, new(0)?),
        14..17 if held.len() > 1 => Action::PgnDelete(name, place),
        17.. if earlier.iter().any(|earlier| earlier != held) => Action::PgnRestore(name),
        _ => Action::PgnAddMany(name, some()?),
    })
}

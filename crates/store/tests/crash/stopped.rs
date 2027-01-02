//! Another program saves while one stands still, after each of its calls in turn. Programs that are
//! killed at random moments meet the few microseconds between two calls only by luck.

use std::path::Path;
use std::time::Duration;
use std::{fs, thread};

use zobrist_core::game::Game;
use zobrist_core::pgn::write_game;
use zobrist_store::{
    Database, DatabaseWriter, PendingWrite, PgnHistory, add_pgn_game, append_database_game,
    export_pgn,
};

use crate::killed::lock_of;
use crate::plan::{
    self, COPY, Content, DATA, DATABASE, OTHER_DATA, PGN, Plan, earlier_states, game,
    read_database, read_pgn,
};
use crate::refused::save;
use crate::trace::{Call, Refusal, Stopped, record};
use crate::{Counts, Directory, Result, Tree, UNCOUNTED, fault, saver, write_tree};

pub fn stop_at_each_call(name: &str) -> Result<Counts> {
    let (_, operation) = name.split_once('/').ok_or("no operation")?;
    let (plan_name, file) = match operation {
        "open-torn" => ("open/torn".to_owned(), DATABASE),
        "copy" => ("copy/small".to_owned(), COPY),
        "replace-no-exchange" => ("replace/no-exchange".to_owned(), DATABASE),
        "pgn-no-exchange" => ("pgn-add/no-exchange".to_owned(), PGN),
        _ if operation.starts_with("pgn-") => (format!("{operation}/small"), PGN),
        _ => (format!("{operation}/small"), DATABASE),
    };
    let plan = Plan::named(&plan_name)?;
    let expected = plan.expected()?;
    let folder = Directory::new(name)?;
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    let start = plan.start(&root)?;
    let (calls, _) = save(&plan_name, &folder, &start, &plan.unknown)?;
    let path = root.join(file);
    let other = game(9000, 1, 40)?;
    let mut counts = Counts::new();
    // Where files cannot be exchanged, what a program without this library saves at the last moment
    // is overwritten.
    let others: &[fn(&Path, &Game) -> Result<()>] = match file {
        PGN if operation != "pgn-no-exchange" => &[save_too, save_without_library],
        _ => &[save_too],
    };
    for (call, save_other) in calls
        .iter()
        .flat_map(|call| others.iter().map(move |save| (call, save)))
    {
        // A lock ends when its file is closed, so a close counts.
        if call.refused || ["lseek", "fcntl", "dup"].contains(&call.name.as_str()) {
            continue;
        }
        write_tree(&root, &start)?;
        fs::write(&report, "")?;
        let command = saver(&plan_name, &root, &report)?;
        let Some(stopped) = Stopped::after(&log, &plan.unknown, &call.name, call.number, &command)?
        else {
            *counts.entry("missed-stops").or_default() += 1;
            continue;
        };
        let saved = save_other(&path, &other);
        stopped.go_on()?;
        *counts.entry("stops").or_default() += 1;
        if saved.is_ok() {
            *counts.entry("saves-of-others").or_default() += 1;
        }

        let reports = fs::read_to_string(&report)?;
        let failed = reports.lines().any(|line| line.starts_with("failed"));
        // Each step has one line, and the first one says only that the program is ready.
        let done = reports.lines().count() - 1 - usize::from(failed);
        *counts.entry("refused-saves").or_default() += u64::from(failed);
        let what = format!(
            "{name}, stopped after {}. It says {reports:?}, and the other one {saved:?}",
            call.text
        );
        if failed && operation.starts_with("open") {
            return Err(fault(format!("{what}: it could not read")));
        }
        let mut games = match fs::read(&path) {
            Ok(bytes) if file == PGN => read_pgn(&bytes)?,
            Ok(_) => read_database(&path).map_err(|error| fault(format!("{what}: {error}")))?,
            Err(_) => Vec::new(),
        };
        if saved.is_ok() {
            let place = games.iter().position(|game| *game == other);
            games.remove(place.ok_or_else(|| fault(format!("{what}: its game is missing")))?);
        }
        // A save that failed can still be there.
        let mut right = expected[done..].iter().take(1 + usize::from(failed));
        if !right.any(|files| files.get(file).map_or(&[][..], Content::games) == games) {
            return Err(fault(format!("{what}: {} other games", games.len())));
        }
        for entry in fs::read_dir(&root)? {
            let entry = entry?.file_name();
            let named = |name: &&str| entry == **name;
            if !["data", "tmp", file].iter().any(named)
                && !start.contains_key(&*entry.to_string_lossy())
            {
                return Err(fault(format!(
                    "{what}: nobody asked for {}",
                    entry.display()
                )));
            }
        }
    }
    Ok(counts)
}

/// What the other program does: it adds a game, or creates the file with it.
fn save_too(path: &Path, game: &Game) -> Result<()> {
    if path.extension().is_some_and(|extension| extension == "pgn") {
        add_pgn_game(path, game, None)?;
    } else if path.try_exists()? {
        append_database_game(path, game)?;
    } else {
        let mut writer = DatabaseWriter::create(path)?;
        writer.push(game)?;
        writer.finish()?;
    }
    Ok(())
}

/// The same by a program that does not know this library and its lock. It puts a whole new file at the
/// path, as an editor does.
fn save_without_library(path: &Path, game: &Game) -> Result<()> {
    let mut games = if path.try_exists()? {
        fs::read(path)?
    } else {
        Vec::new()
    };
    games.push(b'\n');
    write_game(game, &mut games)?;
    let new = path.with_file_name("tmp").join("new.pgn");
    fs::write(&new, games)?;
    Ok(fs::rename(new, path)?)
}

/// Two programs that each add a game to one PGN file, where files cannot be exchanged.
struct Pair {
    name: String,
    folder: Directory,
    start: Tree,
    first: Saver,
    other: Saver,
}

struct Saver {
    plan: String,
    /// What the drive refuses this program.
    refusals: Vec<Refusal>,
    calls: Vec<Call>,
    /// The games before and after its save.
    games: [Vec<Game>; 2],
}

impl Pair {
    /// The size says whether they have histories, in a folder each, and whether the file is new.
    fn new(name: &str, size: &str, has_locks: [bool; 2]) -> Result<Self> {
        let folder = Directory::new(name)?;
        let start = Plan::named(&format!("pgn-one/{size}"))?.start(&folder.root())?;
        let saver = |plan: String, has_locks: bool| -> Result<Saver> {
            let planned = Plan::named(&plan)?;
            let mut refusals = planned.unknown.clone();
            let (mut calls, _) = save(&plan, &folder, &start, &refusals)?;
            if !has_locks {
                // The history lies on the player's own drive, which has locks. They come first.
                let of_history = calls.iter().filter(|call| {
                    call.text.contains("data/") && call.text.ends_with("LOCK_EX|LOCK_NB")
                });
                refusals.push(Refusal {
                    call: "flock".to_owned(),
                    number: Some(of_history.map(|call| call.number).max().unwrap_or_default() + 1),
                    error: "EOPNOTSUPP",
                });
                let (refused, reports) = save(&plan, &folder, &start, &refusals)?;
                // A history that could not be locked would give a warning.
                let is_refused = |call: &Call| call.name == "flock" && call.refused;
                if reports != ["done"] || !refused.iter().any(is_refused) {
                    return Err(format!("{plan} without locks says {reports:?}").into());
                }
                calls = refused;
            }
            let games = planned.expected()?.into_iter().map(|files| {
                let games = files.get(PGN).map_or(&[][..], Content::games);
                games.to_vec()
            });
            let games = games.collect::<Vec<_>>().try_into();
            Ok(Saver {
                plan,
                refusals,
                calls,
                games: games.map_err(|_| "more than one save")?,
            })
        };
        let first = saver(format!("pgn-one/{size}"), has_locks[0])?;
        let other = saver(format!("pgn-other/{size}"), has_locks[1])?;
        Ok(Self {
            name: format!("{name} with {size}"),
            folder,
            start,
            first,
            other,
        })
    }

    /// Lets the first program stand still after each of its calls in turn.
    fn stop(&self, mut then: impl FnMut(&str, Stopped<'_>) -> Result<()>) -> Result<()> {
        let log = self.folder.beside("log");
        for call in &self.first.calls {
            // To stop at a call would undo the refusal of others with its name.
            let refused = |refusal: &Refusal| refusal.call == call.name;
            if ["lseek", "fcntl", "dup"].contains(&call.name.as_str())
                || self.first.refusals.iter().any(refused)
            {
                continue;
            }
            then(
                &format!("{}, stopped after {}", self.name, call.text),
                self.stop_after(call, &log)?,
            )?;
        }
        Ok(())
    }

    /// Starts the first program in the folder of the start. It stands still after this call.
    fn stop_after<'a>(&self, call: &Call, log: &'a Path) -> Result<Stopped<'a>> {
        let (root, report) = (self.folder.root(), self.folder.beside("report"));
        write_tree(&root, &self.start)?;
        fs::write(&report, "")?;
        let command = saver(&self.first.plan, &root, &report)?;
        let refusals = &self.first.refusals;
        let stopped = Stopped::after(log, refusals, &call.name, call.number, &command)?;
        stopped.ok_or_else(|| format!("no stop after {}", call.text).into())
    }

    /// Whether the first program has said that its game is saved.
    fn first_is_done(&self) -> Result<bool> {
        let reports = fs::read_to_string(self.folder.beside("report"))?;
        Ok(reports.lines().any(|line| line == "done"))
    }

    /// Lets the other program save. Returns what it says if its save fails.
    fn save_too(&self) -> Result<Option<String>> {
        let report = self.folder.beside("other-report");
        fs::write(&report, "")?;
        let command = saver(&self.other.plan, &self.folder.root(), &report)?;
        record(
            &self.folder.beside("other-log"),
            &self.other.refusals,
            &command,
        )?;
        let reports = fs::read_to_string(report)?;
        match reports.lines().collect::<Vec<_>>()[..] {
            ["start", "done"] => Ok(None),
            ["start", said] if said.starts_with("failed ") => Ok(Some(said.to_owned())),
            _ => Err(format!("the other program says {reports:?}").into()),
        }
    }

    /// The other program saves while the first one stands still, which is refused, and then again.
    fn save_too_and_again(&self, stopped: Stopped<'_>) -> Result<()> {
        let refused = self.save_too()?;
        stopped.go_on()?;
        match (refused, self.save_too()?) {
            (Some(_), None) => Ok(()),
            said => Err(format!("the other program says {said:?}").into()),
        }
    }

    /// This program saves the game of the other one and waits until the first one has ended, because
    /// both have the same history.
    fn save_too_with_the_same_history(&self, stopped: Stopped<'_>) -> Result<()> {
        let root = self.folder.root();
        let (path, data) = (root.join(PGN), root.join(DATA));
        let history = PgnHistory {
            root: &data,
            captured_at: 1_798_800_000,
        };
        let game = self.other.games[1].last().ok_or("no game")?;
        thread::scope(|scope| {
            let save = scope.spawn(|| add_pgn_game(&path, game, Some(history)));
            thread::sleep(Duration::from_millis(300));
            let waits = !save.is_finished();
            stopped.go_on()?;
            save.join().map_err(|_| "it has panicked")??;
            waits.then_some(()).ok_or_else(|| "it did not wait".into())
        })
    }

    /// What can be found in the file and in the two histories. A version is named after the games
    /// that it has besides those of the start.
    fn versions(&self, foreign: &Game) -> Result<[Vec<String>; 3]> {
        let root = self.folder.root();
        let [start, _] = &self.first.games;
        let name = |version: Vec<Game>| -> Result<String> {
            let added = version.strip_prefix(&**start).ok_or("a game is gone")?;
            let names = added.iter().map(|game| {
                let is_last = |saver: &Saver| saver.games[1].last() == Some(game);
                match game {
                    _ if is_last(&self.first) => Ok("first"),
                    _ if is_last(&self.other) => Ok("other"),
                    _ if game == foreign => Ok("foreign"),
                    _ => Err("nobody has saved this game"),
                }
            });
            Ok(names.collect::<Result<Vec<_>, _>>()?.join(" "))
        };
        let names =
            |versions: Vec<Vec<Game>>| versions.into_iter().map(name).collect::<Result<Vec<_>>>();
        let file = names(vec![read_pgn(&fs::read(root.join(PGN))?)?]);
        let [first, other] = [DATA, OTHER_DATA].map(|data| earlier_states(&root, PGN, data));
        Ok([file?, names(first?)?, names(other?)?])
    }

    /// Fails unless the file holds the games of the start and those that were saved.
    fn check(&self, first: Option<bool>, other: bool) -> Result<()> {
        let mut games = match fs::read(self.folder.root().join(PGN)) {
            Ok(bytes) => read_pgn(&bytes)?,
            Err(_) => Vec::new(),
        };
        let [_, with_other] = &self.other.games;
        let place = games
            .iter()
            .position(|game| Some(game) == with_other.last());
        if place.is_some() != other {
            return Err(format!("the other game is there: {}", !other).into());
        }
        if let Some(place) = place {
            games.remove(place);
        }
        let [before, after] = &self.first.games;
        if first != Some(true) && games == *before || first != Some(false) && games == *after {
            return Ok(());
        }
        Err(format!("{} other games", games.len()).into())
    }
}

/// The first program reads the whole file, looks at it for the last time and then renames its new one
/// over it, because files cannot be exchanged. Every save ends like that on macOS and Windows.
/// Somebody else changes the file meanwhile. Another save with this library waits or is refused, and
/// nothing is lost. What a program without this library saves before the last look stays. What it
/// saves after that is gone, also from the histories.
pub fn save_at_the_last_moment(name: &str) -> Result<Counts> {
    type Change<'a> = &'a dyn Fn(Stopped<'_>) -> Result<()>;
    // The versions in the file, in the history of the first program and in that of the other one.
    // Each is named after the games that it has besides those of the start.
    type Versions = [&'static [&'static str]; 3];
    const STAYS: Versions = [&["foreign"], &[], &[]];
    const IS_GONE: Versions = [&["first"], &[""], &[]];
    const BOTH: Versions = [&["first other"], &[""], &["first"]];
    const BOTH_IN_ONE: Versions = [&["first other"], &["first", ""], &[]];

    let pair = Pair::new(name, "history", [true, true])?;
    let (root, log) = (pair.folder.root(), pair.folder.beside("log"));
    let path = root.join(PGN);
    let calls = &pair.first.calls;
    let is_rename = |call: &Call| call.name == "rename" && call.text.ends_with(" -> club.pgn");
    let rename = calls.iter().position(is_rename).ok_or("no rename")?;
    // The last look comes right before the file is unlocked.
    let find = |text: &str| calls[..rename].iter().rposition(|call| call.text == text);
    let opened = find("openat club.pgn").ok_or("the file is not opened")?;
    let unlocked = find("flock club.pgn LOCK_UN").ok_or("the file is not unlocked")?;
    let early: Vec<_> = calls[opened..unlocked]
        .iter()
        .filter(|call| !call.refused && call.name != "lseek")
        .collect();
    let late = [&calls[rename - 1]];

    let foreign = game(5000, 1, 40)?;
    let mut theirs = pair.start[PGN].clone().ok_or("no file")?;
    theirs.extend(b"\n");
    write_game(&foreign, &mut theirs)?;
    let replace: Change<'_> = &|stopped| {
        save_without_library(&path, &foreign)?;
        stopped.go_on()
    };
    let write: Change<'_> = &|stopped| {
        fs::write(&path, &theirs)?;
        stopped.go_on()
    };
    let remove: Change<'_> = &|stopped| {
        fs::remove_file(&path)?;
        stopped.go_on()
    };
    let save: Change<'_> = &|stopped| pair.save_too_and_again(stopped);
    let save_by: Change<'_> = &|stopped| pair.save_too_with_the_same_history(stopped);
    let read = &early[early.len() - 1..];
    let cases: [(&str, Change<'_>, &[&Call], Versions); 8] = [
        ("replaced", replace, &early, STAYS),
        ("written into", write, &early, STAYS),
        ("removed", remove, read, IS_GONE),
        ("replaced", replace, &late, IS_GONE),
        ("written into", write, &late, IS_GONE),
        ("removed", remove, &late, IS_GONE),
        ("saved", save, &late, BOTH),
        ("saved by", save_by, &late, BOTH_IN_ONE),
    ];
    let mut counts = Counts::new();
    for (how, change, stops, expected) in cases {
        for call in stops {
            let what = format!("{name}, {how} after {}", call.text);
            change(pair.stop_after(call, &log)?)
                .map_err(|problem| fault(format!("{what}: {problem}")))?;
            let (done, found) = (pair.first_is_done()?, pair.versions(&foreign)?);
            if done == (expected == STAYS) || found != expected {
                return Err(fault(format!(
                    "{what}: {found:?} instead of {expected:?}, and it has saved: {done}"
                )));
            }
            *counts.entry("stops").or_default() += 1;
        }
    }
    Ok(counts)
}

/// Two programs save at once where files cannot be exchanged and one of them or both cannot lock
/// files either. None of them may say that its game is saved if it is not.
pub fn stop_without_locks(name: &str) -> Result<Counts> {
    let has_locks = match name {
        "stopped/pgn-no-locks" => [false, false],
        "stopped/pgn-locks-for-first" => [true, false],
        "stopped/pgn-locks-for-other" => [false, true],
        _ => return Err("no such drive".into()),
    };
    let mut counts = Counts::new();
    for size in ["history", "no-history", "new"] {
        let pair = Pair::new(name, size, has_locks)?;
        pair.stop(|what, stopped| {
            let refused = pair.save_too()?;
            stopped.go_on()?;
            let done = pair.first_is_done()?;
            let what = format!("{what}. It has saved: {done}, and the other one says {refused:?}");
            pair.check(Some(done), refused.is_none())
                .map_err(|problem| fault(format!("{what}: {problem}")))?;
            let mut left = fs::read_dir(pair.folder.root())?
                .map(|entry| Ok(entry?.file_name()))
                .collect::<Result<Vec<_>>>()?;
            left.retain(|entry| {
                ![DATA, OTHER_DATA, "tmp", PGN]
                    .iter()
                    .any(|own| entry == own)
            });
            if !left.is_empty() {
                return Err(fault(format!("{what}: nobody asked for {left:?}")));
            }
            if !done && refused.is_some() {
                return Err(fault(format!("{what}: nobody has saved")));
            }
            *counts.entry("stops").or_default() += 1;
            let other = if refused.is_none() {
                "saves-of-others"
            } else {
                "refused-others"
            };
            *counts.entry(other).or_default() += 1;
            Ok(())
        })?;
    }
    Ok(counts)
}

/// A program saves a game into a new PGN file while another one exports to the same path. The first
/// one stands still after each of its looks at files in turn. Its drive cannot give a file a name
/// that is free, or fails to, so a rename follows its last look.
pub fn export_meanwhile(name: &str) -> Result<Counts> {
    const PLAN: &str = "pgn-one/new";
    let plan = Plan::named(PLAN)?;
    let folder = Directory::new(name)?;
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    let start = plan.start(&root)?;
    let (path, source) = (root.join(PGN), folder.beside("source"));
    let (own, exported) = (
        plan.expected()?[1][PGN].games().to_vec(),
        vec![game(9000, 1, 40)?],
    );
    let mut writer = DatabaseWriter::create(&source)?;
    writer.push(&exported[0])?;
    writer.finish()?;
    let mut counts = Counts::new();
    for error in ["EPERM", "EIO"] {
        let mut refusals = plan.unknown.clone();
        let link = refusals.iter_mut().find(|refusal| refusal.call == "linkat");
        link.ok_or("links work")?.error = error;
        for look in UNCOUNTED + 1.. {
            write_tree(&root, &start)?;
            fs::write(&report, "")?;
            let command = saver(PLAN, &root, &report)?;
            let Some(stopped) = Stopped::after(&log, &refusals, "statx", look, &command)? else {
                break;
            };
            let mut database = Database::open(&source)?;
            let export = export_pgn(&mut database, &path, &PendingWrite::default());
            stopped.go_on()?;
            let reports = fs::read_to_string(&report)?;
            let games = fs::read(&path).map_or(Ok(Vec::new()), |bytes| read_pgn(&bytes))?;
            let saved = reports.lines().any(|line| line == "done");
            let expected = [export.is_ok().then_some(&exported), saved.then_some(&own)];
            let expected = expected.into_iter().flatten().flatten().cloned();
            // Only the first error says that the drive cannot do it.
            if games != expected.collect::<Vec<_>>() || saved && error == "EIO" {
                return Err(fault(format!(
                    "{name}, look {look}, links fail with {error}: {} games are there. The save \
                     says {reports:?}, and the export {export:?}",
                    games.len()
                )));
            }
            *counts.entry("stops").or_default() += 1;
            *counts.entry("exports").or_default() += u64::from(export.is_ok());
            *counts.entry("saves").or_default() += u64::from(saved);
        }
    }
    Ok(counts)
}

/// The first program is killed where it stands. Without locks nobody can tell that it has ended, so
/// the other one may have to refuse its save until the player removes what is left.
pub fn kill_without_locks(name: &str) -> Result<Counts> {
    let mut counts = Counts::new();
    for size in ["history", "no-history", "new"] {
        let pair = Pair::new(name, size, [false, false])?;
        let lock = pair.folder.root().join(lock_of(PGN));
        pair.stop(|what, stopped| {
            stopped.kill()?;
            let first = pair.first_is_done()?.then_some(true);
            let wrong = |problem: String| fault(format!("{what} and killed: {problem}"));
            if lock.try_exists()? {
                let refused = pair.save_too()?;
                if !refused
                    .as_ref()
                    .is_some_and(|refused| refused.contains(&*lock.to_string_lossy()))
                {
                    return Err(wrong(format!("the next save says {refused:?}")));
                }
                pair.check(first, false)
                    .map_err(|problem| wrong(format!("after a refused save, {problem}")))?;
                fs::remove_dir_all(&lock)?;
                *counts.entry("left-locks").or_default() += 1;
            }
            if let Some(refused) = pair.save_too()? {
                return Err(wrong(format!("the next save {refused}")));
            }
            pair.check(first, true)
                .map_err(|problem| wrong(problem.to_string()))?;
            *counts.entry("kills").or_default() += 1;
            Ok(())
        })?;
    }
    Ok(counts)
}

/// A save of a PGN file that cannot be sure to be alone has to say that it has failed, unless the
/// error means that the drive has no locks at all. It may not leave a lock for the next one either.
pub fn refuse_locks(name: &str) -> Result<Counts> {
    let mut counts = Counts::new();
    for size in ["history", "no-history", "new"] {
        // The one that saves next cannot take over a file that was left.
        let pair = Pair::new(name, size, [true, false])?;
        let plan_name = &pair.first.plan;
        let before = &Plan::named(plan_name)?.expected()?[0];
        let locks = pair.first.calls.iter().filter(|call| {
            let names = [PGN.to_owned(), lock_of(PGN)];
            let ends = names.map(|name| format!("{name} LOCK_EX|LOCK_NB"));
            call.name == "flock" && ends.iter().any(|end| call.text.ends_with(end))
        });
        // A fourth one, during the exchange, only keeps those away that append to a database.
        let mut refusals: Vec<_> = locks
            .take(3)
            .flat_map(|lock| ["EIO", "ENOLCK"].map(|error| (Some(lock.number), error)))
            .collect();
        if size != "history" {
            // All locks at once, and the history would need one too.
            refusals.extend(["EOPNOTSUPP", "ENOSYS"].map(|error| (None, error)));
        }
        for (number, error) in refusals {
            let refusal = Refusal {
                call: "flock".to_owned(),
                number,
                error,
            };
            let refusals = [pair.first.refusals.clone(), vec![refusal]].concat();
            let (_, reports) = save(plan_name, &pair.folder, &pair.start, &refusals)?;
            let root = pair.folder.root();
            let right = if number.is_none() {
                reports == ["done"]
            } else {
                reports.len() == 1
                    && reports[0].starts_with("failed Nothing was saved")
                    && plan::is_unchanged(&root, before)
                    && root.join(PGN).try_exists()? == before.contains_key(PGN)
            };
            if !right {
                let number = number.unwrap_or_default();
                return Err(fault(format!(
                    "{plan_name}, lock {number} with {error}: the library says {reports:?}"
                )));
            }
            if let (Some(number), Some(refused)) = (number, pair.save_too()?) {
                return Err(fault(format!(
                    "{plan_name}, after lock {number} with {error}: the next save {refused}"
                )));
            }
            *counts.entry("refusals").or_default() += 1;
        }
        *counts.entry("operations").or_default() += 1;
    }
    Ok(counts)
}

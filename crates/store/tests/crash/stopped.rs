//! Another program saves while one stands still, after each of its calls in turn. Programs that are
//! killed at random moments meet the few microseconds between two calls only by luck.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use zobrist_core::game::Game;
use zobrist_store::{DatabaseWriter, PgnHistory, add_pgn_game, append_database_game, pgn_states};

use crate::plan::{
    COPY, Content, DATA, DATABASE, PGN, Plan, SAME_KEY, game, read_database, read_pgn,
};
use crate::refused::save;
use crate::trace::{Refusal, Stopped};
use crate::{Counts, Directory, Result, fault, saver, write_tree};

pub fn stop_at_each_call(name: &str) -> Result<Counts> {
    let (_, operation) = name.split_once('/').ok_or("no operation")?;
    let (plan_name, file) = match operation {
        "open-torn" => ("open/torn".to_owned(), DATABASE),
        "copy" => ("copy/small".to_owned(), COPY),
        _ if operation.starts_with("pgn-") => (format!("{operation}/small"), PGN),
        _ => (format!("{operation}/small"), DATABASE),
    };
    let plan = Plan::named(&plan_name)?;
    let expected = plan.expected()?;
    let folder = Directory::new(name)?;
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    let start = plan.start(&root)?;
    let (calls, _) = save(&plan_name, &folder, &start, &[])?;
    let path = root.join(file);
    let other = game(9000, 1, 40)?;
    let mut counts = Counts::new();
    for call in calls {
        if ["close", "lseek", "fcntl", "dup"].contains(&call.name.as_str()) {
            continue;
        }
        write_tree(&root, &start)?;
        fs::write(&report, "")?;
        let command = saver(&plan_name, &root, &report)?;
        let Some(stopped) = Stopped::after(&log, &call.name, call.number, &command)? else {
            *counts.entry("missed-stops").or_default() += 1;
            continue;
        };
        let saved = save_too(&path, &other);
        stopped.go_on()?;
        *counts.entry("stops").or_default() += 1;
        if saved.is_ok() {
            *counts.entry("saves-of-others").or_default() += 1;
        }

        let reports = fs::read_to_string(&report)?;
        let failed = reports.lines().any(|line| line.starts_with("failed"));
        // Each step has one line, and the first one says only that the program is ready.
        let done = reports.lines().count() - 1 - usize::from(failed);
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

/// The system cannot sync the name of the new folder for all histories. While the program deals
/// with that, two other PGN files get their first history, at each two moments in turn. Each
/// history that the library has promised has to be there at any time.
pub fn save_other_histories(name: &str) -> Result<Counts> {
    const OTHERS: [&str; 2] = ["second.pgn", "third.pgn"];
    /// The others come between so many calls before the failed sync and after it.
    const AROUND: [usize; 2] = [2, 6];
    let plan_name = "pgn-first-history/small";
    let plan = Plan::named(plan_name)?;
    let folder = Directory::new(name)?;
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    let mut start = plan.start(&root)?;
    for other in OTHERS {
        start.insert(other.to_owned(), start[PGN].clone());
    }
    let above = format!("fsync {DATA}");
    let (calls, _) = save(plan_name, &folder, &start, &[])?;
    let sync = calls.iter().find(|call| call.text == above);
    let sync = sync.ok_or_else(|| fault("the folder above is not synced"))?;
    let refusal = Refusal {
        call: sync.name.clone(),
        number: Some(sync.number),
        error: "EIO",
    };
    let (calls, _) = save(plan_name, &folder, &start, &[refusal])?;
    let failed = format!("{above} fails");
    let refused = calls.iter().position(|call| call.text.starts_with(&failed));
    let refused = refused.ok_or("the sync was not refused")?;
    let mut numbers = BTreeMap::new();
    for call in &calls[refused - AROUND[0]..=refused + AROUND[1]] {
        let numbers = numbers.entry(&call.name).or_insert((call.number, 0));
        numbers.1 = call.number;
    }
    // A call cannot be refused once and only stop the program at other times.
    numbers.insert(&sync.name, (sync.number, sync.number));
    let stops = numbers.iter().map(|(call, (first, last))| {
        let error = if *call == &sync.name {
            ":error=EIO"
        } else {
            ""
        };
        format!("{call}{error}:signal=SIGSTOP:when={first}..{last}")
    });
    let stops: Vec<_> = stops.collect();

    let data = root.join(DATA);
    let new = game(9000, 1, 40)?;
    let begin = || -> Result<Stopped<'_>> {
        write_tree(&root, &start)?;
        fs::write(&report, "")?;
        let command = saver(plan_name, &root, &report)?;
        Ok(Stopped::after_any(&log, &stops, &command)?.ok_or("no stop")?)
    };
    // On a busy computer a program now and then goes past a stop, so each run has a few tries.
    let mut last = 1;
    for _ in 0..2 {
        let mut alone = begin()?;
        while alone.go_on_to(last + 1)? {
            last += 1;
        }
    }
    let mut counts = Counts::new();
    for second in 1..=last {
        for first in 1..=second {
            let moments = [first, second];
            let run = || -> Result<Option<u64>> {
                let mut stopped = begin()?;
                let mut promised = Vec::new();
                for (moment, other) in moments.into_iter().zip(OTHERS) {
                    if !stopped.go_on_to(moment)? {
                        return Ok(None);
                    }
                    // The program can also end here for good.
                    check_promised(&data, &root, &promised, moments)?;
                    if save_with_history(&data, &root.join(other), &new)? {
                        promised.push((other, 1));
                    }
                }
                stopped.go_on()?;
                let saves = promised.len() as u64;
                let reports = fs::read_to_string(&report)?;
                promised.push((PGN, reports.lines().filter(|line| *line == "done").count()));
                check_promised(&data, &root, &promised, moments)?;
                Ok(Some(saves))
            };
            let mut saves = None;
            for _ in 0..3 {
                saves = run()?;
                if saves.is_some() {
                    break;
                }
            }
            let saves = saves.ok_or_else(|| format!("no stops {moments:?} of {last}"))?;
            *counts.entry("saves-of-others").or_default() += saves;
            *counts.entry("stops").or_default() += 1;
        }
    }
    Ok(counts)
}

/// Adds a game. Returns whether the library says that it has kept the earlier state.
fn save_with_history(data: &Path, path: &Path, game: &Game) -> Result<bool> {
    let history = PgnHistory {
        root: data,
        captured_at: 1_798_800_001,
    };
    Ok(add_pgn_game(path, game, Some(history))?.1.is_none())
}

/// The system cannot sync the name of the folder that a file has for its history, and has no state
/// yet. The folder of another file with the same key comes after it. The program stops after each of
/// its next calls. It ends there for good, or goes on while the other file is saved. The other file
/// has to keep its one folder with all states.
pub fn save_with_the_same_key(name: &str) -> Result<Counts> {
    /// How many calls after the failed sync the program stops.
    const AFTER: usize = 24;
    let plan_name = "pgn-same-key/small";
    let plan = Plan::named(plan_name)?;
    let folder = Directory::new(name)?;
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    let start = plan.start(&root)?;
    let above = format!("fsync {DATA}/pgn-history");
    let (calls, _) = save(plan_name, &folder, &start, &[])?;
    let sync = calls.iter().find(|call| call.text == above);
    let sync = sync.ok_or_else(|| fault("the name of the folder is not synced"))?;
    let refusal = Refusal {
        call: sync.name.clone(),
        number: Some(sync.number),
        error: "EIO",
    };
    let (calls, _) = save(plan_name, &folder, &start, &[refusal])?;
    let refused = calls.iter().position(|call| call.text.starts_with(&above));
    let refused = refused.ok_or("the sync was not refused")?;
    let (data, other) = (root.join(DATA), root.join(SAME_KEY[1]));
    let new = game(9000, 1, 40)?;
    let mut counts = Counts::new();
    for call in calls.iter().skip(refused).take(AFTER) {
        // A call cannot be refused once and only stop the program at another time.
        if call.name == sync.name && call.number != sync.number {
            continue;
        }
        let refusal = format!("{}:error=EIO", sync.name);
        let stop = format!("{}:signal=SIGSTOP:when={}", call.name, call.number);
        let stops = if call.name == sync.name {
            vec![format!("{refusal}:signal=SIGSTOP:when={}", sync.number)]
        } else {
            vec![format!("{refusal}:when={}", sync.number), stop]
        };
        for ends in [true, false] {
            write_tree(&root, &start)?;
            fs::write(&report, "")?;
            let command = saver(plan_name, &root, &report)?;
            let stopped = Stopped::after_any(&log, &stops, &command)?;
            let stopped = stopped.ok_or_else(|| format!("no stop after {}", call.text))?;
            let what = format!("stopped after {}, ends there: {ends}", call.text);
            let names = fs::read_dir(data.join("pgn-history"))?;
            let names = names.map(|entry| Ok(entry?.file_name()));
            let names: Vec<_> = names.collect::<Result<_>>()?;
            let is_folder = |name: &&OsString| !name.as_encoded_bytes().starts_with(b".");
            let both = names.iter().filter(is_folder).count() == 2;
            if ends {
                drop(stopped);
                check_one_folder(&data, &other, 1, &what)?;
                if !save_with_history(&data, &other, &new)? {
                    return Err(fault(format!("{what}: the other file gets a warning")));
                }
            } else {
                thread::scope(|scope| -> Result<()> {
                    let save = scope.spawn(|| {
                        save_with_history(&data, &other, &new).map_err(|error| error.to_string())
                    });
                    // It waits for the lock of the first folder, so the program has to go on. But if
                    // that one is missing, it takes the place, and that has to come first.
                    let start = Instant::now();
                    while !save.is_finished()
                        && start.elapsed() < Duration::from_millis(if both { 100 } else { 30_000 })
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                    stopped.go_on()?;
                    let saved = save.join().map_err(|_| "the other save panics")?;
                    if saved != Ok(true) {
                        return Err(fault(format!("{what}: the other save says {saved:?}")));
                    }
                    Ok(())
                })?;
                if fs::read_to_string(&report)? != "start\nwarned\n" {
                    return Err(fault(format!("{what}: no warning")));
                }
            }
            check_one_folder(&data, &other, 2, &what)?;
            // The next save of the first file works again.
            if !save_with_history(&data, &root.join(SAME_KEY[0]), &new)? {
                return Err(fault(format!("{what}: the next save gets a warning")));
            }
            check_one_folder(&data, &root.join(SAME_KEY[0]), 1, &what)?;
            check_one_folder(&data, &other, 2, &what)?;
            // Another program that looked for a free place before would otherwise take a second one.
            if !both {
                return Err(fault(format!("{what}: a folder has given up its place")));
            }
            *counts.entry("stops").or_default() += 1;
        }
    }
    Ok(counts)
}

/// Fails if a file has not exactly one folder, or if the library does not find that many states.
fn check_one_folder(data: &Path, path: &Path, states: usize, what: &str) -> Result<()> {
    let mut folders = 0;
    for entry in fs::read_dir(data.join("pgn-history"))? {
        let entry = entry?;
        // What a program leaves behind when it is stopped has such a name.
        if !entry.file_name().as_encoded_bytes().starts_with(b".") {
            let owner = fs::read(entry.path().join("owner"))?;
            folders += usize::from(owner == path.as_os_str().as_encoded_bytes());
        }
    }
    let found = pgn_states(path, data)?.len();
    if (folders, found) != (1, states) {
        let name = path.file_name().unwrap_or_default().display();
        return Err(fault(format!(
            "{what}: {name} has {folders} folders and {found} states instead of {states}"
        )));
    }
    Ok(())
}

/// Fails if the library does not find as many earlier states of these files as it has promised.
fn check_promised(
    data: &Path,
    root: &Path,
    promised: &[(&str, usize)],
    moments: [usize; 2],
) -> Result<()> {
    for (file, promised) in promised {
        let found = pgn_states(&root.join(file), data)?.len();
        if found < *promised {
            let problem = format!("{file} has {found} earlier states instead of {promised}");
            return Err(fault(format!("{problem}, others at the stops {moments:?}")));
        }
    }
    Ok(())
}

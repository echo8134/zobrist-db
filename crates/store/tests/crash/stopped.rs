//! Another program saves while one stands still, after each of its calls in turn. Programs that are
//! killed at random moments meet the few microseconds between two calls only by luck.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use zobrist_core::game::Game;
use zobrist_store::{DatabaseWriter, PgnHistory, add_pgn_game, append_database_game, pgn_states};

use crate::plan::{COPY, Content, DATA, DATABASE, PGN, Plan, game, read_database, read_pgn};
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
    let mut counts = Counts::new();
    // The program itself decides how often it stops.
    for second in 1.. {
        for first in 1..=second {
            write_tree(&root, &start)?;
            fs::write(&report, "")?;
            let command = saver(plan_name, &root, &report)?;
            let mut stopped = Stopped::after_any(&log, &stops, &command)?.ok_or("no stop")?;
            let mut promised = Vec::new();
            let mut ended = false;
            for stop in 1..=second {
                if stop > 1 && !stopped.go_on_to(stop)? {
                    ended = true;
                    break;
                }
                let moments = [first, second].into_iter().zip(OTHERS);
                for (_, other) in moments.filter(|(moment, _)| *moment == stop) {
                    // The program can also end here for good.
                    check_promised(&data, &root, &promised, [first, second])?;
                    let history = PgnHistory {
                        root: &data,
                        captured_at: 1_798_800_000,
                    };
                    let (_, warning) = add_pgn_game(&root.join(other), &new, Some(history))?;
                    if warning.is_none() {
                        promised.push((other, 1));
                        *counts.entry("saves-of-others").or_default() += 1;
                    }
                }
            }
            stopped.go_on()?;
            if ended {
                return Ok(counts);
            }
            let reports = fs::read_to_string(&report)?;
            promised.push((PGN, reports.lines().filter(|line| *line == "done").count()));
            check_promised(&data, &root, &promised, [first, second])?;
            *counts.entry("stops").or_default() += 1;
        }
    }
    Ok(counts)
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

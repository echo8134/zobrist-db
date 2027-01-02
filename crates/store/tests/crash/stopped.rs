//! Another program saves while one stands still, after each of its calls in turn. Programs that are
//! killed at random moments meet the few microseconds between two calls only by luck.

use std::fs;
use std::path::Path;

use zobrist_core::game::Game;
use zobrist_store::{DatabaseWriter, add_pgn_game, append_database_game};

use crate::plan::{COPY, Content, DATABASE, PGN, Plan, game, read_database, read_pgn};
use crate::refused::save;
use crate::trace::{Refusal, Stopped};
use crate::{Counts, Directory, Result, fault, saver, write_tree};

pub fn stop_at_each_call(name: &str) -> Result<Counts> {
    let (_, operation) = name.split_once('/').ok_or("no operation")?;
    let (plan_name, file) = match operation {
        "open-torn" => ("open/torn".to_owned(), DATABASE),
        "copy" => ("copy/small".to_owned(), COPY),
        "replace-no-exchange" => ("replace/no-exchange".to_owned(), DATABASE),
        _ if operation.starts_with("pgn-") => (format!("{operation}/small"), PGN),
        _ => (format!("{operation}/small"), DATABASE),
    };
    let plan = Plan::named(&plan_name)?;
    let expected = plan.expected()?;
    let folder = Directory::new(name)?;
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    let start = plan.start(&root)?;
    let unknown = plan.unknown.map(|(call, error)| Refusal {
        call: call.to_owned(),
        number: None,
        error,
    });
    let unknown: Vec<_> = unknown.into_iter().collect();
    let (calls, _) = save(&plan_name, &folder, &start, &unknown)?;
    let path = root.join(file);
    let other = game(9000, 1, 40)?;
    let mut counts = Counts::new();
    for call in calls {
        // To stop at a call would undo the refusal of others with its name.
        let refused = unknown.iter().any(|refusal| refusal.call == call.name);
        if refused || ["close", "lseek", "fcntl", "dup"].contains(&call.name.as_str()) {
            continue;
        }
        write_tree(&root, &start)?;
        fs::write(&report, "")?;
        let command = saver(&plan_name, &root, &report)?;
        let Some(stopped) = Stopped::after(&log, &unknown, &call.name, call.number, &command)?
        else {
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

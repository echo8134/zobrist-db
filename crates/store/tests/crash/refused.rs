//! What the library says when the folder of a PGN file cannot be synced. The save is there then,
//! but a power cut could still undo it.

use std::collections::BTreeSet;
use std::fs;

use crate::crashes::{Verdict, read_file};
use crate::plan::{Action, Files, Plan};
use crate::trace::{Call, Refusal, Replay, Step, record};
use crate::{Counts, Directory, Result, Tree, fault, read_tree, saver, write_tree};

/// What a drive returns that does not know the request, and one that cannot write.
const ERRORS: [&str; 2] = ["EINVAL", "EIO"];

pub fn refuse_folder_sync(name: &str) -> Result<Counts> {
    let mut counts = Counts::new();
    let plans = [
        "export/small",
        "pgn-create/small",
        "pgn-create/no-links",
        "pgn-add/small",
        "pgn-add/no-exchange",
        "pgn-add-many/small",
        "pgn-batch/small",
        "pgn-replace/small",
        "pgn-delete/small",
        "pgn-restore/small",
    ];
    for plan_name in plans {
        let plan = Plan::named(plan_name)?;
        let folder = Directory::new(name)?;
        let root = folder.root();
        fs::create_dir(root.join("tmp"))?;
        let mut files = Files::new();
        for action in &plan.prepare {
            action.run(&root, &files)?;
            action.expect(&mut files)?;
        }
        let start = read_tree(&root)?;
        let unknown = plan.unknown.map(|(call, error)| Refusal {
            call: call.to_owned(),
            number: None,
            error,
        });
        let unknown: Vec<_> = unknown.into_iter().collect();
        let (calls, _) = save(plan_name, &folder, &start, &unknown)?;
        let syncs: Vec<_> = calls.iter().filter(|call| syncs_root(call)).collect();
        if syncs.len() < plan.steps.len() {
            return Err(fault(format!("{plan_name} does not sync the folder")));
        }
        for sync in syncs {
            for error in ERRORS {
                let refusal = Refusal {
                    call: sync.name.clone(),
                    number: Some(sync.number),
                    error,
                };
                let refusals = [unknown.clone(), vec![refusal]].concat();
                let (calls, reports) = save(plan_name, &folder, &start, &refusals)?;
                if !calls.iter().any(|call| syncs_root(call) && call.refused) {
                    return Err(format!("{plan_name}: the sync was not refused").into());
                }
                check(&plan, &folder, error, &reports)
                    .map_err(|problem| fault(format!("{plan_name} with {error}: {problem}")))?;
                *counts.entry("refusals").or_default() += 1;
            }
        }
        *counts.entry("operations").or_default() += 1;
    }
    Ok(counts)
}

/// Whether this call syncs the folder of the player's files, which has no name inside of itself.
fn syncs_root(call: &Call) -> bool {
    call.name == "fsync" && (call.text == "fsync " || call.text.starts_with("fsync  "))
}

/// Lets a program of its own save. Returns its calls and what it said about each save.
fn save(
    plan: &str,
    folder: &Directory,
    start: &Tree,
    refusals: &[Refusal],
) -> Result<(Vec<Call>, Vec<String>)> {
    let (root, log, report) = (folder.root(), folder.beside("log"), folder.beside("report"));
    write_tree(&root, start)?;
    fs::write(&report, "")?;
    record(&log, refusals, &saver(plan, &root, &report)?)?;
    let [root, report] = [&root, &report].map(|path| path.display().to_string());
    let (mut calls, mut reports) = (Vec::new(), Vec::new());
    Replay::new(&root, &report, start)?.run(&log, |_, step| {
        match step {
            Step::Call(call) => calls.push(call),
            Step::Report(text) => reports.push(text),
        }
        Ok(())
    })?;
    // The first one says only that the program is ready.
    reports.remove(0);
    Ok((calls, reports))
}

fn check(plan: &Plan, folder: &Directory, error: &str, reports: &[String]) -> Result<()> {
    let done = reports
        .iter()
        .take_while(|report| *report == "done")
        .count();
    let mut saved = done;
    if error == "EIO" {
        let wanted = match plan.steps.get(done) {
            Some(Action::Export(..)) => "failed The PGN file is complete, but a power cut",
            Some(Action::PgnDelete(..) | Action::PgnRestore(..)) => {
                "failed The file has changed, but a power cut"
            }
            _ => "unsynced Game saved. A power cut",
        };
        saved += 1;
        if reports.len() != saved || !reports[done].starts_with(wanted) {
            return Err(format!("the library says {reports:?}").into());
        }
    } else if reports.len() != done || done != plan.steps.len() {
        return Err(format!("the library says {reports:?}").into());
    }
    let expected = plan.expected()?;
    let root = folder.root();
    for file in expected[saved].keys() {
        let verdict = read_file(
            &expected,
            file,
            &fs::read(root.join(file))?,
            &folder.beside("look"),
        )?;
        if !matches!(&verdict, Verdict::Fits(steps) if steps.contains(&saved)) {
            return Err(format!("{file} is not as after save {saved}: {verdict:?}").into());
        }
    }
    let names: BTreeSet<_> = expected[saved]
        .keys()
        .copied()
        .chain(["data", "tmp"])
        .collect();
    for entry in fs::read_dir(root)? {
        let entry = entry?.file_name();
        if !entry.to_str().is_some_and(|entry| names.contains(entry)) {
            return Err(format!("nobody asked for {}", entry.display()).into());
        }
    }
    Ok(())
}

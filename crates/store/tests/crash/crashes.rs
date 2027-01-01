//! Builds the disks that a crash can leave during the saves of a plan, and looks for lost games.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::Path;

use zobrist_store::OpenError;

use crate::disk::{Arrived, Disk, Effort, Id, Names, Order, ROOT, find};
use crate::plan::{self, Content, Files, Plan};
use crate::trace::{Call, Refusal, Replay, Step, record};
use crate::{Counts, Directory, Random, Result, Tree, is_full, read_tree, saver, write_tree};

/// Which of the saves of a plan a file agrees with.
#[derive(Clone, Debug)]
pub enum Verdict {
    /// It holds the games from before the first save (0), after the first one (1) and so on.
    Fits(BTreeSet<usize>),
    /// The library says that the file is damaged.
    Refused(String),
    /// The library reads other games, and nobody would know.
    Wrong(String),
}

impl Verdict {
    /// For a file that is not there.
    pub fn missing(expected: &[Files], name: &str) -> Self {
        let steps = 0..expected.len();
        Self::Fits(
            steps
                .filter(|step| !expected[*step].contains_key(name))
                .collect(),
        )
    }
}

/// A disk on which a player would miss something.
struct Fault {
    /// What a usual file system would have to do for it.
    order: Order,
    text: String,
}

/// How much is tried, so that the run ends in time.
struct Depth {
    effort: Effort,
    /// So many of the calls are refused, each in a run of its own, and then each crash from there
    /// on is tried with this effort.
    refusals: usize,
    after_refusal: Effort,
    /// Of so many crashes that leave the usual state one is followed by another save, and of so
    /// many others.
    next_saves: [usize; 2],
    /// Of so many calls that change only unfinished files one is followed by a crash.
    beside: usize,
}

impl Depth {
    fn of(name: &str, expected: &[Files]) -> Self {
        let many = |files: &Files| files.values().any(|file| file.games().len() > 100);
        let many = expected.iter().any(many);
        let large = name.ends_with("/large");
        let (effort, refusals, after_refusal, next_saves, beside) = match (is_full(), many, large) {
            (true, false, false) => ((64, 200), usize::MAX, (8, 10), [1, 8], 1),
            (true, true, false) => ((24, 60), usize::MAX, (3, 3), [3, 40], 8),
            (true, _, true) => ((16, 30), usize::MAX, (1, 1), [40, 1000], 40),
            (false, false, false) => ((6, 8), 12, (1, 1), [1, 40], 2),
            (false, _, false) => ((2, 2), 2, (1, 1), [6, 200], 30),
            (false, _, true) => ((2, 2), 2, (1, 1), [60, 3000], 100),
        };
        let [effort, after_refusal] =
            [effort, after_refusal].map(|(pieces, mixtures)| Effort { pieces, mixtures });
        Self {
            effort,
            refusals,
            after_refusal,
            next_saves,
            beside,
        }
    }
}

struct Search<'a> {
    depth: Depth,
    plan: &'a Plan,
    expected: Vec<Files>,
    /// The names of the player's files in this plan.
    names: BTreeSet<&'static str>,
    folder: &'a Directory,
    random: Random,
    known: HashMap<(&'static str, u64), Verdict>,
    /// The hashes of files that nothing waits for, by their number and version.
    settled: HashMap<(Id, usize), u64>,
    known_history: HashMap<(usize, u64), Option<String>>,
    saved_again: BTreeSet<u64>,
    seen: BTreeSet<u64>,
    counts: Counts,
    faults: Vec<Fault>,
}

fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

/// One file of a crashed disk: its waiting bytes that arrived, and all its bytes then.
struct Crashed {
    name: &'static str,
    file: Option<(Id, Arrived)>,
    /// Whether it is as long as it was before the crash.
    whole: bool,
    verdict: Verdict,
    hash: u64,
}

/// Tries all crashes during the saves of this plan, and then with each call refused.
pub fn explore(name: &str) -> Result<Counts> {
    let plan = Plan::named(name)?;
    let folder = Directory::new(name)?;
    let root = folder.root();
    fs::create_dir(root.join("tmp"))?;
    let expected = plan.expected()?;
    let mut files = Files::new();
    for action in &plan.prepare {
        action.run(&root, &files)?;
        action.expect(&mut files)?;
    }
    let start = read_tree(&root)?;
    let mut search = Search {
        depth: Depth::of(name, &expected),
        names: expected
            .iter()
            .flat_map(|files| files.keys().copied())
            .collect(),
        plan: &plan,
        expected,
        folder: &folder,
        random: Random::new(1),
        known: HashMap::new(),
        settled: HashMap::new(),
        known_history: HashMap::new(),
        saved_again: BTreeSet::new(),
        seen: BTreeSet::new(),
        counts: Counts::new(),
        faults: Vec::new(),
    };
    let unknown: Vec<_> = (plan.unknown.iter())
        .map(|(call, error)| Refusal {
            call: (*call).to_owned(),
            number: None,
            error,
        })
        .collect();

    let effort = search.depth.effort;
    let (calls, reports) = search.run(name, &start, &unknown, effort, None)?;
    if reports.len() != plan.steps.len() || reports.iter().any(|report| report != "done") {
        return Err(format!("the saves ended with {reports:?}").into());
    }
    search.add("calls", calls.iter().filter(|call| call.changes).count());

    // The same once more for every call, which the system refuses this time.
    let mut refusals = BTreeSet::new();
    for call in &calls {
        for error in errors(call) {
            let refusal = Refusal {
                call: call.name.clone(),
                number: Some(call.number),
                error,
            };
            if plan.unknown.is_none_or(|(unknown, _)| unknown != call.name) {
                refusals.insert(refusal);
            }
        }
    }
    let mut refusals: Vec<_> = refusals.into_iter().collect();
    while refusals.len() > search.depth.refusals {
        refusals.swap_remove(search.random.below(refusals.len()));
    }
    for refusal in refusals {
        let all = [unknown.clone(), vec![refusal.clone()]].concat();
        let effort = search.depth.after_refusal;
        let (calls, reports) = search.run(name, &start, &all, effort, Some(&refusal))?;
        // Threads that share their work do not always take the same part of it.
        if !calls
            .iter()
            .any(|call| call.refused && call.name == refusal.call)
        {
            search.add("missed-refusals", 1);
            continue;
        }
        search.add("refusals", 1);
        if reports.len() == plan.steps.len() && reports.iter().all(|report| report == "done") {
            search.add("refusals-without-effect", 1);
        }
    }
    search.finish(name)
}

/// What a call can fail with on a real computer.
fn errors(call: &Call) -> &'static [&'static str] {
    let all: &[_] = match call.name.as_str() {
        "close" | "lseek" | "fcntl" | "dup" => &[],
        "fsync" | "fdatasync" => &["EIO", "ENOSPC"],
        "unlink" | "unlinkat" | "rmdir" => &["EIO"],
        _ if call.changes => &["ENOSPC", "EIO"],
        _ => &["EIO"],
    };
    if is_full() {
        all
    } else {
        &all[..all.len().min(1)]
    }
}

impl Search<'_> {
    fn add(&mut self, what: &'static str, count: usize) {
        *self.counts.entry(what).or_default() += count as u64;
    }

    /// Records the saves and tries every crash, or only those from the refused call on. Returns
    /// the calls and what the program said about each save.
    fn run(
        &mut self,
        name: &str,
        start: &Tree,
        refusals: &[Refusal],
        effort: Effort,
        from: Option<&Refusal>,
    ) -> Result<(Vec<Call>, Vec<String>)> {
        let root = self.folder.root();
        let (log, report) = (self.folder.beside("log"), self.folder.beside("report"));
        write_tree(&root, start)?;
        fs::write(&report, "")?;
        record(&log, refusals, &saver(name, &root, &report)?)?;
        let real = read_tree(&root)?;
        // Without the earlier state of a PGN file the library saves as well, but it says so.
        let warned = fs::read_to_string(&report)?.contains("warned\n");

        let [root_name, report_name] = [&root, &report].map(|path| path.display().to_string());
        let mut replay = Replay::new(&root_name, &report_name, start)?;
        let mut calls: Vec<Call> = Vec::new();
        let mut reports: Vec<String> = Vec::new();
        let mut started = false;
        self.settled.clear();
        let mut looks = from.is_none();
        let mut last = Vec::new();
        replay.run(&log, |disk, step| {
            let said = matches!(step, Step::Report(_));
            match step {
                Step::Report(text) if text == "start" => {
                    started = true;
                    return Ok(());
                }
                Step::Report(text) => {
                    // A game in another file than the one that the player named is lost as well.
                    if text == "done" || text == "warned" {
                        self.check_folder(disk, &calls, refusals);
                    }
                    reports.push(text);
                }
                // Before that the program has only prepared its own list of games.
                Step::Call(_) if !started => return Ok(()),
                Step::Call(call) => {
                    looks |= call.refused && from.is_some_and(|from| from.call == call.name);
                    let changes = call.changes || call.refused;
                    calls.push(call);
                    if !changes {
                        return Ok(());
                    }
                }
            }
            let now = disk.progress(&self.names);
            let same = !said && last == now;
            if looks && (!same || self.random.below(self.depth.beside) == 0) {
                last = now;
                self.crash(disk, &calls, &reports, warned, refusals, effort)?;
            }
            Ok(())
        })?;
        // A call that the recording missed or misread would show here.
        let modelled = tree_of(&replay.disk, &replay.disk.names, |id| {
            replay.disk.files[id].live.clone()
        });
        if modelled != real {
            let differ = |path: &&String| modelled.get(*path) != real.get(*path);
            let paths: Vec<_> = modelled.keys().chain(real.keys()).filter(differ).collect();
            return Err(
                format!("the model of the disk differs from the real one in {paths:?}").into(),
            );
        }
        Ok((calls, reports))
    }

    /// After a save the folder holds only files that the player has named.
    fn check_folder(&mut self, disk: &Disk, calls: &[Call], refusals: &[Refusal]) {
        let here = (disk.names.keys()).filter(|(folder, _)| *folder == ROOT);
        let others: Vec<_> = (here.map(|(_, name)| name.as_str()))
            .filter(|name| !self.names.contains(name) && !["data", "tmp"].contains(name))
            .collect();
        self.add("folders", 1);
        if !others.is_empty() && !refusals.iter().any(|refusal| refusal.number.is_some()) {
            let problem = format!("nobody asked for {others:?}");
            let told = (calls, refusals);
            self.fault(disk, Order::Journal, &[], &BTreeSet::new(), told, &problem);
        }
    }

    /// Tries the disks that a crash right now can leave.
    fn crash(
        &mut self,
        disk: &Disk,
        calls: &[Call],
        reports: &[String],
        warned: bool,
        refusals: &[Refusal],
        effort: Effort,
    ) -> Result<()> {
        let done = (reports.iter())
            .take_while(|report| *report == "done" || *report == "warned")
            .count();
        let allowed: BTreeSet<_> = (done..=self.plan.steps.len().min(done + 1)).collect();
        let mut tried = BTreeSet::new();
        for (names, order) in disk.crashes(effort, &mut self.random) {
            let mut whole = Vec::new();
            let mut others = Vec::new();
            // Where only the names of other files differ, the player's files can hold the same.
            let files: Vec<_> = self.names.iter().map(|name| find(&names, name)).collect();
            let again = !tried.insert((files, order));
            for name in self.names.clone() {
                let id = find(&names, name);
                let arrivals = id.map(|id| disk.arrivals(id, effort, &mut self.random));
                let mut arrivals = arrivals.unwrap_or_default();
                if again {
                    arrivals.truncate(1);
                }
                let mut arrivals = arrivals.into_iter();
                whole.push(self.look(disk, name, id.zip(arrivals.next()))?);
                let place = whole.len() - 1;
                for arrived in arrivals {
                    others.push((place, self.look(disk, name, id.zip(Some(arrived)))?));
                }
            }
            self.judge(
                disk,
                &names,
                order,
                &whole,
                &allowed,
                warned,
                (calls, refusals),
            )?;
            for (place, other) in others {
                let usual = std::mem::replace(&mut whole[place], other);
                self.judge(
                    disk,
                    &names,
                    order,
                    &whole,
                    &allowed,
                    warned,
                    (calls, refusals),
                )?;
                whole[place] = usual;
            }
        }
        Ok(())
    }

    /// Reads a file as it is after the crash.
    fn look(
        &mut self,
        disk: &Disk,
        name: &'static str,
        file: Option<(Id, Arrived)>,
    ) -> Result<Crashed> {
        let Some((id, arrived)) = file else {
            return Ok(Crashed {
                name,
                file: None,
                whole: true,
                verdict: Verdict::missing(&self.expected, name),
                hash: 0,
            });
        };
        let settled = disk.files[id].settled();
        if let Some(hash) = settled.and_then(|version| self.settled.get(&(id, version)))
            && let Some(verdict) = self.known.get(&(name, *hash))
        {
            return Ok(Crashed {
                name,
                file: Some((id, arrived)),
                whole: true,
                verdict: verdict.clone(),
                hash: *hash,
            });
        }
        let bytes = disk.bytes(id, &arrived);
        let whole = bytes.len() == disk.files[id].live.len();
        let hash = hash(&bytes);
        if let Some(version) = settled {
            self.settled.insert((id, version), hash);
        }
        let verdict = if let Some(verdict) = self.known.get(&(name, hash)) {
            verdict.clone()
        } else {
            let verdict = read_file(&self.expected, name, &bytes, &self.folder.beside("look"))?;
            self.add("files", 1);
            self.known.insert((name, hash), verdict.clone());
            verdict
        };
        Ok(Crashed {
            name,
            file: Some((id, arrived)),
            whole,
            verdict,
            hash,
        })
    }

    #[expect(clippy::too_many_arguments, reason = "all of it describes one crash")]
    fn judge(
        &mut self,
        disk: &Disk,
        names: &Names,
        order: Order,
        files: &[Crashed],
        allowed: &BTreeSet<usize>,
        warned: bool,
        told: (&[Call], &[Refusal]),
    ) -> Result<()> {
        self.add("crashes", 1);
        let mut state = DefaultHasher::new();
        allowed.hash(&mut state);
        for file in files {
            (file.name, file.file.is_some(), file.hash).hash(&mut state);
        }
        // The same files with the same promise, whatever else lies in the folder.
        if self.seen.insert(state.finish()) {
            self.add("states", 1);
        }
        let fitting = |files: &mut dyn Iterator<Item = &Verdict>| {
            let mut fitting = allowed.clone();
            for verdict in files {
                match verdict {
                    Verdict::Fits(steps) => fitting.retain(|step| steps.contains(step)),
                    Verdict::Refused(_) | Verdict::Wrong(_) => fitting.clear(),
                }
            }
            fitting
        };
        let steps = fitting(&mut files.iter().map(|file| &file.verdict));
        let Some(step) = steps.first().copied() else {
            // A short write into the middle of a file that is torn itself is counted apart, as long
            // as the library sees it and the file is sound with the write and without it.
            for (place, file) in files.iter().enumerate() {
                if let (Some((id, arrived)), Verdict::Refused(_)) = (&file.file, &file.verdict)
                    && let Some(untorn) = disk.untorn(*id, arrived)
                {
                    let mut sound = true;
                    for arrived in untorn {
                        let other = self.look(disk, file.name, Some((*id, arrived)))?;
                        let verdicts = files.iter().enumerate().map(|(number, file)| {
                            if number == place {
                                &other.verdict
                            } else {
                                &file.verdict
                            }
                        });
                        sound &= !fitting(&mut { verdicts }).is_empty();
                    }
                    if sound {
                        self.add("torn", 1);
                        return Ok(());
                    }
                }
            }
            self.fault(disk, order, files, allowed, told, "");
            return Ok(());
        };
        let newest = files.iter().all(|file| file.whole);
        // After every call at least the usual state is used once more, and some of the others.
        let share = self.depth.next_saves[usize::from(!newest || order != Order::Journal)];
        if self.random.below(share) == 0 {
            let random = |disk: &Disk, id, random: &mut Random| {
                let light = Effort {
                    pieces: 1,
                    mixtures: 1,
                };
                let mut arrivals = disk.arrivals(id, light, random);
                arrivals.swap_remove(random.below(arrivals.len()))
            };
            let chosen: BTreeMap<_, _> = files
                .iter()
                .filter_map(|file| file.file.as_ref().map(|(id, arrived)| (*id, arrived)))
                .collect();
            let mut numbers = Random::new(self.random.below(1 << 30) as u64);
            let tree = tree_of(disk, names, |id| match chosen.get(&id) {
                Some(arrived) => disk.bytes(id, arrived),
                None => disk.bytes(id, &random(disk, id, &mut numbers)),
            });
            // The library syncs the names of a new history folder once. If that fails, a drive with
            // the weaker order can still lose them together with the history.
            let refused = told.1.iter().any(|refusal| refusal.number.is_some());
            let warned = warned || refused && order == Order::Weaker;
            if let Some(problem) = self.go_on(&tree, step, warned, order)? {
                self.fault(disk, order, files, allowed, told, &problem);
            }
        }
        Ok(())
    }

    /// Looks at the history of PGN files after the crash and saves once more. Returns what went
    /// wrong.
    fn go_on(
        &mut self,
        tree: &Tree,
        step: usize,
        warned: bool,
        order: Order,
    ) -> Result<Option<String>> {
        let root = self.folder.root();
        let mut state = DefaultHasher::new();
        (step, warned, tree).hash(&mut state);
        let state = state.finish();
        if !self.saved_again.insert(state) {
            return Ok(None);
        }
        let files = self.expected[step].clone();
        let pgn = files.iter().find(
            |(_, content)| matches!(content, Content::Pgn(_, earlier) if !earlier.is_empty()),
        );
        if let (Some((name, content)), false) = (pgn, warned) {
            let history: Vec<_> = (tree.iter())
                .filter(|(path, _)| path.starts_with("data/") || path == name)
                .collect();
            let mut state = DefaultHasher::new();
            history.hash(&mut state);
            let key = (step, state.finish());
            if !self.known_history.contains_key(&key) {
                write_tree(&root, tree)?;
                let problem = plan::check_history(&root, name, content).err();
                let problem = problem.map(|problem| problem.to_string());
                self.add("histories", 1);
                self.known_history.insert(key, problem);
            }
            if let Some(problem) = &self.known_history[&key] {
                return Ok(Some(problem.clone()));
            }
        }
        write_tree(&root, tree)?;
        self.add("next-saves", 1);
        let problem = plan::save_again(&root, &files).err();
        let left = fs::read_dir(&root)?.flatten();
        let left =
            left.filter(|entry| entry.file_name().to_string_lossy().starts_with(".zobrist-"));
        // The library does not know the files of a saver again that was killed during an exchange,
        // because here they were written once more.
        let exchanged = tree.keys().any(|path| path.ends_with("/kept-lock"));
        if left.count() > 0 && order == Order::Journal && !exchanged {
            self.add("left-folders", 1);
        }
        Ok(problem.map(|problem| format!("the next save: {problem}")))
    }

    fn fault(
        &mut self,
        disk: &Disk,
        order: Order,
        files: &[Crashed],
        allowed: &BTreeSet<usize>,
        (calls, refusals): (&[Call], &[Refusal]),
        problem: &str,
    ) {
        self.add("faults", 1);
        let mut lines: Vec<_> = (refusals.iter())
            .map(|refusal| format!("refused: {refusal:?}"))
            .collect();
        // The last calls, and those since the first one that was refused by its number.
        let last: Vec<_> = calls
            .iter()
            .filter(|call| call.changes || call.refused)
            .collect();
        let by_number = |call: &&Call| {
            let mut refusals = refusals.iter().filter(|refusal| refusal.number.is_some());
            call.refused && refusals.any(|refusal| refusal.call == call.name)
        };
        let first = last.iter().position(by_number).unwrap_or(last.len());
        let last = &last[first.min(last.len().saturating_sub(12))..];
        lines.extend(last.iter().map(|call| call.text.clone()));
        lines.push(format!(
            "-- crash. Saves that have to be there: {allowed:?}"
        ));
        for file in files {
            let arrived = file
                .file
                .as_ref()
                .map_or("does not exist".to_owned(), |(id, arrived)| {
                    disk.describe(*id, arrived)
                });
            let verdict = match &file.verdict {
                Verdict::Fits(steps) => format!("It is as after the saves {steps:?}"),
                Verdict::Refused(error) => format!("The library refuses it: {error}"),
                Verdict::Wrong(error) => format!("It is wrong: {error}"),
            };
            lines.push(format!("{}: {arrived}. {verdict}", file.name));
        }
        lines.push(problem.to_owned());
        let text = format!("  {}", lines.join("\n  ").trim_end());
        self.faults.push(Fault { order, text });
    }

    /// Reports the shortest way to each kind of fault.
    fn finish(mut self, name: &str) -> Result<Counts> {
        self.faults
            .sort_by_key(|fault| (fault.order, fault.text.len()));
        if let Some(fault) = self.faults.first() {
            let all = self.faults.len();
            let journal = self
                .faults
                .iter()
                .filter(|fault| fault.order == Order::Journal);
            let journal = journal.count();
            return Err(crate::fault(format!(
                "{name} can lose games after {all} crashes, {journal} of them on a usual file \
                 system. The shortest one:\n{}\nCounts: {:?}",
                fault.text, self.counts
            )));
        }
        Ok(self.counts)
    }
}

/// The files that these names lead to.
fn tree_of(disk: &Disk, names: &Names, mut bytes: impl FnMut(Id) -> Vec<u8>) -> Tree {
    let mut tree = Tree::new();
    let mut open = vec![(ROOT, String::new())];
    while let Some((folder, path)) = open.pop() {
        for ((_, name), file) in names.range((folder, String::new())..(folder + 1, String::new())) {
            let path = format!("{path}{name}");
            if disk.files[*file].folder {
                open.push((*file, format!("{path}/")));
                tree.insert(path, None);
            } else {
                tree.insert(path, Some(bytes(*file)));
            }
        }
    }
    tree
}

/// Reads a file of the player and compares it with what it holds after each save. The scratch file
/// gets its bytes.
pub fn read_file(expected: &[Files], name: &str, bytes: &[u8], scratch: &Path) -> Result<Verdict> {
    let wanted = |step: &usize| expected[*step].get(name);
    let steps = 0..expected.len();
    let pgn = expected
        .iter()
        .any(|files| matches!(files.get(name), Some(Content::Pgn(..))));
    let games = if pgn {
        match plan::read_pgn(bytes) {
            Ok(games) => games,
            Err(error) => return Ok(Verdict::Wrong(error.to_string())),
        }
    } else {
        fs::write(scratch, bytes)?;
        match plan::read_database(scratch) {
            Ok(games) => games,
            Err(OpenError::Version { .. }) => {
                let fits = steps.filter(
                    |step| matches!(wanted(step), Some(Content::Earlier(old, _)) if old == bytes),
                );
                let fits: BTreeSet<_> = fits.collect();
                if fits.is_empty() {
                    return Ok(Verdict::Wrong(
                        "another file of an earlier version".to_owned(),
                    ));
                }
                return Ok(Verdict::Fits(fits));
            }
            Err(OpenError::Read(error)) => return Err(error.into()),
            Err(error) => return Ok(Verdict::Refused(error.to_string())),
        }
    };
    let fits = steps.filter(|step| {
        matches!(wanted(step), Some(content @ (Content::Database(_) | Content::Pgn(..)))
            if content.games() == games)
    });
    let fits: BTreeSet<_> = fits.collect();
    if fits.is_empty() {
        return Ok(Verdict::Wrong(format!(
            "{} games that nobody saved so",
            games.len()
        )));
    }
    Ok(Verdict::Fits(fits))
}

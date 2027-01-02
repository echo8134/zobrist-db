# Zobrist Library

The chess rules, the PGN reader and the database format of [Zobrist](https://zobrist.app), as two
Rust libraries. Players put a lifetime of games into files that this code reads and writes. A bug
that loses one of those games is the one bug we never accept.

## What comes first

Decide and test in this order, and stop at the first step that fails:

1. No game is lost or changed, also after a crash, a power cut, a full disk or a damaged byte.
2. Every search answer is right.
3. Files from earlier versions still open.
4. Only then speed and size.

A faster or smaller version that can lose, change or miss a game is rejected, whatever it gains.
Less code is better. Follow the code that is there and delete what your change replaces.

## Evidence

**No claim without evidence that someone else can check.** That holds for a fix, a test result and
a number, and for "no difference" as much as for a win.

- **A bug is real once it is reproduced.** Give the commit, the command or test, and the output.
  Report a suspected one at once, with the label `needs repro`. Nobody builds on it until the
  failure itself has been seen.
- **A fix starts with a test that fails without it.** Show both results for your own pull request:
  red at its base commit, green at its last commit. Red means that the same test with the same
  input fails at the assertion it is about. A build error, a missing tool or a run of no tests is
  not a red.
- **A test must show that it ran what it is about.** A test of two saves at once that can pass
  without a second save proves nothing. Count what was exercised and fail below the expected
  number.
- **A check is proven once it has noticed planted faults.** Only a named failure that fits the
  fault is a catch. A missing input, a killed runner, a full disk, a timeout or used-up retries is
  a broken run. A test that wrongly says "passed" is worse than no test.
- **Planted faults prove a check only for what was planted.** The check also has to stay green on
  the unchanged code and on a second right way to do the same thing. Running known faults again
  shows that they stay caught, not that the next one will be.
- **A list of what is covered names only what a check really exercises.** Everything else is
  listed as a gap.
- **A timing needs its setting.** Same input, same machine, both versions in turns, at least five
  rounds, median and spread. Name the input (real games, generated ones, or copies of a smaller
  file), the kind of machine (cores, memory, drive, never its name) and whether it was quiet. A
  timing from a busy or shared machine is rough. Say so, and don't decide on it. Check that both
  versions gave the same answers before you compare their times. Report what got worse too.
- **A count needs its list.** For "31 of 40 noticed" or "no game lost in 60,000 files", keep every
  input and every result, say what was left out and why, and give the command or the file that a
  second person can run. For a large set that a program makes the same way every time, the
  program, its seed, its commit and a checksum of what it made can stand in for the inputs.
- **Say what you did not check.** "Not proven" is a result.

## How work lands

We merge small changes often. A fix that waits in a branch protects nobody.

- **One fault or one topic per pull request.** Open it when its failing test exists. Don't collect
  fixes into a batch.
- **Push every finished step.** Work that exists on one machine only is at risk. Push your branch
  at least once an hour, and results and notes with it. What has to stay private goes to a private
  repository, not nowhere.
- **An open fault or a gap in the tests becomes an issue when it is found**, not when it is fixed.
  The pull request that fixes it closes it. An issue filed without the forms gets its labels by
  hand.
- **Every pull request has one owner**, who answers its review and merges it. Before you push to
  a branch that is not yours, read its newest commits and comments, and say on the pull request
  what you are about to do.
- **GitHub runs the checks**, on Linux, macOS and Windows, so they cost no time on the machine
  where you measure.
- **Merge when**, on the last commit, `check` is green, every other check that applies to the
  changed files has run and is green, and one Codex review has completed with each finding fixed
  or answered. A job that is skipped by design, such as the planted faults when the checker did
  not change, is fine. A check that applies and is missing, cancelled or undecided blocks the
  merge. Writing the gap down does not lift that.
- **The second checker applies to every change of the code or the build.** It is the workflow
  `Independent database checker`, and its job `compare` is not the `compare` of the performance
  workflow. GitHub starts it for `crates/`, for `Cargo.toml`, `Cargo.lock` and
  `rust-toolchain.toml`, for its own folder and for its own workflow file. If a change can reach
  the library another way, start it yourself and link the run:
  `gh workflow run second-checker.yml -f commit=YOUR-COMMIT -f baseline=COMMIT-OF-MAIN`.
- **A red check is read, not rerun.** If the failure has nothing to do with the change, find or
  file the issue of that test, add the run to it, and rerun once.
- **Test what will be on `main`.** GitHub ran `check` on your branch merged into the `main` of
  that moment, and the second checker on your last commit alone. If `main` has since moved in
  something that your change builds on or is tested with (its crate, a crate that it uses, the
  checker, a shared test file or the build), bring the branch up to date or run the tests on
  `main` plus the change before you merge. Say for each result which of the two it is for: your
  last commit, or the merge with `main`. After the merge, look at the run of `main`.
- **Squash with the title and the description as the message**, and read the message before you
  merge. GitHub adds a `Co-authored-by` line for every other author of the branch by itself.
- **If `main` turns red, fixing it comes before everything else.**
- Work on `tools/second-checker` alone goes into a pull request of its own, because it starts
  the planted faults as 15 more jobs.
- **A planted fault follows the code that it patches.** A change that moves or rewrites that code
  refits the fault in the same pull request, also when the right answer stays the same. The
  checker's own tests fail when a fault no longer fits.
- **What has to change together, changes together.** When a change makes another answer the
  right one (a limit, a rule of the editor, the stored bytes), the checker's expectation, the
  planted fault, the fixture or the model test that held the old answer changes in the same pull
  request. The description names each of them and who checked it apart from the author.

## Changes to saving or to the file format

These can lose games, so they need more than the usual checks.

- Say which part changes: the stored games, a player's PGN file, or an index. An index counts as
  one that can be built again only when a test shows it: with the index missing or damaged, every
  game is found as by reading the whole file, or the file is refused with an error. Without that
  test, treat it like the stored games.
- Say `Format: unchanged` or `Format: N to M` in the pull request. The number belongs to the
  database file and stands for what a reader must know to read every game. It changes when a
  reader of version N could refuse or misread a file that the new code writes, and then it needs
  a tested upgrade from every earlier version that we still open. If the bytes change and the
  number stays, show an earlier reader of the same version opening the new file: a released one,
  or the one from before your change if none was released. Every game and every comment has to
  come back the same.
- A player's PGN file has no number. For a change to what we write there, show that a file which
  another program wrote keeps every game and every comment.
- Run the full [crash tests](.github/workflows/crash-tests.yml) for the last commit and link the
  run: `gh workflow run crash-tests.yml --ref YOUR-BRANCH -f commit=YOUR-COMMIT`. They take about
  50 minutes. Without `--ref`, the crash tests of `main` run on your library. Give the commit as
  well, because a branch moves, and write it down. A run for other commits counts too if the two
  that it names, `Library` and `Tests`, differ from yours only in files that the crash tests do
  not read: `.md` files and `tools/second-checker/`. Then
  `git diff --stat THEIR-COMMIT YOUR-COMMIT -- . ':!*.md' ':!tools/second-checker'` prints
  nothing. So it can start before the pull request that yours builds on is merged.
- Name the versions whose files you tested with each other, and those that you did not. A few
  files of one version show only those files.
- For a change that the app has to follow, the app's pull request pins your last commit first, so
  that its checks run before the library merges. After the merge it pins the merged commit and
  runs them again. Here we write only that the app's checks passed, and for which commit.
- Say whether the fix has reached a release. A fix on `main` protects nobody until the app ships
  it.

## Keep private things private

This repository is public. Never put these into a commit, a pull request or an issue:

- games that are not public, and comparison results for other programs;
- the planted faults of a round that is still running. Describe the gap in general, never the
  patch;
- names and paths of private machines, session links, and anything from a private repository;
- "generated by" or co-author lines.

## Finding your way

- `crates/core` is `zobrist-core`: PGN, games and chess rules.
- `crates/store` is `zobrist-store`: the database file, saving and searching. The top of
  [`crates/store/src/lib.rs`](crates/store/src/lib.rs) describes the file format.
- Three sets of tests guard them: the tests beside the code, the
  [crash tests](crates/store/tests/crash/main.rs), and the
  [second checker](tools/second-checker/README.md), which reads the files with code of its own
  and compares the answers.
- `scripts/check-deps.sh` lists what each crate may depend on.

## Checking your work

- `scripts/check.sh --all` runs what the `libraries` job runs. The [README](README.md) says what
  it needs, and how to run the crash tests and the performance comparison.
- Name anything that you could not check.

## Code Review Rules

Report these as P1:

- Anything that can lose or change a game: a save that reports success before the data is safe, a
  reader that drops or changes part of a game without an error, a crash or power cut that leaves
  a file that does not open.
- A wrong search answer: a game that is missing from a result, or in it wrongly.
- A panic on bytes that a file or a PGN can contain.
- A change to the stored bytes that an earlier reader of the same format version could refuse or
  misread, or a new version without a tested upgrade from every earlier version that we still
  open.
- A removed, skipped or weaker test, unless the PR description has a line
  `Weaker on purpose: FILE, because REASON` with a convincing reason.
- A test that can pass without running the code it is about.
- A test changed to hide a bug it exposed.
- A check or limit loosened without a reason in the PR description.

Don't report a change for being big or unconventional. Leave formatting, naming and lint to CI.

## Why

The fault or the question, as a player or a caller of the library meets it, in one to three sentences. Add `Closes #N`.

## What changed

One to three bullets. Name a path or a symbol only when it carries the change.

## Scope

What this PR covers and what it leaves out on purpose.

## Tradeoffs

The alternatives a reviewer would ask about, one line each.

## Blast Radius

Who or what this PR touches, and why that is safe or risky. For a change to saving or to the stored bytes: `Format: unchanged` or `Format: N to M`, and which versions you tested with each other's files.

## Verification

- The base and the last commit that you tested.
- For a fix: the test that is red at the base and green at the last commit, with the command or the run link. Red is a failed assertion of that test, not a build error. Say how the test shows that it ran the failing path.
- For a change that makes another answer the right one: the checker's expectation, planted fault, fixture or model test that changed with it, and who checked it apart from you.
- For a timing: the input and the operation, that both versions gave the same answers, rounds, median and spread, the kind of machine and whether it was quiet.
- For a count: the list behind it, or the program, seed and commit that make it again, and what was left out.
- For a change to saving or to the stored bytes: the full crash-test run for the last commit or for one with the same files.

A check that applies has to run before the merge. List what no check covers as a gap, and a failed run that you reran, with its issue. A weaker or removed test or a loosened limit needs the line `Weaker on purpose: FILE, because REASON`.

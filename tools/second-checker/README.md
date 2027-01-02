# Independent database checker

The checker reads games in two ways. A small program built with the library
reports what its public API sees. A separate Rust program reads the original
PGN with `pgn-reader`, plays the moves with `shakmaty`, and decodes the database
itself. It shares no chess, PGN or storage code with the library.

## Compare two revisions

Run from a clean checkout on 64-bit Linux with Python 3.12 or later, Rust,
Git, tar, curl, zstd and strace. Set `data` to a directory for the three
[public Lichess files](https://database.lichess.org/) and `scratch` to a
directory for temporary builds. The first command downloads missing files,
checks their SHA-256 digests and fetches the locked Rust dependencies.

```sh
candidate=$(git rev-parse HEAD)
base=$(git rev-parse origin/main)
python3 -B tools/second-checker/inputs.py --data "$data" "$candidate" "$base"
tools/second-checker/check "$candidate" --against "$base" --data "$data" --out "$scratch"
```

The two commits must differ. A PR that only changes tests or the checker can
still compare identical library sources. Each build has its own source tree
and Cargo target. Each revision must read the other's games, indexes, save
history and search results on 15 databases. Omit `--against` for a standalone
check without these cross-reads. The nine library damage tests come from
the base in a comparison and from the checked commit in a standalone run.

The checker recognises both version 6 layouts. When a writer adds recovery
records, the checker verifies the header copies and tears an append header
to test recovery. It also changes one bit in the header's pointer and in each
record. The games must stay readable then, and the library's check of the
whole file must report the damage. A writer must keep the recovery records if
the base writes them. A new version or unknown trailer fails the run. Update the independent
decoder and its examples alongside any layout change.

## Public API and PGN inventory

The comparison generates Rustdoc for both crates from the candidate archive.
`inventory.txt` lists public paths, including re-exports, inherent methods,
types, public fields, variants and constants. Trait implementations and
private modules are outside this count. A new or stale path fails the run.
When adding an API, list its public items and add a comparison or mark the
gap. The same file lists PGN input families by hand. Rustdoc cannot discover
new grammar rules.

Each row names a check area, the kind of item, its parent and one or more
names. A comparison means at least one independent answer for the named
item. For example, an editor constructor is checked by observing its initial
state. It does not imply exhaustive input, error or branch coverage.
`-indirect` means only consequences are observed, `-error` marks a missing
comparison for the exact diagnostic, `-unused` marks a missing case and
`-unsupported` identifies input outside the text reader's dialect.
The count of functions includes the two public paths to `pgn_year`.

* `surface.py` compares complete games through edits, undo, redo, failed
  transactions, file history, appends after torn writes, imports and
  downloads. The expected games and old file bytes come from the fixtures.
* `notation.py` pairs inputs from other writers with independent canonical
  PGN and checks chess rules, readings, shapes and board coordinates.
* `studies.py` specifies a small book by hand, including overlapping dates,
  the newest ten games, variations and repeated positions.
* `sequences.py` replays promotions and consecutive material conditions and
  repeats ordered pages with the index directory removed. It requires the
  missing index diagnostic on the second copy and checks all stored games.
* `sizes.py` puts every count boundary inside a longer file, with distinct
  neighbours in the full rows on the pages touching each boundary.

## Repeat a generated failure

Each ordinary run prints one seed derived from the candidate commit. The
weekly run tries five consecutive seeds. Add `--seed 42` to run a specific
seed, including with `--full`. Use the same checker revision and Python
version. A search discrepancy triggers a replay that removes other queries,
then games, as long as a discrepancy remains. The log shows the remaining
request and PGN. Rebuilding smaller databases can lose the history of edits
or cross an index threshold. Keep the seed for the complete reproduction.

The probe gets requests and database paths. Only the independent reader
sees the source PGN when computing answers. It supplies the boards, moves
and annotations to `questions.py`, which scans them, groups matching copies
by occurrence in each collection and orders the results. Checks include

- all 12 conditions, including all three rating modes, alone, in conjunction
  with other kinds and twice in one query, before and after append and
  replacement in both scan and index mode
- ordered and filtered positions from one to four sources, also the same
  source twice, checking continuation counts per source, every origin on the
  requested page, the first matching ply and page lookups
- random legal variation trees through PGN import, export, copying, replacement
  and upgrades. The independent reader supplies both move encodings to
  `legacy.py`, which builds the five old layouts without using the library.

Only comparisons with a nonempty expected page earn query coverage. Missing
categories fail the run. The deterministic size sweep counts each completed
case separately, including game counts through 270,337, the two index merge
limits, common-position lists, text and move lengths, 16 KiB blocks,
64 MiB segments and the three thresholds for rewriting a file.

## What the numbers mean

The ordinary run samples standard games from January 2013, Chess960 games
from January 2015 and broadcasts from March 2024. It adds made-up games,
checks every stored move, variation, comment, symbol, tag and starting
position, and compares searches before and after edits, backups and upgrades.
Game counts include repeated checks after saves, 100,000 distinct empty
games for paging and 400 file publications. Each search counts an answer
or page. Faults count injected errors, interrupted saves, damaged bytes and
checks that the runner rejects invalid inputs. Linux system call traces
cannot establish how a particular drive behaves in a power cut.

Add `--full` to read all 157,255 valid games in the three files, check the
17 invalid Chess960 starts and exercise the 256 MiB parser limit with
moves and tags. The weekly run uses this option.

## Prove the checker catches faults

GitHub compares each PR that touches the crates, this tool or its workflow
with its base on main. Changes to the checker or workflow also plant the
faults in the last commit of the PR, because the checker describes that
library and not an earlier one. The weekly run uses main. A manual run
takes two commits and plants the faults in the first one.

To repeat the proof locally, choose an empty results directory and run
the following after fetching the inputs for your commit.

```sh
cd tools/second-checker
for group in {1..15}
do
    python3 -B mutations.py --control "$commit" --group "$group" \
        --data "$data" --out "$results" || exit 1
done
python3 -B mutations.py --control "$commit" --complete --out "$results"
```

Each group runs its checks on the unmodified source first. It then builds
a fresh copy for each fault in `faults.py`. A build failure, an edit that
doesn't apply exactly once or a surviving fault fails the job. The last
step requires all 141 discrepancies from the same checker and control
commits. They are counted separately from the ordinary run.
The generated mutation cases use seed 1. Each size mutation runs the part
of the sweep that exercises its boundary.

When the library changes, update any obsolete source fragments in
`faults.py` to cause the same mistake in the new code. Keep the fault
number and rerun its group on the new code. The checker never falls back
to an older library when an edit stops working.

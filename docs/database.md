# Database Architecture (Format Version 4)

A single high-level overview of how the `.zobrist` file format, derived indexes,
query paths, and invariants fit together in `crates/store`. Byte-level field
tables remain in the source module docs:
[`lib.rs`](../crates/store/src/lib.rs),
[`index_file.rs`](../crates/store/src/index_file.rs),
[`list_tables.rs`](../crates/store/src/list_tables.rs),
[`move_codes.rs`](../crates/store/src/move_codes.rs), and
[`upgrade.rs`](../crates/store/src/upgrade.rs).

## High-Level Layout

```mermaid
flowchart LR
    header["Header (bytes 0-27)\nmagic, version, state pointer"]
    state["State\nprevious state, counts,\nsegment & index tables"]
    seg["Segments (canonical)\n16 KiB packed blocks (raw / zstd)\nGames, Moves, Annotations,\nTag names, Tag values"]
    idx["Position Indexes (rebuildable)\nCards, Years, Lists, Tag values,\nPositions (buckets + common lists),\nDirectories, Footer"]
    query["Query Paths\nposition search, list filter/sort,\ngame replay"]

    header --> state
    state --> seg
    state --> idx
    idx --> query
    seg --> query
```

## Canonical vs. Rebuildable Data

| Layer | Source Module | Role | Rebuildable? |
| --- | --- | --- | --- |
| **Header & State** | `lib.rs` | Magic `ZOBRIST\0`, version `4`, offset/length/CRC-32 of newest state, tables of segments and indexes | State points to both; header swap commits changes |
| **Segments** (`Games`, `Moves`, `Annotations`, `Tag names`, `Tag values`) | `lib.rs`, `move_codes.rs` | Canonical game data split into 16 KiB blocks (uncompressed `0` or zstd `1`) with IEEE CRC-32 checksums | **No** — canonical source of truth |
| **Cards & Years** | `index_file.rs` | Compact display rows (blocks of 32 games) and `u16` year/result arrays | **Yes** |
| **List Tables** (`Ratings`, `Codes`, `White`, `Black`, `Date`, `Event`) | `list_tables.rs` | Fixed-width rating/ECO groups and prefix-compressed sorted dictionaries with delta-coded game orders | **Yes** |
| **Position Buckets & Common Lists** | `index_file.rs` | 80-bit position keys mapped to buckets; common positions (`>= 32` games) get direct posting lists with move counts | **Yes** |

## Crash Safety and Append Model

- The file is **append-only**: existing bytes stay in place, and new segments,
  indexes, and states are appended after the newest state and synced first.
- Once synced, bytes `12..27` of the header (state offset, length, CRC-32) are
  overwritten in a single write within one disk sector.
- After a crash, readers see either the previous committed state or the new one
  and ignore any trailing bytes after the newest state.
- Replacing an existing game keeps its game number, rewrites its segment, and
  rebuilds position indexes from that game onward. Small trailing segments are
  compacted during appends.

## Key Invariants and Assumptions

1. **80-bit position keys (`index_file.rs`):**
   - Leading bits select the bucket; the next 16 bits form the tag for common
     positions (`>= 32` games).
   - Equal 80-bit keys are treated as identical positions (collision probability
     is negligible even at billion-position scale).
   - Less common positions store only the first 12 bits of the tag, so readers
     **replay candidate games** to rule out tag collisions.
   - Each game counts once in the position index, at the first main-line
     occurrence of that position.
2. **Tail games without an index:**
   - Games appended after the last position index are searched by direct replay.
3. **Move encoding coupling (`move_codes.rs`):**
   - Main-line and variation moves are encoded as a 1-byte index (2 bytes when a
     position exceeds 255 reachable moves; `255` is escape/null) into the
     pseudo-legal reach order defined by `zobrist_core::rules::ChessPosition::reached_from`.
   - Changing the piece or square iteration order in `reached_from` changes the
     meaning of stored move bytes and breaks existing v4 files.
4. **Checksums:**
   - All checksums across header state pointers, segment block tables, cards,
     list groups, buckets, and footers are IEEE CRC-32.

## Query Paths

- **Position search:** hashes the target position to its 80-bit key, locates the
  bucket via the bucket directory, reads either the precomputed common posting
  list (with move/result counts) or replays the 12-bit tag candidates, and
  replays any unindexed tail games.
- **List filtering and sorting:** uses `list_tables.rs` (fixed-width ratings/ECO
  groups and sorted prefix-compressed dictionaries for White/Black/Date/Event)
  without decoding full card blocks.
- **Game loading:** resolves the card block or segment offset, decodes the
  relevant 16 KiB packed blocks, and reconstructs moves via `move_codes.rs` plus
  optional annotations.

## Version Upgrades (`upgrade.rs`)

- `upgrade_database` rewrites earlier versions (`1`–`3`) into version `4` via a
  replacement file and swaps it in only after verifying all games read back.
- Versions `2` and `3` stored uncompressed segments and `u16` moves; version `1`
  used seven flat parts with a 172-byte trailing table.
- Index layouts from earlier versions are discarded and rebuilt during upgrade.
  Independent index versioning (without rewriting canonical segments) is tracked
  in [`zobrist-db#22`](https://github.com/echo8134/zobrist-db/issues/22).

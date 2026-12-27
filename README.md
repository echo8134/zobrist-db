# Zobrist DB

Two Rust libraries for working with chess games offline. Neither needs the Zobrist application, an account or a server.

- [`zobrist-core`](crates/core/src/lib.rs) reads and writes PGN, edits games and applies chess rules.
- [`zobrist-store`](crates/store/src/lib.rs) reads, writes and searches local databases. It uses Core's game and position types.

This first extraction comes from [Zobrist at 466377b3](https://github.com/echo8134/zobrist/tree/466377b3202aaee9b82a6748f05ef05cbfc98ebd). It keeps the [version 4 file format](crates/store/src/lib.rs). Puzzle scoring and review scheduling stay with the application.

## Try it in another Rust project

With the two projects side by side, add these dependencies to your project's `Cargo.toml`. Use the same checkout for both libraries so Cargo resolves one copy of Core.

```toml
[dependencies]
zobrist-core = { path = "../zobrist-db/crates/core" }
zobrist-store = { path = "../zobrist-db/crates/store" }
```

Save this as `src/main.rs`. It creates a new file, opens it and checks the first game. The writer refuses to overwrite an existing file.

```rust
use std::error::Error;
use std::num::NonZeroU64;
use std::path::Path;

use zobrist_core::pgn;
use zobrist_store::{Database, DatabaseWriter};

fn main() -> Result<(), Box<dyn Error>> {
    let path = Path::new("example.zobrist");
    let game = pgn::read_single_game(b"1. e4 c5 2. Nf3 *").ok_or("invalid PGN")?;
    let mut writer = DatabaseWriter::create(path)?;
    writer.push(&game)?;
    writer.finish()?;

    let mut database = Database::open(path)?;
    assert_eq!(database.game(NonZeroU64::MIN)?, Some(game));
    Ok(())
}
```

Once Cargo has the dependencies cached, run `cargo run --offline`. For PGN and chess rules alone, depend only on `zobrist-core`.

## Check this checkout

Use the Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml). Fetch the locked dependencies once with `cargo fetch --locked` if needed.

```sh
cargo test --workspace --locked --offline
cargo run --release --locked --offline -p zobrist-store --example position_walk -- --games 10000
```

The example creates a temporary database, checks position searches against full game replay and writes CSV to standard output. It leaves the operating system file cache warm.

Run `scripts/check.sh --all` for the full library checks. They also require Bash, jq, cargo-nextest and cargo-deny. CI pins the tool versions. The advisory check refreshes its data over the network.

## License

[GPL-3.0-or-later](LICENSE)

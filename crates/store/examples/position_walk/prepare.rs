use std::fs::File;
use std::io::{self, Write};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;

use sha2::{Digest, Sha256};
use zobrist_core::game::Game;
use zobrist_core::pgn;
use zobrist_core::rules::ChessPosition;
use zobrist_store::{Database, import_pgn};

use super::{PAGE_SIZE, Random, Result};

fn write_digest(digest: Sha256) -> io::Result<()> {
    let mut output = io::stdout().lock();
    for byte in digest.finalize() {
        write!(output, "{byte:02x}")?;
    }
    writeln!(output)
}

struct Probe {
    number: u64,
    ply: usize,
    position: ChessPosition,
    expected: Vec<u64>,
}

impl Probe {
    fn sample(database: &mut Database, random: &mut Random, limit: u64) -> Result<Self> {
        let number = random.below(database.game_count()) + 1;
        let game = database
            .game(NonZeroU64::new(number).ok_or("Invalid game number")?)?
            .ok_or("Missing sample game")?;
        let length = limit.min(game.steps().count() as u64);
        let ply = usize::try_from(random.below(length.max(1)) + 1)?;
        let position = game.steps().nth(ply - 1).map_or_else(
            || game.start_position().clone(),
            |step| step.position_after(),
        );
        Ok(Self {
            number,
            ply: if length == 0 { 0 } else { ply },
            position,
            expected: Vec::new(),
        })
    }

    fn verify(&self, database: &mut Database) -> Result<()> {
        let mut digest = Sha256::new();
        let total = self.expected.len();
        for page in 1..=total.div_ceil(PAGE_SIZE).max(1) {
            let requested = NonZeroUsize::new(page).ok_or("Pages start at one")?;
            let found = database
                .search_position(&self.position, None, requested)?
                .games;
            let start = (page - 1) * PAGE_SIZE;
            let expected = &self.expected[start..total.min(start + PAGE_SIZE)];
            let actual: Vec<_> = found.rows.iter().map(|row| row.number).collect();
            if found.total != total || expected != actual {
                return Err(format!(
                    "Source game {}, ply {}, page {page}: expected {total} matches, got {}. Expected games {expected:?}, got {actual:?}",
                    self.number, self.ply, found.total
                ).into());
            }
            for number in actual {
                digest.update(number.to_le_bytes());
            }
        }
        write!(io::stdout(), "query,{},{},{total},", self.number, self.ply)?;
        write_digest(digest)?;
        Ok(())
    }
}

fn replay(game: &Game, number: u64, probes: &mut [Probe]) {
    let mut last = None;
    for step in game.steps() {
        for probe in &mut *probes {
            if probe.position == *step.position_before() && probe.expected.last() != Some(&number) {
                probe.expected.push(number);
            }
        }
        last = Some(step);
    }
    let end = last.map_or_else(
        || game.start_position().clone(),
        |step| step.position_after(),
    );
    for probe in probes {
        if probe.position == end && probe.expected.last() != Some(&number) {
            probe.expected.push(number);
        }
    }
}

pub(super) fn check(source: &Path, path: &Path, seed: u64) -> Result<()> {
    let report = import_pgn(source, path, |_| Ok(())).map_err(|error| format!("{error:?}"))?;
    if report.games == 0 || report.problems != 0 {
        return Err(format!(
            "Imported {} games with {} problems",
            report.games, report.problems
        )
        .into());
    }
    let mut database = Database::open(path)?;
    if report.games != database.game_count() {
        return Err("The database lacks imported games".into());
    }
    database.verify()?;
    database.verify_index()?;
    let mut random = Random(seed);
    let mut probes = Vec::new();
    for _ in 0..8 {
        probes.push(Probe::sample(&mut database, &mut random, 4)?);
        probes.push(Probe::sample(&mut database, &mut random, u64::MAX)?);
    }

    let count = database.game_count();
    let mut games = database.games()?;
    let mut number = 0;
    let mut digest = Sha256::new();
    let mut exported = Vec::new();
    let mut check_game = |entry| -> Result<()> {
        number += 1;
        let pgn::Entry::Game {
            game,
            problem: None,
            ..
        } = entry
        else {
            return Err(format!("Problem in PGN entry {number}").into());
        };
        let stored = games
            .next()
            .ok_or_else(|| format!("Missing game {number}"))??;
        if stored != *game {
            return Err(format!("Game {number} differs from source").into());
        }
        replay(&game, number, &mut probes);
        exported.clear();
        pgn::write_game(&stored, &mut exported)?;
        digest.update(&exported);
        digest.update(b"\n");
        Ok(())
    };
    let mut result = Ok(());
    pgn::read_games(File::open(source)?, |entry| {
        if result.is_ok() {
            result = check_game(entry);
        }
    })?;
    result?;
    if games.next().is_some() || number != report.games || number != count {
        return Err("Source and database game counts differ".into());
    }
    drop(games);
    write!(
        io::stdout(),
        "export,{},,{number},",
        zobrist_store::FORMAT_VERSION
    )?;
    write_digest(digest)?;
    for probe in probes {
        probe.verify(&mut database)?;
    }
    Ok(())
}

#[test]
fn rejects_a_different_game_with_the_same_total() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("games.zobrist");
    let mut writer = zobrist_store::DatabaseWriter::create(&path)?;
    for source in [b"1. e4 *", b"1. d4 *", b"1. e4 *"] {
        writer.push(&pgn::read_single_game(source).ok_or("Invalid fixture")?.game)?;
    }
    writer.finish()?;
    let mut database = Database::open(&path)?;
    let game = database.game(NonZeroU64::MIN)?.ok_or("Missing game")?;
    let probe = Probe {
        number: 1,
        ply: 1,
        position: game.steps().next().ok_or("Missing move")?.position_after(),
        expected: vec![1, 2],
    };
    let error = probe
        .verify(&mut database)
        .err()
        .ok_or("Accepted the wrong game")?;
    assert_eq!(
        error.to_string(),
        "Source game 1, ply 1, page 1: expected 2 matches, got 2. Expected games [1, 2], got [1, 3]"
    );
    Ok(())
}

//! Makes random edits in the editor and in a simple model of it, and compares the two after every
//! edit. The model shares the rules of chess with the library and nothing else.
//!
//! A failure names its seed and the fewest edits that still show it. These variables repeat it or
//! try other games:
//!
//! ```text
//! RANDOM_EDITS_SEED=17 RANDOM_EDITS_GAMES=1 cargo test -p zobrist-core --test random_edits
//! ```

#![expect(
    clippy::unwrap_used,
    reason = "a helper that cannot read its own fixture fails the test"
)]

use std::env;
use std::panic::{AssertUnwindSafe, catch_unwind};

use zobrist_core::game::{Game, GameBuilder};
use zobrist_core::pgn::{Entry, Reason, read_games, read_single_game};
use zobrist_core::rules::ChessPosition;

use comments::LIMIT;
use edits::{EDITS, EDITS_OF_A_LONG_GAME, Edit, long_text};
use model::Content;
use random::Random;
use session::{FULL, Session, Tally, WRITTEN, shortened};

mod comments;
mod edits;
mod model;
#[path = "../shared/random.rs"]
mod random;
mod reader;
mod session;

/// Every eighth of them is very deep and gets fewer edits, because each takes much longer there.
const GAMES: u64 = 200;
const EDITS_OF_A_GAME: usize = 120;
const EDITS_OF_A_DEEP_GAME: usize = 40;
/// The games with comments as long as possible, which take much longer still.
const LONG_GAMES: u64 = 24;
const MOST_EDITS_OF_A_LONG_GAME: usize = 10;

/// The games that the edits start from and take notes and lines from. A very deep one is added,
/// which the one with a late comment meets in its deepest line. None has an empty comment behind a
/// variation, because such a comment moves to the move before it once the variation is deleted
/// and the game is written and read.
const SOURCES: [&str; 12] = [
    "*\n",
    "[White \"Ada\"]\n[FEN \"nowhere\"]\n[Result \"*\"]\n\n*\n",
    "[Event \"Open\"]\n[Site \"?\"]\n[Site \"Home\"]\n[Date \"2024.02.29\"]\n[Round \"1\"]\n[White \"Ada\"]\n\
     [Black \"Zoë\"]\n[Result \"1-0\"]\n[ECO \"C20\"]\n\n\
     {Before [%csl Ge4]} 1. e4 $1 {[%clk 1:02:03] good [%eval 0.50,20]} {second} ({other} 1. c4 \
     (1. Nf3 d5)) (1. d4 $14 $1 d5 (1... Nf6 {Indian} 2. c4) (1... f5) 2. c4) 1... e5 $2 $10 \
     {[%emt 0:05:07] and [%emt 1:02:03]} 2. Nf3 {[%cal Ge2e4,Rd1h5] [%clk 1:2:3]} Nc6 3. Bb5 1-0\n",
    "[White \"Ada\"]\n[FEN \"4k3/P6p/8/8/8/8/p6P/R3K2R b KQ - 3 37\"]\n\n\
     {set up} 37... h5 {first} (37... h6 38. a8=Q+ Ke7) 38. O-O {[%zobrist before] before} h4 \
     {[%zobrist literal] [%zobrist before] as written} 39. Rf7 *\n",
    "[Variant \"Chess960\"]\n[FEN \"bqnbrnkr/pppppppp/8/8/8/8/PPPPPPPP/BQNBRNKR w HEhe - 0 1\"]\n\n\
     1. Ng3 Ng6 2. O-O (2. f4) 2... O-O *\n",
    "[White \"Ada\"]\n[Black \"Ben\"]\n[Black \"Cy\"]\n[Event \"A\"]\n[Event \"B\"]\n\n\
     {One} {[%clk 0:05:07]} {} {two [%csl Ra1,Bh8]} 1/2-1/2\n",
    "1. e4 -- 2. d4 {passed} (2. Nf3 -- 3. Ng1) 2... -- {[%csl Ge4,x] [%clk  0:05:07 ]} 0-1\n",
    "1. e4 (1. d4 (1. Nc3) (1. b3 e5) 1... d5 2. c4) (1. e4 {again} e5 2. Nf3 (2. Nc3) 2... Nc6) (1. d4 d5 2. Nf3 (2. c4 \
     e6)) 1... c5 (1... e5 2. f4) *\n",
    "1. d4 (1. e4 (1. c4) (1. Nf3)) (1. f4 (1. g3)) (1. b3 e5) 1... d5 (1... Nf6 (1... e6) \
     (1... f5)) (1... c5 2. d5) 2. c4 (2. Nf3 (2. Bf4 (2. e3)) (2. Nc3)) (2. g3 c6) 2... e6 *\n",
    "1. Nf3 Nf6 2. Ng1 Ng8 3. Nf3 {[%eval +0.35]} (3. e4 e5) Nf6 4. Ng1 Ng8 *\n",
    "1. e4 $5 $14 $6 e5 2. Nc3 a6 3. h4 {late} (3. a3) 3... d5 (3... a5 4. Nf3 (4. b3) 4... Nc6) 4. d4 *\n",
    "[FEN \"7k/5Q2/8/8/8/8/8/K7 w - - 97 80\"]\n[Round \"2\"]\n[Round \"3\"]\n[Result \"*\"]\n\n\
     80. Qf1 $1 $3 $146 $18 Kg7 (80... Kh7 {[%eval #-3,12] x [%eval 1]}) 1/2-1/2\n",
];

/// A game that an earlier version stored. It had refused the `FEN` tag, and then somebody played
/// these moves from the usual start. No reader gives them back.
const STORED: &str = "[White \"Ada\"]\n[FEN \"nowhere\"]\n\n1. e4 e5 *\n";

/// A game whose variations are nested as deeply as possible. The last one begins with a move that
/// no other line has, and the first one can only be promoted if the others get no deeper.
fn deep_source() -> String {
    let moves = ["3. Nf3", "3. f4"].into_iter().cycle();
    let open: Vec<&str> = moves.take(254).collect();
    let close = ")".repeat(255);
    format!(
        "1. e4 (1. d4) 1... e5 2. Nf3 (2. Nc3 a6 {} (3. h4 a5 4. Nf3{close} *\n",
        open.join(" (")
    )
}

/// Reads one game without mistakes, or the tags of one whose `FEN` tag was refused.
fn read(source: &str) -> Option<Game> {
    let mut refused = None;
    read_games(source.as_bytes(), |entry| {
        if let Entry::Game { game, problem, .. } = entry
            && problem.is_some_and(|problem| problem.reason == Reason::InvalidFen)
        {
            refused = Some(*game);
        }
    })
    .unwrap();
    refused.or_else(|| read_single_game(source.as_bytes()))
}

/// Games with a comment as long as possible. Without the variation beside it, or as the main line,
/// it needs a mark, and the evaluation in the other one can become longer.
fn long_sources() -> [String; 2] {
    let fill = long_text("", "é", LIMIT - 20);
    [
        format!("1. e4 (1. d4 d5) {{{fill}[%eval 1] is enough. }} 1... e5 2. Nf3 *\n"),
        format!("1. e4 {{[%eval 1] {fill}an edge. }} 1... e5 (1... c5 2. c3) 2. Nf3 *\n"),
    ]
}

fn game(source: &str) -> Game {
    let game = read(source).unwrap();
    if source != STORED {
        return game;
    }
    let mut stored = GameBuilder::new(game.tags().to_vec(), ChessPosition::default());
    for played in ["e4", "e5"] {
        stored.play(played.parse().unwrap()).unwrap();
    }
    stored.finish(game.result())
}

/// An edit and the seed of all that it chooses. Edits can be left out of a story without a change
/// to the choices of the others.
#[derive(Clone, Copy)]
struct Step {
    edit: Edit,
    seed: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Usual,
    Deep,
    Long,
}

impl Step {
    /// Any edit, or in a deep game one that depends on the depth.
    fn choose(random: &mut Random, kind: Kind) -> Self {
        let of_depth = |edit: Edit, outcomes: &str| {
            edit == Edit::GoTo || edit.is_navigation() || outcomes.contains("TooDeep")
        };
        let all = EDITS.iter();
        let all = all.filter(|(edit, _, outcomes)| kind != Kind::Deep || of_depth(*edit, outcomes));
        let mut all: Vec<Edit> = all
            .flat_map(|(edit, count, _)| vec![*edit; *count])
            .collect();
        if kind == Kind::Long {
            all = EDITS_OF_A_LONG_GAME.to_vec();
        }
        Self {
            edit: all[random.below(u16::try_from(all.len()).unwrap())],
            seed: random.number(),
        }
    }
}

/// Plays a story from the start. Returns what was tried, or the story up to the first difference.
fn tell(source: &str, others: &[Game], steps: &[Step], kind: Kind) -> Result<Tally, String> {
    let mut session = Session::new(game(source), others.to_vec(), kind);
    let told = catch_unwind(AssertUnwindSafe(|| {
        session.compare()?;
        session.compare_written()?;
        for &step in steps {
            session.take(step)?;
        }
        session.unwind()
    }));
    let difference = match told {
        Ok(Ok(())) => return Ok(session.tally),
        Ok(Err(difference)) => difference,
        Err(_) => "a panic, which is printed above".to_owned(),
    };
    Err(format!(
        "{}\n{}\n\n{difference}",
        shortened(source),
        session.story.join("\n")
    ))
}

/// Leaves out edits as long as the story still shows a difference. Returns nothing if the
/// difference does not come up again.
fn reduced(source: &str, others: &[Game], mut steps: Vec<Step>, kind: Kind) -> Option<String> {
    let mut source = source;
    if tell(SOURCES[0], others, &steps, kind).is_err() {
        source = SOURCES[0];
    }
    let mut length = steps.len().div_ceil(2);
    while length > 0 {
        let mut start = 0;
        while start < steps.len() {
            let mut fewer = steps.clone();
            fewer.drain(start..steps.len().min(start + length));
            if tell(source, others, &fewer, kind).is_err() {
                steps = fewer;
            } else {
                start += length;
            }
        }
        length /= 2;
    }
    tell(source, others, &steps, kind).err()
}

fn number(name: &str, usual: u64) -> u64 {
    env::var(name).map_or(usual, |value| value.parse().unwrap())
}

#[test]
fn the_plain_reader_and_the_library_read_the_same_games() {
    for source in SOURCES
        .map(str::to_owned)
        .into_iter()
        .chain([deep_source()])
    {
        assert_eq!(
            reader::read(&source),
            Content::of(&game(&source)),
            "{source}"
        );
    }
}

/// Long stories hardly ever do this in a game that still has only its tags.
#[test]
fn a_step_that_takes_everything_back_leaves_a_refused_start_position() {
    let others = SOURCES.map(game);
    let mut taken_back = 0;
    for seed in 1..=400 {
        let edit = Edit::InOneStep;
        let told = tell(SOURCES[1], &others, &[Step { edit, seed }], Kind::Usual);
        let seen = told.unwrap_or_else(|difference| panic!("seed {seed}\n{difference}"));
        let key = ("InOneStep".to_owned(), "taken-back".to_owned());
        taken_back += seen.get(&key).copied().unwrap_or_default();
    }
    assert!(taken_back >= 10, "only {taken_back} steps did it");
}

/// Tells a story for each seed and adds up what happened. Returns nothing if only some of the usual
/// stories were asked for, in which something can be missing.
fn tell_all<'source>(
    usual: u64,
    story: impl Fn(&mut Random, u64) -> (&'source str, &'source [Game], usize, Kind),
) -> Option<Tally> {
    let first = number("RANDOM_EDITS_SEED", 1);
    let games = number("RANDOM_EDITS_GAMES", usual);
    let mut tally = Tally::new();
    for seed in first..first + games {
        let mut random = Random(seed);
        let (source, others, edits, kind) = story(&mut random, seed);
        let steps: Vec<_> = (0..edits)
            .map(|_| Step::choose(&mut random, kind))
            .collect();
        let difference = match tell(source, others, &steps, kind) {
            Ok(seen) => {
                for (key, count) in seen {
                    *tally.entry(key).or_default() += count;
                }
                String::new()
            }
            Err(whole) => reduced(source, others, steps, kind).unwrap_or(whole),
        };
        assert!(
            difference.is_empty(),
            "seed {seed}, repeat it with RANDOM_EDITS_SEED={seed} RANDOM_EDITS_GAMES=1\n{difference}"
        );
    }
    (games >= usual).then_some(tally)
}

fn assert_seen(tally: &Tally, expected: impl Iterator<Item = (String, String)>) {
    let missing: Vec<_> = expected.filter(|key| !tally.contains_key(key)).collect();
    assert!(
        missing.is_empty(),
        "{missing:?} never came up in {tally:#?}"
    );
}

#[test]
fn random_edits_give_the_same_game_as_a_simple_model() {
    let deep = deep_source();
    let sources = [STORED].into_iter().chain(SOURCES).chain([deep.as_str()]);
    let sources: Vec<&str> = sources.collect();
    let others: Vec<Game> = sources.iter().map(|source| game(source)).collect();
    let tally = tell_all(GAMES, |random, seed| {
        if seed % 8 == 0 {
            let met = &others[others.len() - 3..];
            (deep.as_str(), met, EDITS_OF_A_DEEP_GAME, Kind::Deep)
        } else {
            let source = sources[random.below(13)];
            (source, &others[..], EDITS_OF_A_GAME, Kind::Usual)
        }
    });
    let edits = EDITS.iter().flat_map(|(edit, _, outcomes)| {
        let outcomes = outcomes.split(' ');
        outcomes.map(move |outcome| (format!("{edit:?}"), outcome.to_owned()))
    });
    let written = WRITTEN.map(|what| ("written".to_owned(), what.to_owned()));
    if let Some(tally) = tally {
        assert_seen(&tally, edits.chain(written));
    }
}

/// Whatever an edit leaves behind can be written and is read again unchanged, also if the text of a
/// comment has no byte to spare.
#[test]
fn random_edits_of_the_longest_comments_can_be_written() {
    let sources = long_sources();
    let others = sources.each_ref().map(|source| game(source));
    let tally = tell_all(LONG_GAMES, |random, _| {
        let source = &sources[random.below(2)];
        let edits = 1 + random.below(u16::try_from(MOST_EDITS_OF_A_LONG_GAME).unwrap());
        (source, &others, edits, Kind::Long)
    });
    if let Some(tally) = tally {
        let full = FULL.map(|(what, _)| ("written".to_owned(), what.to_owned()));
        assert_seen(&tally, full.into_iter());
    }
}

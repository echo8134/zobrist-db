//! Takes the games that can still be read out of a damaged database.
//!
//! Every block has a checksum, so what is read is what was saved. What a rescue adds is to go on
//! behind a damaged block. It does so only from places that the file names itself: the start of
//! each segment, whose rows, moves and annotations belong to the same games, and the games whose
//! places an index holds.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::ops::RangeInclusive;
use std::path::Path;
use std::slice;
use std::sync::Arc;

use zobrist_core::game::{Game, GameBuilder, Tag};
use zobrist_core::rules::ChessPosition;

use crate::codec::{Header, damaged, read_number, read_texts, skip_annotations};
use crate::storage::{ANNOTATIONS, GAMES, MOVES, NAMES, PartReader, Place, Source, State, VALUES};
use crate::{Database, DatabaseWriter, MAGIC, OpenError, PendingWrite, VERSION};

/// What a rescue could save. A game that is in none of these lists came out exactly as it was
/// saved. Unless [`is_complete`](Self::is_complete) says so, the new database is not a full copy.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "it names the games that are missing or not complete"]
pub struct Rescue {
    /// How many games the new database has. Those that lack something count too.
    pub games: u64,
    /// The games in the new database that lack something, in ascending order.
    pub incomplete: Vec<IncompleteGame>,
    /// The games that are not in the new database, in ascending order.
    pub missing: Vec<MissingGames>,
    /// Which save of the damaged database the games are from.
    pub save: RescuedSave,
}

impl Rescue {
    /// Whether the new database has every game of the last save without any change.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.incomplete.is_empty() && self.missing.is_empty() && self.save == RescuedSave::Last
    }

    /// How many games of that save are not in the new database.
    #[must_use]
    pub fn missing_games(&self) -> u64 {
        let counts = self.missing.iter().map(|missing| {
            let (first, last) = (missing.numbers.start(), missing.numbers.end());
            last - first + 1
        });
        counts.sum()
    }
}

/// A rescued game without what could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncompleteGame {
    /// The number that the game had in the damaged database.
    pub number: u64,
    /// Its number in the new one.
    pub new_number: u64,
    /// What it lacks. A single damaged block can take the same from every game, so they share this.
    pub lacks: Arc<Lacks>,
}

/// What a game lacks. Its moves and its result are always there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Lacks {
    /// The names of the tags whose values could not be read.
    pub tags: Vec<String>,
    /// How many more tags it lacks because even their names could not be read.
    pub unnamed_tags: u64,
    /// Whether all its comments, symbols and variations are missing.
    pub annotations: bool,
}

/// Games whose moves could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingGames {
    /// The numbers that the games had in the damaged database.
    pub numbers: RangeInclusive<u64>,
    /// The tags that can still be read, so that the player can look for the game elsewhere. Only an
    /// entry for a single game has them.
    pub known_tags: Vec<Tag>,
}

/// Which save the rescued games are from. Times are milliseconds since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RescuedSave {
    /// The last one, as the file names it.
    Last,
    /// The one at the end of the file. The start of the file is damaged and no longer says that
    /// this save was finished.
    AtTheEnd {
        /// When it was saved.
        saved: u64,
    },
    /// An earlier one. A game that was added later is missing and in none of the lists, and a game
    /// that was replaced later is as it was before.
    Earlier {
        /// When it was saved.
        saved: u64,
    },
}

/// Writes every game that can still be read in a damaged database into a new one, and says which
/// games are missing or not complete. The damaged file stays as it is.
///
/// Nothing else gives out a part of a database: an export or a backup of a damaged one is refused.
/// The new database has an ID of its own, because its games can have other numbers. If no game can
/// be read, there is no new database. The owner must call [`PendingWrite::finish`] afterwards.
pub fn rescue_games(damaged: &Path, target: &Path, task: &PendingWrite) -> io::Result<Rescue> {
    let (database, save) = last_readable(File::open(damaged)?).map_err(io::Error::other)?;
    let mut output = DatabaseWriter::create_for_task(target, task)?;
    let mut games = Games::of(&database)?;
    let mut rescue = Rescue {
        games: 0,
        incomplete: Vec::new(),
        missing: Vec::new(),
        save,
    };
    let mut known = HashSet::new();
    for index in 0..database.game_count() {
        task.check()?;
        let number = index + 1;
        let (game, lacks) = match games.read(index)? {
            Ok(found) => found,
            Err(tags) => {
                rescue.miss(number, tags);
                continue;
            }
        };
        output.push(&game)?;
        rescue.games += 1;
        if lacks != Lacks::default() {
            let lacks = known.get(&lacks).cloned().unwrap_or_else(|| {
                let lacks = Arc::new(lacks);
                known.insert(Arc::clone(&lacks));
                lacks
            });
            rescue.incomplete.push(IncompleteGame {
                number,
                new_number: rescue.games,
                lacks,
            });
        }
    }
    if rescue.games == 0 && !rescue.missing.is_empty() {
        return Err(io::Error::other(OpenError::Damaged));
    }
    output.finish_for_task(task, || ())?;
    Ok(rescue)
}

impl Rescue {
    fn miss(&mut self, number: u64, known_tags: Vec<Tag>) {
        if let Some(last) = self.missing.last_mut()
            && known_tags.is_empty()
            && last.known_tags.is_empty()
            && last.numbers.end() + 1 == number
        {
            last.numbers = *last.numbers.start()..=number;
        } else {
            let numbers = number..=number;
            self.missing.push(MissingGames {
                numbers,
                known_tags,
            });
        }
    }
}

/// Opens the last save that can be read.
fn last_readable(file: File) -> Result<(Database, RescuedSave), OpenError> {
    let source = Arc::new(Source::new(file));
    let named = Place::newest(&source, VERSION);
    if let Ok(place) = named
        && let Ok(state) = State::of_rescue(&source, place)
    {
        return Ok((open(source, place, state)?, RescuedSave::Last));
    }
    let size = source.file.metadata()?.len();
    let end = match named {
        // The header is right, so this save is lost and only those before it are left.
        Ok(place) if place.is_confirmed(&source) => place.offset,
        // What another version has written can mean something else.
        Err(error @ OpenError::Version { .. }) => return Err(error),
        Err(error @ OpenError::NotDatabase) if !has_version(&source) => return Err(error),
        _ => size,
    };
    let (place, state) = Place::last_before(&source, end).ok_or(OpenError::Damaged)?;
    let saved = state.saved;
    let database = open(source, place, state)?;
    let save = if database.end()? == size {
        RescuedSave::AtTheEnd { saved }
    } else {
        RescuedSave::Earlier { saved }
    };
    Ok((database, save))
}

/// Opens this state, without its index if the drive cannot read that.
fn open(source: Arc<Source>, place: Place, mut state: State) -> Result<Database, OpenError> {
    Database::with_state(Arc::clone(&source), place, state.clone()).or_else(|_| {
        state.indexes.clear();
        Database::with_state(source, place, state)
    })
}

/// Whether the header names the current version, whatever stands before that.
fn has_version(source: &Source) -> bool {
    let mut version = [0; 4];
    let read = source.read(&mut version, MAGIC.len() as u64);
    read.is_ok() && u32::from_le_bytes(version) == VERSION
}

/// The fields of a game in Games.
struct Row {
    header: Header,
    start: ChessPosition,
    /// The number of the name and that of the value for each tag.
    tags: Vec<(u64, u64)>,
}

/// Reads the games one after the other, also behind a damaged block.
struct Games<'a> {
    database: &'a Database,
    texts: Texts,
    rows: PartReader<'a>,
    moves: PartReader<'a>,
    annotations: PartReader<'a>,
    /// Where the next game lies in Games, Moves and Annotations, as far as this is certain.
    next: [Option<u64>; 3],
}

impl<'a> Games<'a> {
    fn of(database: &'a Database) -> io::Result<Self> {
        Ok(Self {
            database,
            texts: Texts::of(database)?,
            rows: database.reader(GAMES, 0)?,
            moves: database.reader(MOVES, 0)?,
            annotations: database.reader(ANNOTATIONS, 0)?,
            next: [None; 3],
        })
    }

    /// Reads the game with this number, counting from zero, or else the tags that are still known.
    /// The numbers have to follow each other.
    fn read(&mut self, number: u64) -> io::Result<Result<(Game, Lacks), Vec<Tag>>> {
        self.find(number)?;
        let [row, moves, annotations] = std::mem::take(&mut self.next);
        let Some(row) = row.and_then(|place| self.read_row(place).ok()) else {
            return Ok(Err(Vec::new()));
        };
        let annotated = row.header.annotated();
        self.next = [
            Some(self.rows.position),
            moves.and_then(|place| place.checked_add(row.header.moves)),
            annotations.and_then(|place| {
                if !annotated {
                    return Some(place);
                }
                self.annotations.seek(place).ok()?;
                skip_annotations(&mut self.annotations).ok()?;
                Some(self.annotations.position)
            }),
        ];
        let (tags, mut lacks) = self.texts.tags(&row.tags);
        // Their end is known only if all of them could be read.
        let annotations = annotations.filter(|_| annotated && self.next[ANNOTATIONS].is_some());
        lacks.annotations = annotated && annotations.is_none();
        let builder = GameBuilder::new(tags.clone(), row.start);
        let game = (|| {
            self.moves.seek(moves.ok_or_else(damaged)?)?;
            let annotations = match annotations {
                Some(place) => {
                    self.annotations.seek(place)?;
                    Some(&mut self.annotations)
                }
                None => None,
            };
            row.header.read_game(builder, &mut self.moves, annotations)
        })();
        Ok(game.map(|game| (game, lacks)).map_err(|_| tags))
    }

    /// Finds the next game if the file names its place. It may not contradict the games before it.
    fn find(&mut self, number: u64) -> io::Result<()> {
        let segments = &self.database.state.segments;
        let own =
            segments.partition_point(|stored| stored.games_before + stored.segment.games <= number);
        if let Some(stored) = segments.get(own)
            && stored.games_before == number
        {
            for (next, start) in self.next.iter_mut().zip(stored.before) {
                if next.replace(start).is_some_and(|place| place != start) {
                    return Err(damaged());
                }
            }
        } else if self.next.contains(&None)
            && let Some(index) = &self.database.index
            && let Ok((first, place)) = index.near(number)
            && first == number
        {
            self.next = [place.games, place.move_index, place.annotations].map(Some);
        }
        Ok(())
    }

    fn read_row(&mut self, place: u64) -> io::Result<Row> {
        let rows = &mut self.rows;
        rows.seek(place)?;
        let header = Header::read(rows)?;
        let start = header.start(rows)?;
        let mut tags = Vec::new();
        for _ in 0..read_number(rows)? {
            tags.push((read_number(rows)?, read_number(rows)?));
        }
        Ok(Row {
            header,
            start,
            tags,
        })
    }
}

/// The tag names and values whose numbers are certain.
struct Texts {
    /// The names before the first one that cannot be read. Nothing tells the numbers of the others.
    names: Vec<Box<str>>,
    /// The values before the first one that cannot be read, and then the others by their numbers.
    values: Vec<Box<str>>,
    later: HashMap<u64, Box<str>>,
}

impl Texts {
    fn of(database: &Database) -> io::Result<Self> {
        let (names, _) = read_texts(database.reader(NAMES, 0)?);
        let (values, end) = read_texts(database.reader(VALUES, 0)?);
        let known = values.len() as u64;
        let all = database.state.values;
        if known > all || end.is_ok() && known < all {
            return Err(damaged());
        }
        let mut later = HashMap::new();
        // The number of all values is known, so those at the end can be counted from there.
        let mut last = all;
        for stored in database.state.segments.iter().rev() {
            if last == known {
                break;
            }
            let (segment, start) = (slice::from_ref(stored), stored.before[VALUES]);
            let part = PartReader::new(&database.source, segment, VALUES, start)?;
            let (texts, end) = read_texts(part);
            let first = last.checked_sub(texts.len() as u64);
            let Some(first) = first.filter(|first| end.is_ok() && *first >= known) else {
                break;
            };
            later.extend((first..).zip(texts));
            last = first;
        }
        if let Some(index) = &database.index {
            let mut part = database.reader(VALUES, 0)?;
            let end = last.min(index.covered.values);
            let mut next = known;
            while next < end {
                // An error leaves out the group that holds the next value.
                let read = index.visit_values(&mut part, next..end, |number, text| {
                    let text = str::from_utf8(text).map_err(|_| damaged())?;
                    later.insert(number, text.into());
                    next = number + 1;
                    Ok(())
                });
                if read.is_err() {
                    next += 1;
                }
            }
        }
        Ok(Self {
            names,
            values,
            later,
        })
    }

    fn value(&self, number: u64) -> Option<&str> {
        let index = usize::try_from(number).ok()?;
        let value = self.values.get(index).or_else(|| self.later.get(&number))?;
        Some(value)
    }

    /// The tags with these numbers that can be read, and what is missing.
    fn tags(&self, numbers: &[(u64, u64)]) -> (Vec<Tag>, Lacks) {
        let mut tags = Vec::with_capacity(numbers.len());
        let mut lacks = Lacks::default();
        for &(name, value) in numbers {
            let name = usize::try_from(name)
                .ok()
                .and_then(|name| self.names.get(name));
            match (name, self.value(value)) {
                (Some(name), Some(value)) => tags.push(Tag {
                    name: name.to_string(),
                    value: value.to_owned(),
                }),
                (Some(name), None) => lacks.tags.push(name.to_string()),
                (None, _) => lacks.unnamed_tags += 1,
            }
        }
        (tags, lacks)
    }
}

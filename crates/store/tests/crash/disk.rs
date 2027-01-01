//! What a disk can hold after a crash.
//!
//! The model promises less than ext4, XFS, Btrfs, APFS and NTFS do:
//!
//! - Bytes are safe only once their file was synced. Before that, each piece of 512 bytes may be
//!   there or not, in any order. A missing piece behind the old end of a file holds zeros or
//!   anything else, and the file may be longer than what arrived.
//! - A piece may even be torn at any byte. Real disks write a piece whole or not at all.
//! - A name is safe only once a folder that it was created, replaced or removed in was synced.
//!   Syncing the file is not enough. A rename, a link or an exchange happens whole or not at all.
//! - After a failed sync nothing that waited for it counts as safe, also not after a later one.
//!
//! Names arrive in the order of the calls, as in a journal. [`Order::Weaker`] drops that too, and
//! then only changes of the same name or the same file keep their order.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use crate::Random;

/// A file or a folder, whatever its name.
pub type Id = usize;
/// Which file or folder each name of each folder stands for.
pub type Names = BTreeMap<(Id, String), Id>;
pub const ROOT: Id = 0;
/// A disk writes this many bytes together.
const PIECE: usize = 512;
/// A write of at most this many bytes is torn at each of them.
const SHORT: usize = 64;

#[derive(Clone)]
enum Change {
    Bytes(usize, Vec<u8>),
    Length(usize),
}

#[derive(Default)]
pub struct File {
    pub folder: bool,
    /// What programs read.
    pub live: Vec<u8>,
    /// What survives every crash.
    synced: Vec<u8>,
    /// What came since. The flag says that a sync of it failed.
    waiting: Vec<(Change, bool)>,
    /// How often it has changed.
    version: usize,
}

impl File {
    /// The version of a file whose bytes all survive a crash.
    pub fn settled(&self) -> Option<usize> {
        self.waiting.is_empty().then_some(self.version)
    }

    fn change(&mut self, change: Change) {
        change.apply(&mut self.live, 0);
        self.waiting.push((change, false));
        self.version += 1;
    }
}

/// One call that changes names.
struct Move {
    names: Vec<((Id, String), Option<Id>)>,
    files: Vec<Id>,
    safe: bool,
}

impl Move {
    /// Whether this one can be on a disk only together with an `earlier` one.
    fn follows(&self, earlier: &Self) -> bool {
        self.files.iter().any(|file| earlier.files.contains(file))
            || (self.names.iter()).any(|(name, _)| earlier.names.iter().any(|(old, _)| old == name))
    }
}

/// How names reach the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Order {
    /// As in the journal of a usual file system.
    Journal,
    /// In any order.
    Weaker,
}

/// How thoroughly the states are tried.
#[derive(Clone, Copy)]
pub struct Effort {
    /// Of so many pieces each is dropped, kept alone and torn. Of more only a random choice.
    pub pieces: usize,
    /// Random mixtures for each crash.
    pub mixtures: usize,
}

/// Which of the waiting bytes of a file arrived.
#[derive(Clone)]
pub struct Arrived {
    pieces: Vec<bool>,
    /// A piece of which only the bytes before this one arrived, or only those from there on.
    torn: Option<(usize, usize, bool)>,
    /// The file has its full length, and this stands where nothing arrived.
    filled: Option<u8>,
}

pub struct Disk {
    pub files: Vec<File>,
    pub names: Names,
    first: Names,
    moves: Vec<Move>,
}

impl Disk {
    /// A disk on which everything is safe, given the path and the bytes of each file. A path
    /// without bytes is a folder and comes before what it holds.
    pub fn new(tree: &BTreeMap<String, Option<Vec<u8>>>) -> Result<Self, String> {
        let root = File {
            folder: true,
            ..File::default()
        };
        let mut disk = Self {
            files: vec![root],
            names: Names::new(),
            first: Names::new(),
            moves: Vec::new(),
        };
        for (path, bytes) in tree {
            let file = disk.create(path, bytes.is_none())?;
            disk.files[file].live = bytes.clone().unwrap_or_default();
        }
        disk.settle();
        Ok(disk)
    }

    /// From here on everything is safe that was done before.
    pub fn settle(&mut self) {
        for file in &mut self.files {
            file.synced.clone_from(&file.live);
            file.waiting.clear();
        }
        self.first.clone_from(&self.names);
        self.moves.clear();
    }

    fn place(&self, path: &str) -> Result<(Id, String), String> {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let folder = self.find(folder).ok_or_else(|| format!("no {folder}"))?;
        Ok((folder, name.to_owned()))
    }

    pub fn find(&self, path: &str) -> Option<Id> {
        find(&self.names, path)
    }

    fn apply(&mut self, names: Vec<((Id, String), Option<Id>)>) {
        let old = names
            .iter()
            .filter_map(|(name, _)| self.names.get(name).copied());
        let files: BTreeSet<_> = old
            .chain(names.iter().filter_map(|(_, file)| *file))
            .collect();
        for (name, file) in &names {
            set(&mut self.names, name, *file);
        }
        self.moves.push(Move {
            names,
            files: files.into_iter().collect(),
            safe: false,
        });
    }

    pub fn create(&mut self, path: &str, folder: bool) -> Result<Id, String> {
        let place = self.place(path)?;
        self.files.push(File {
            folder,
            ..File::default()
        });
        let file = self.files.len() - 1;
        self.apply(vec![(place, Some(file))]);
        Ok(file)
    }

    pub fn link(&mut self, from: &str, to: &str) -> Result<(), String> {
        let file = self.find(from).ok_or("a link to no file")?;
        self.apply(vec![(self.place(to)?, Some(file))]);
        Ok(())
    }

    pub fn rename(&mut self, from: &str, to: &str, exchange: bool) -> Result<(), String> {
        let file = self.find(from).ok_or("a rename of no file")?;
        let other = self.find(to).filter(|_| exchange);
        self.apply(vec![
            (self.place(from)?, other),
            (self.place(to)?, Some(file)),
        ]);
        Ok(())
    }

    pub fn remove(&mut self, path: &str) -> Result<(), String> {
        self.apply(vec![(self.place(path)?, None)]);
        Ok(())
    }

    pub fn write(&mut self, file: Id, start: usize, bytes: &[u8]) {
        self.files[file].change(Change::Bytes(start, bytes.to_vec()));
    }

    pub fn set_length(&mut self, file: Id, length: usize) {
        if self.files[file].live.len() != length {
            self.files[file].change(Change::Length(length));
        }
    }

    /// The system has said that the file or folder is on the disk now.
    pub fn sync(&mut self, id: Id) {
        if self.files[id].folder {
            for place in 0..self.moves.len() {
                let is_here = |((folder, _), _): &((Id, String), _)| *folder == id;
                if self.moves[place].names.iter().any(is_here) {
                    self.make_safe(place);
                }
            }
            return;
        }
        let file = &mut self.files[id];
        let changes = std::mem::take(&mut file.waiting);
        let mut written: Vec<Range<usize>> = Vec::new();
        for (change, lost) in changes.into_iter().rev() {
            // Of what an earlier failed sync left open, only what was written again is certain.
            if lost {
                if !matches!(&change, Change::Bytes(start, bytes)
                    if written.iter().any(|own| own.start < start + bytes.len() && *start < own.end))
                {
                    file.waiting.insert(0, (change, true));
                }
            } else {
                if let Change::Bytes(start, bytes) = &change {
                    written.push(*start..start + bytes.len());
                }
                file.waiting.push((change, false));
            }
        }
        // The safe ones were collected from the last to the first, behind the lost ones.
        let lost = file.waiting.iter().take_while(|(_, lost)| *lost).count();
        for (change, _) in file.waiting.split_off(lost).iter().rev() {
            change.apply(&mut file.synced, 0);
        }
    }

    /// The system has said that it could not write the file. What waited may never arrive.
    pub fn fail_sync(&mut self, id: Id) {
        for (_, lost) in &mut self.files[id].waiting {
            *lost = true;
        }
    }

    fn make_safe(&mut self, place: usize) {
        if !self.moves[place].safe {
            self.moves[place].safe = true;
            for earlier in 0..place {
                if self.moves[place].follows(&self.moves[earlier]) {
                    self.make_safe(earlier);
                }
            }
        }
    }

    /// Numbers that change with each call that matters for these files or for any name.
    pub fn progress(&self, paths: &BTreeSet<&str>) -> Vec<usize> {
        let safe = self.moves.iter().filter(|step| step.safe).count();
        let files = paths.iter().filter_map(|path| self.find(path));
        let waiting = files.flat_map(|file| {
            let waiting = &self.files[file].waiting;
            let lost = waiting.iter().filter(|(_, lost)| *lost).count();
            [file, waiting.len(), lost]
        });
        [self.moves.len(), safe]
            .into_iter()
            .chain(waiting)
            .collect()
    }

    /// The names that a crash at this moment can leave.
    pub fn crashes(&self, effort: Effort, random: &mut Random) -> Vec<(Names, Order)> {
        let open: Vec<_> = (0..self.moves.len())
            .filter(|place| !self.moves[*place].safe)
            .collect();
        let mut kept = Vec::new();
        // A journal that has a change has all earlier ones too.
        let last = self.moves.iter().rposition(|step| step.safe);
        let first = open.partition_point(|place| Some(*place) < last);
        for count in first..=open.len() {
            kept.push((open[..count].to_vec(), Order::Journal));
        }
        if open.len() <= 6 {
            for choice in 0..1_usize << open.len() {
                let chosen = (0..open.len()).filter(|bit| choice >> bit & 1 == 1);
                kept.push((chosen.map(|bit| open[bit]).collect(), Order::Weaker));
            }
        } else {
            for place in &open {
                kept.push((vec![*place], Order::Weaker));
                let others = open.iter().filter(|other| *other != place);
                kept.push((others.copied().collect(), Order::Weaker));
            }
            for _ in 0..effort.mixtures {
                let chosen = open.iter().filter(|_| random.below(2) == 0);
                kept.push((chosen.copied().collect(), Order::Weaker));
            }
        }
        let mut found = BTreeMap::new();
        for (mut kept, order) in kept {
            // What a change follows is there as well, and what follows a missing one is not.
            kept.retain({
                let all = kept.clone();
                move |place| self.has_causes(*place, &all)
            });
            let mut names = self.first.clone();
            for (place, step) in self.moves.iter().enumerate() {
                if step.safe || kept.contains(&place) {
                    for (name, file) in &step.names {
                        set(&mut names, name, *file);
                    }
                }
            }
            let order = found.get(&names).map_or(order, |old| order.min(*old));
            found.insert(names, order);
        }
        found.into_iter().collect()
    }

    fn has_causes(&self, place: usize, kept: &[usize]) -> bool {
        (0..place)
            .filter(|earlier| self.moves[place].follows(&self.moves[*earlier]))
            .all(|earlier| {
                self.moves[earlier].safe
                    || kept.contains(&earlier) && self.has_causes(earlier, kept)
            })
    }

    /// The waiting bytes of a file in the pieces that arrive together.
    fn pieces(&self, file: Id) -> Vec<(usize, Range<usize>)> {
        let mut pieces = Vec::new();
        for (number, (change, _)) in self.files[file].waiting.iter().enumerate() {
            match change {
                Change::Length(_) => pieces.push((number, 0..0)),
                Change::Bytes(start, bytes) => {
                    let mut from = 0;
                    while from < bytes.len() {
                        let to = bytes.len().min(from + PIECE - (start + from) % PIECE);
                        pieces.push((number, from..to));
                        from = to;
                    }
                }
            }
        }
        pieces
    }

    /// What of a file a crash at this moment can leave.
    pub fn arrivals(&self, file: Id, effort: Effort, random: &mut Random) -> Vec<Arrived> {
        let pieces = self.pieces(file);
        let count = pieces.len();
        let whole = |pieces: Vec<bool>, filled| Arrived {
            pieces,
            torn: None,
            filled,
        };
        let mut found = vec![whole(vec![true; count], None)];
        if count == 0 {
            return found;
        }
        found.push(whole(vec![false; count], None));
        found.push(whole(vec![false; count], Some(0)));
        // Whole writes first, then their pieces.
        let writes = self.files[file].waiting.len();
        let chosen: Vec<_> = (0..writes)
            .map(|write| pieces.partition_point(|(number, _)| *number < write))
            .zip((1..=writes).map(|write| pieces.partition_point(|(number, _)| *number < write)))
            .map(|(start, end)| start..end)
            .collect();
        let mut groups = pick(chosen, effort.pieces, random);
        let single: Vec<_> = (0..count).map(|piece| piece..piece + 1).collect();
        groups.extend(pick(single, effort.pieces, random));
        for group in groups {
            let filled = [None, Some(0), Some(0xa5)][random.below(3)];
            let all = 0..count;
            found.push(whole(
                all.clone().map(|piece| piece < group.start).collect(),
                filled,
            ));
            found.push(whole(
                all.clone().map(|piece| group.contains(&piece)).collect(),
                filled,
            ));
            found.push(whole(
                all.map(|piece| !group.contains(&piece)).collect(),
                filled,
            ));
        }
        for _ in 0..effort.mixtures {
            let share = 1 + random.below(9);
            let kept = (0..count).map(|_| random.below(10) < share).collect();
            let mut mixture = whole(kept, [None, Some(0), Some(0xa5)][random.below(3)]);
            let piece = random.below(count);
            let length = pieces[piece].1.len();
            if length > 1 && random.below(2) == 0 {
                mixture.torn = Some((piece, 1 + random.below(length - 1), random.below(2) == 0));
            }
            found.push(mixture);
        }
        let place =
            |(number, range): &(usize, Range<usize>)| match self.files[file].waiting[*number] {
                (Change::Bytes(start, _), _) => start + range.start..start + range.end,
                (Change::Length(_), _) => 0..0,
            };
        for (piece, (_, bytes)) in pieces.iter().enumerate() {
            if bytes.len() > SHORT {
                continue;
            }
            // The disk may never have had what this write has written over.
            let here = place(&pieces[piece]);
            let is_over = |other: &(usize, Range<usize>)| {
                let other = place(other);
                other.start < here.end && here.start < other.end
            };
            let last = (pieces.iter().enumerate())
                .map(|(number, other)| number >= piece || !is_over(other))
                .collect();
            let mut others = vec![vec![true; count], last];
            others.dedup();
            for others in others {
                for split in 1..bytes.len() {
                    for first in [true, false] {
                        let mut torn = whole(others.clone(), None);
                        torn.torn = Some((piece, split, first));
                        found.push(torn);
                    }
                }
            }
        }
        found
    }

    /// The bytes of a file after such a crash.
    pub fn bytes(&self, file: Id, arrived: &Arrived) -> Vec<u8> {
        let now = &self.files[file];
        let mut bytes = now.synced.clone();
        let gap = arrived.filled.unwrap_or_default();
        for (piece, (number, range)) in self.pieces(file).into_iter().enumerate() {
            let range = match arrived.torn {
                Some((torn, split, true)) if torn == piece => range.start..range.start + split,
                Some((torn, split, false)) if torn == piece => range.start + split..range.end,
                _ if arrived.pieces[piece] => range,
                _ => continue,
            };
            match &now.waiting[number].0 {
                Change::Bytes(start, new) => {
                    Change::Bytes(start + range.start, new[range].to_vec()).apply(&mut bytes, gap);
                }
                length @ Change::Length(_) => length.apply(&mut bytes, gap),
            }
        }
        if arrived.filled.is_some() && bytes.len() < now.live.len() {
            bytes.resize(now.live.len(), gap);
        }
        bytes
    }

    /// In words, for the report of a fault.
    pub fn describe(&self, file: Id, arrived: &Arrived) -> String {
        let pieces = self.pieces(file);
        let there = arrived.pieces.iter().filter(|there| **there).count();
        let text = format!("{there} of {} waiting pieces arrived", pieces.len());
        if let Some((piece, split, head)) = arrived.torn {
            let (number, range) = &pieces[piece];
            let start = match &self.files[file].waiting[*number].0 {
                Change::Bytes(start, _) => start + range.start,
                Change::Length(length) => *length,
            };
            let (side, count) = if head {
                ("first", split)
            } else {
                ("last", range.len() - split)
            };
            return format!("{text}, of the one at byte {start} only the {side} {count} bytes");
        }
        text
    }
}

impl Change {
    fn apply(&self, file: &mut Vec<u8>, gap: u8) {
        match self {
            Self::Bytes(start, bytes) => {
                let end = start + bytes.len();
                if file.len() < end {
                    file.resize(end, gap);
                }
                file[*start..end].copy_from_slice(bytes);
            }
            Self::Length(length) => file.resize(*length, gap),
        }
    }
}

fn set(names: &mut Names, name: &(Id, String), file: Option<Id>) {
    if let Some(file) = file {
        names.insert(name.clone(), file);
    } else {
        names.remove(name);
    }
}

/// The file with this path under these names.
pub fn find(names: &Names, path: &str) -> Option<Id> {
    path.split('/')
        .filter(|name| !name.is_empty())
        .try_fold(ROOT, |folder, name| {
            names.get(&(folder, name.to_owned())).copied()
        })
}

/// All of them if they are few, or so many at random.
fn pick<T>(mut all: Vec<T>, most: usize, random: &mut Random) -> Vec<T> {
    while all.len() > most {
        all.swap_remove(random.below(all.len()));
    }
    all
}

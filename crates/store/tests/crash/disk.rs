//! What a disk can hold after a crash.
//!
//! The model promises less than ext4, XFS, Btrfs, APFS and NTFS do:
//!
//! - Bytes are safe only once their file was synced. Before that, each piece of 512 bytes may be
//!   there or not, in any order. The length of a file is a piece of its own, so the file can be
//!   longer than what arrived. What is missing there holds zeros or something else.
//! - A piece may even be torn at any byte. Real disks write a piece whole or not at all.
//! - A name is safe only once a folder that it was created, replaced or removed in was synced.
//!   Syncing the file is not enough. A rename, a link or an exchange happens whole or not at all.
//! - After a failed sync nothing that waited for it counts as safe, also not after a later one. Only
//!   what is written again after it can be safe, and the rest may be there or not for ever.
//!
//! Names arrive in the order of the calls, as in a journal. [`Order::Weaker`] drops that too, and
//! then only changes of the same name keep their order.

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
/// What can stand where a file is longer than what arrived.
const GAPS: [u8; 2] = [0, 0xa5];

#[derive(Clone)]
enum Change {
    Bytes(usize, Vec<u8>),
    /// Also follows the bytes that make a file longer.
    Length(usize),
}

/// What a crash does to a change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// No sync has ended since.
    Open,
    /// A sync of it has failed. It can be there or not, whatever is synced later.
    Lost,
    Safe,
}

#[derive(Default)]
pub struct File {
    pub folder: bool,
    /// What programs read.
    pub live: Vec<u8>,
    /// What survives every crash.
    synced: Vec<u8>,
    /// What came since. Safe changes are here only behind a lost one.
    waiting: Vec<(Change, Fate)>,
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
        self.waiting.push((change, Fate::Open));
        self.version += 1;
    }
}

/// One call that changes names.
struct Move {
    names: Vec<((Id, String), Option<Id>)>,
    fate: Fate,
}

impl Move {
    fn is_in(&self, folder: Id) -> bool {
        self.names.iter().any(|((own, _), _)| *own == folder)
    }

    /// Whether this one can be on a disk only together with an `earlier` one.
    fn follows(&self, earlier: &Self) -> bool {
        let is_earlier = |name| earlier.names.iter().any(|(old, _)| old == name);
        self.names.iter().any(|(name, _)| is_earlier(name))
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
    /// What stands where the file is longer than what arrived.
    gap: u8,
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
        for (name, file) in &names {
            set(&mut self.names, name, *file);
        }
        self.moves.push(Move {
            names,
            fate: Fate::Open,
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
        let length = self.files[file].live.len();
        let end = start + bytes.len();
        self.files[file].change(Change::Bytes(start, bytes.to_vec()));
        if end > length {
            self.files[file].change(Change::Length(end));
        }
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
                if self.moves[place].fate == Fate::Open && self.moves[place].is_in(id) {
                    self.make_safe(place);
                }
            }
            return;
        }
        let file = &mut self.files[id];
        // From the last change to the first. Of what was lost only that stays which no later and
        // safe change has written over or cut off.
        let mut over: Vec<Range<usize>> = Vec::new();
        let mut waiting = Vec::new();
        for (change, fate) in std::mem::take(&mut file.waiting).into_iter().rev() {
            let range = change.range();
            if fate != Fate::Lost {
                over.push(range);
                waiting.push((change, Fate::Safe));
                continue;
            }
            let mut left = vec![range];
            for over in &over {
                let parts = left.into_iter().flat_map(|part| {
                    let end = part.end.min(over.start);
                    [part.start.max(over.end)..part.end, part.start..end]
                });
                left = parts.filter(|part| !part.is_empty()).collect();
            }
            match change {
                Change::Length(_) if left.is_empty() => {}
                Change::Length(_) => waiting.push((change, fate)),
                Change::Bytes(start, bytes) => waiting.extend(left.into_iter().map(|part| {
                    let bytes = bytes[part.start - start..part.end - start].to_vec();
                    (Change::Bytes(part.start, bytes), fate)
                })),
            }
        }
        waiting.reverse();
        let sure = waiting.iter().take_while(|(_, fate)| *fate == Fate::Safe);
        for (change, _) in waiting.drain(..sure.count()) {
            change.apply(&mut file.synced, 0);
        }
        file.waiting = waiting;
    }

    /// The system has said that it could not write the file or folder. What waited may never
    /// arrive.
    pub fn fail_sync(&mut self, id: Id) {
        let names = (self.moves.iter_mut()).filter(|step| step.is_in(id));
        let names = names.map(|step| &mut step.fate);
        let bytes = self.files[id].waiting.iter_mut().map(|(_, fate)| fate);
        for fate in names.chain(bytes).filter(|fate| **fate == Fate::Open) {
            *fate = Fate::Lost;
        }
    }

    fn make_safe(&mut self, place: usize) {
        if self.moves[place].fate != Fate::Safe {
            self.moves[place].fate = Fate::Safe;
            for earlier in 0..place {
                if self.moves[place].follows(&self.moves[earlier]) {
                    self.make_safe(earlier);
                }
            }
        }
    }

    /// Numbers that change with each call that matters for these files or for any name.
    pub fn progress(&self, paths: &BTreeSet<&str>) -> Vec<usize> {
        let count = |fates: &mut dyn Iterator<Item = Fate>| {
            let mut counts = [0; 3];
            fates.for_each(|fate| counts[fate as usize] += 1);
            counts
        };
        let names = count(&mut self.moves.iter().map(|step| step.fate));
        let files = paths.iter().filter_map(|path| self.find(path));
        let waiting = files.flat_map(|file| {
            let waiting = &self.files[file].waiting;
            let [open, lost, safe] = count(&mut waiting.iter().map(|(_, fate)| *fate));
            [file, open, lost, safe]
        });
        names.into_iter().chain(waiting).collect()
    }

    /// The names that a crash at this moment can leave.
    pub fn crashes(&self, effort: Effort, random: &mut Random) -> Vec<(Names, Order)> {
        let open: Vec<_> = (0..self.moves.len())
            .filter(|place| self.moves[*place].fate != Fate::Safe)
            .collect();
        let mut kept = Vec::new();
        // A journal that has a change has all earlier ones too.
        let last = self.moves.iter().rposition(|step| step.fate == Fate::Safe);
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
                if step.fate == Fate::Safe || kept.contains(&place) {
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
                self.moves[earlier].fate == Fate::Safe
                    || kept.contains(&earlier) && self.has_causes(earlier, kept)
            })
    }

    /// The waiting changes of a file in the pieces that arrive together.
    fn pieces(&self, file: Id) -> Vec<(usize, Range<usize>)> {
        let mut pieces = Vec::new();
        for (number, (change, fate)) in self.files[file].waiting.iter().enumerate() {
            match change {
                _ if *fate == Fate::Safe => {}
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
        let whole = |pieces: Vec<bool>, gap| Arrived {
            pieces,
            torn: None,
            gap,
        };
        let mut found = vec![whole(vec![true; count], 0)];
        if count == 0 {
            return found;
        }
        found.push(whole(vec![false; count], 0));
        let lengths: Vec<_> = pieces.iter().map(|(_, bytes)| bytes.is_empty()).collect();
        found.extend(GAPS.map(|gap| whole(lengths.clone(), gap)));
        // What an earlier sync has lost, without what came since, and the other way round.
        let fate = |(change, _): &(usize, _)| self.files[file].waiting[*change].1;
        let fates: Vec<_> = pieces.iter().map(fate).collect();
        if fates.contains(&Fate::Lost) && fates.contains(&Fate::Open) {
            for arrived in [Fate::Lost, Fate::Open] {
                found.push(whole(
                    fates.iter().map(|fate| *fate == arrived).collect(),
                    0,
                ));
            }
        }
        // Whole changes first, and two in a row, because a write and the new length of the file
        // belong together. Then their pieces.
        let start = |change| pieces.partition_point(|(number, _)| *number < change);
        let chosen = (0..self.files[file].waiting.len())
            .flat_map(|change| [1, 2].map(|changes| start(change)..start(change + changes)));
        let chosen: BTreeSet<_> = (chosen.filter(|group| !group.is_empty()))
            .map(|group| (group.start, group.end))
            .collect();
        let chosen = chosen.into_iter().map(|(start, end)| start..end).collect();
        let mut groups = pick(chosen, effort.pieces, random);
        let single: Vec<_> = (0..count).map(|piece| piece..piece + 1).collect();
        groups.extend(pick(single, effort.pieces, random));
        for group in groups {
            let gap = GAPS[random.below(2)];
            let all = 0..count;
            found.push(whole(
                all.clone().map(|piece| piece < group.start).collect(),
                gap,
            ));
            found.push(whole(
                all.clone().map(|piece| group.contains(&piece)).collect(),
                gap,
            ));
            found.push(whole(
                all.map(|piece| !group.contains(&piece)).collect(),
                gap,
            ));
        }
        for _ in 0..effort.mixtures {
            let share = 1 + random.below(9);
            let kept = (0..count).map(|_| random.below(10) < share).collect();
            let mut mixture = whole(kept, GAPS[random.below(2)]);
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
        for (piece, (change, bytes)) in pieces.iter().enumerate() {
            if bytes.len() > SHORT {
                continue;
            }
            // The disk may never have had what this write has written over, and the file may end
            // where this write is torn.
            let here = place(&pieces[piece]);
            let is_over = |other: &(usize, Range<usize>)| {
                let other = place(other);
                other.start < here.end && here.start < other.end
            };
            let last = (pieces.iter().enumerate())
                .map(|(number, other)| number >= piece || !is_over(other))
                .collect();
            let shorter = (pieces.iter())
                .map(|(number, bytes)| *number != change + 1 || !bytes.is_empty())
                .collect();
            let mut others = vec![vec![true; count], last, shorter];
            others.sort_unstable();
            others.dedup();
            for others in others {
                for split in 1..bytes.len() {
                    for first in [true, false] {
                        let mut torn = whole(others.clone(), 0);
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
        let mut pieces = self.pieces(file).into_iter().enumerate().peekable();
        for (number, (change, fate)) in now.waiting.iter().enumerate() {
            if *fate == Fate::Safe {
                change.apply(&mut bytes, arrived.gap);
            }
            while let Some((piece, (_, range))) = pieces.next_if(|(_, (own, _))| *own == number) {
                let range = match arrived.torn {
                    Some((torn, split, true)) if torn == piece => range.start..range.start + split,
                    Some((torn, split, false)) if torn == piece => range.start + split..range.end,
                    _ if arrived.pieces[piece] => range,
                    _ => continue,
                };
                match change {
                    Change::Bytes(start, new) => {
                        Change::Bytes(start + range.start, new[range].to_vec())
                            .apply(&mut bytes, arrived.gap);
                    }
                    Change::Length(_) => change.apply(&mut bytes, arrived.gap),
                }
            }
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
    /// The places where nothing earlier can be seen after this change.
    fn range(&self) -> Range<usize> {
        match self {
            Self::Bytes(start, bytes) => *start..start + bytes.len(),
            Self::Length(length) => *length..usize::MAX,
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything that a crash can leave of the only file.
    fn left(disk: &Disk) -> BTreeSet<Vec<u8>> {
        let all = Effort {
            pieces: usize::MAX,
            mixtures: 100,
        };
        let arrivals = disk.arrivals(1, all, &mut Random::new(1));
        arrivals
            .iter()
            .map(|arrived| disk.bytes(1, arrived))
            .collect()
    }

    fn disk_with(bytes: &[u8]) -> Disk {
        let tree = BTreeMap::from([("file".to_owned(), Some(bytes.to_vec()))]);
        Disk::new(&tree).unwrap()
    }

    #[test]
    fn a_later_write_saves_only_its_own_bytes_from_a_failed_sync() {
        let mut disk = disk_with(&[0; 4]);
        disk.write(1, 0, &[1; 4]);
        disk.fail_sync(1);
        disk.write(1, 0, &[2]);
        disk.sync(1);
        let left = left(&disk);
        assert!(left.contains(&vec![2, 0, 0, 0]), "{left:?}");
        assert!(left.contains(&vec![2, 1, 1, 1]), "{left:?}");
        assert!(left.iter().all(|bytes| bytes[0] == 2), "{left:?}");
    }

    #[test]
    fn a_later_folder_sync_does_not_save_the_names_of_a_failed_one() {
        let mut disk = disk_with(&[]);
        disk.create("first", false).unwrap();
        disk.fail_sync(ROOT);
        disk.sync(ROOT);
        let left = |disk: &Disk, order| {
            let none = Effort {
                pieces: 0,
                mixtures: 0,
            };
            let crashes = disk.crashes(none, &mut Random::new(1)).into_iter();
            let names = crashes.filter(|(_, own)| *own <= order).map(|(names, _)| {
                let names = names.into_keys().map(|(_, name)| name);
                names.collect::<Vec<_>>().join(" ")
            });
            names.collect::<Vec<_>>()
        };
        assert_eq!(left(&disk, Order::Journal), ["file", "file first"]);
        disk.create("second", false).unwrap();
        disk.sync(ROOT);
        assert_eq!(left(&disk, Order::Journal), ["file first second"]);
        assert_eq!(
            left(&disk, Order::Weaker),
            ["file first second", "file second"]
        );
        // The new name can be there only after the one that it takes the place of.
        disk.rename("second", "first", false).unwrap();
        disk.sync(ROOT);
        assert_eq!(left(&disk, Order::Weaker), ["file first"]);
    }

    /// A system that keeps files in memory and writes what has changed whenever it likes. It knows
    /// nothing of the calls. Each block is a byte here, and 0 stands for one that the disk has never
    /// got.
    struct System {
        memory: Vec<u8>,
        /// The blocks that wait to be written, and whether the length does.
        blocks: BTreeSet<usize>,
        length: bool,
        /// Every file that the disk can hold now.
        disks: BTreeSet<Vec<u8>>,
    }

    impl System {
        fn change(&mut self, length: usize, start: usize, bytes: &[u8]) {
            self.length |= length != self.memory.len();
            self.memory.resize(length, 0);
            self.memory[start..start + bytes.len()].copy_from_slice(bytes);
            self.blocks.retain(|block| *block < length);
            self.blocks.extend(start..start + bytes.len());
            // It writes some of it now, or nothing.
            let all: Vec<_> = self.blocks.iter().copied().collect();
            let mut disks = BTreeSet::new();
            for choice in 0..2_usize << all.len() {
                let chosen = all.iter().enumerate();
                let chosen = chosen.filter(|(bit, _)| choice >> (bit + 1) & 1 == 1);
                let chosen: Vec<_> = chosen.map(|(_, block)| *block).collect();
                let length = self.length && choice & 1 == 1;
                disks.extend(
                    self.disks
                        .iter()
                        .map(|disk| self.written(disk, length, &chosen)),
                );
            }
            self.disks = disks;
        }

        fn written(&self, disk: &[u8], length: bool, blocks: &[usize]) -> Vec<u8> {
            let mut disk = disk.to_vec();
            if length {
                disk.resize(self.memory.len(), 0);
            }
            for block in blocks {
                disk.resize(disk.len().max(block + 1), 0);
                disk[*block] = self.memory[*block];
            }
            disk
        }

        fn sync(&mut self, succeeds: bool) {
            // Linux does not try again to write what it could not write.
            let blocks: Vec<_> = std::mem::take(&mut self.blocks).into_iter().collect();
            let length = std::mem::take(&mut self.length);
            if succeeds {
                let disks = self.disks.iter();
                self.disks = disks
                    .map(|disk| self.written(disk, length, &blocks))
                    .collect();
            }
        }
    }

    #[test]
    fn a_crash_leaves_exactly_what_a_system_could_have_written() {
        let blocks = |bytes: &[u8]| {
            bytes
                .iter()
                .flat_map(|byte| [*byte; PIECE])
                .collect::<Vec<_>>()
        };
        let mut random = Random::new(1);
        for _ in 0..1000 {
            let start: Vec<u8> = (1..=4).take(random.below(5)).collect();
            let mut disk = disk_with(&blocks(&start));
            let mut system = System {
                memory: start.clone(),
                blocks: BTreeSet::new(),
                length: false,
                disks: BTreeSet::from([start.clone()]),
            };
            let mut calls = vec![format!("{start:?}")];
            for number in 10..11 + random.below(6) {
                let length = system.memory.len();
                let place = random.below(length + 1);
                match random.below(6) {
                    0 => {
                        calls.push(format!("cut at {place}"));
                        system.change(place, 0, &[]);
                        disk.set_length(1, place * PIECE);
                    }
                    1 => {
                        calls.push("sync".to_owned());
                        system.sync(true);
                        disk.sync(1);
                    }
                    2 => {
                        calls.push("failed sync".to_owned());
                        system.sync(false);
                        disk.fail_sync(1);
                    }
                    _ => {
                        let place = place.min(5);
                        let bytes = vec![u8::try_from(number).unwrap(); 1 + random.below(2)];
                        calls.push(format!("write {bytes:?} at {place}"));
                        system.change(length.max(place + bytes.len()), place, &bytes);
                        disk.write(1, place * PIECE, &blocks(&bytes));
                    }
                }
                let count = disk.pieces(1).len();
                let left = (0..1_usize << count).map(|choice| {
                    let arrived = Arrived {
                        pieces: (0..count).map(|bit| choice >> bit & 1 == 1).collect(),
                        torn: None,
                        gap: 0,
                    };
                    let bytes = disk.bytes(1, &arrived);
                    bytes.chunks(PIECE).map(|block| block[0]).collect()
                });
                assert_eq!(left.collect::<BTreeSet<_>>(), system.disks, "{calls:?}");
            }
        }
    }
}

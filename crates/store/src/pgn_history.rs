use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crc32fast::Hasher;

#[cfg(unix)]
use crate::compose::file_identity;
use crate::pgn_file::{
    Staged, content_version, list_changed, open, resolve_file, stage_without_game,
};
use crate::{Locked, PendingWrite, PgnWriteConflict, StagingDirectory, read_bytes};

const MAGIC: &[u8; 8] = b"ZPGNHST\x01";
/// Where a state has its length, its checksum and the PGN bytes, behind the time of the change.
const CONTENT_START: u64 = 16;
const HEADER_BYTES: u64 = 28;
const LIMIT: usize = 20;

/// Where an app write keeps its previous bytes, and when the player made the change.
#[derive(Clone, Copy)]
pub struct PgnHistory<'a> {
    /// The application's local data directory.
    pub root: &'a Path,
    /// Seconds since the Unix epoch, in UTC.
    pub captured_at: u64,
}

/// An earlier state in the history of one PGN path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PgnState {
    /// Stable number within the file's history.
    pub number: u64,
    /// Absent when the state header cannot be read.
    pub details: Option<PgnStateDetails>,
}

/// The information shown when choosing a state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PgnStateDetails {
    /// Capture time in UTC seconds since the Unix epoch.
    pub captured_at: u64,
    /// Number of original PGN bytes.
    pub length: u64,
}

struct StateFolder {
    path: PathBuf,
    _owner_lock: Locked,
}

struct HistoryFailure {
    path: PathBuf,
    reason: io::Error,
}

impl HistoryFailure {
    fn contended(&self) -> bool {
        PgnWriteConflict::from_io_error(&self.reason) == Some(PgnWriteConflict::HistoryLocked)
    }

    fn listing_error(self) -> io::Error {
        if self.contended() {
            self.reason
        } else {
            list_error(&self.path)
        }
    }

    fn read_only(&self) -> bool {
        matches!(
            self.reason.kind(),
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
        )
    }

    fn detail(&self) -> String {
        if self.read_only() {
            "The history folder is read-only.".to_owned()
        } else {
            self.reason.to_string()
        }
    }

    fn warning(&self) -> String {
        format!(
            "Game saved. Could not keep the earlier state in {}. {}",
            self.path.display(),
            self.detail()
        )
    }

    fn change_error(self, change: ProtectedChange) -> io::Error {
        if self.contended() {
            return self.reason;
        }
        let advice = if self.read_only() {
            " Allow writing to this folder and try again."
        } else {
            " Check the history folder and try again."
        };
        io::Error::new(
            self.reason.kind(),
            format!(
                "Could not {change}. The current state of the file could not be kept in {}. {}{advice}",
                self.path.display(),
                self.detail()
            ),
        )
    }
}

fn list_error(path: &Path) -> io::Error {
    io::Error::other(format!(
        "Could not read {}. Your PGN files are untouched. Check the history folder and reopen Earlier states.",
        path.display()
    ))
}

fn state_error(path: &Path) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!(
            "Could not read {}. Your PGN files are untouched. Restore this state file from a backup or choose another state.",
            path.display()
        ),
    )
}

impl StateFolder {
    /// Finds the folder of this file. Files with the same key have numbered folders, and a missing
    /// one, for example after a power cut, does not hide those after it.
    fn open(root: &Path, destination: &Path, create: bool) -> Result<Option<Self>, HistoryFailure> {
        let parent = root.join("pgn-history");
        let owner = destination.as_os_str().as_encoded_bytes();
        let key = format!("{:08x}", crc32fast::hash(owner));
        let deadline = Instant::now() + Duration::from_secs(5);
        let wait = || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PgnWriteConflict::HistoryLocked.into());
            }
            std::thread::sleep(remaining.min(Duration::from_millis(25)));
            Ok(())
        };
        let (mut collision, mut free) = (0, None);
        loop {
            let name = |collision| match collision {
                0 => parent.join(&key),
                _ => parent.join(format!("{key}-{collision}")),
            };
            let path = name(collision);
            let failed = |reason| HistoryFailure {
                path: name(collision),
                reason,
            };
            if is_free(&path).map_err(failed)? {
                let first = free.unwrap_or(collision);
                if let Some(next) = next_collision(&parent, &key, collision).map_err(failed)? {
                    (collision, free) = (next, Some(first));
                    continue;
                }
                if !create {
                    return Ok(None);
                }
                create_shared_folder(root).map_err(failed)?;
                // Racing creators publish a whole folder, including the immutable owner. All of them
                // take the first free place, and no place becomes free again while programs run.
                let path = name(first);
                let staging = staged_folder(&path, owner).map_err(failed)?;
                if let Err(error) = fs::rename(&staging.0, &path)
                    && is_free(&path).map_err(failed)?
                {
                    return Err(failed(error));
                }
                (collision, free) = (first, None);
                continue;
            }
            let owner_path = path.join("owner");
            let unreadable_owner = |reason| HistoryFailure {
                path: owner_path.clone(),
                reason,
            };
            if !fs::symlink_metadata(&owner_path)
                .map_err(unreadable_owner)?
                .is_file()
            {
                return Err(unreadable_owner(ErrorKind::InvalidData.into()));
            }
            let mut identity = Locked(File::open(&owner_path).map_err(unreadable_owner)?);
            loop {
                match identity.try_lock() {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(error)) if error.kind() == ErrorKind::Interrupted => {}
                    Err(TryLockError::Error(error)) => return Err(failed(error)),
                }
                wait().map_err(failed)?;
            }
            // While this waited for the lock, another program may have put a new folder there.
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                let current = match fs::metadata(&owner_path) {
                    Ok(current) => Some([current.dev(), current.ino()]),
                    Err(error) if error.kind() == ErrorKind::NotFound => None,
                    Err(error) => return Err(unreadable_owner(error)),
                };
                if current != Some(file_identity(&identity).map_err(unreadable_owner)?) {
                    drop(identity);
                    wait().map_err(failed)?;
                    continue;
                }
            }
            let mut stored_owner = Vec::new();
            (&mut *identity)
                .take(owner.len() as u64 + 1)
                .read_to_end(&mut stored_owner)
                .map_err(unreadable_owner)?;
            if stored_owner == owner {
                return Ok(Some(Self {
                    path,
                    _owner_lock: identity,
                }));
            }
            collision += 1;
        }
    }

    fn numbers(&self) -> io::Result<Vec<u64>> {
        let mut numbers = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let name = entry?.file_name();
            if let Some(number) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".state"))
                .filter(|number| matches!(number.as_bytes().first(), Some(b'1'..=b'9')))
                .and_then(|number| number.parse::<u64>().ok())
            {
                numbers.push(number);
            }
        }
        numbers.sort_unstable_by(|a, b| b.cmp(a));
        Ok(numbers)
    }

    fn state(&self, number: u64) -> PathBuf {
        self.path.join(format!("{number}.state"))
    }

    /// Waits until the name of this folder is on the disk, before it gets its first state.
    #[cfg(unix)]
    fn sync_name(&self) -> io::Result<()> {
        let synced = sync_name(&self.path);
        #[cfg(target_os = "linux")]
        if synced.is_err() {
            self.write_name_again().ok();
        }
        synced
    }

    /// Lets a new folder take the place of this one, so that the next save syncs a name that was
    /// written again. It is never missing meanwhile, or another file with the same key could take
    /// its place. Where this fails, the next save only syncs the name again. So it is on macOS,
    /// where a name can go on opening the earlier file for a moment after an exchange.
    #[cfg(target_os = "linux")]
    fn write_name_again(&self) -> io::Result<()> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        let owner = fs::read(self.path.join("owner"))?;
        let new = staged_folder(&self.path, &owner)?;
        renameat_with(CWD, &new.0, CWD, &self.path, RenameFlags::EXCHANGE)?;
        Ok(())
    }

    /// Keeps the current bytes of the PGN file as its newest state. A save that was stopped before it
    /// changed the file has left the same bytes there. Then this state takes its place, or many such
    /// saves would push the other states out.
    fn capture(
        &self,
        old: &mut File,
        captured_at: u64,
        write: &PendingWrite,
    ) -> io::Result<Capture> {
        if self.path.metadata()?.permissions().readonly() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let previous = self.numbers()?;
        // A folder that holds a state has been through this.
        #[cfg(unix)]
        if previous.is_empty() {
            self.sync_name()?;
        }
        let (_staging, temporary, mut state) =
            write.stage(&self.path.join("state"), |staging| {
                let temporary = staging.0.join("state");
                let state = File::create_new(&temporary)?;
                Ok((staging, temporary, state))
            })?;
        state.write_all(MAGIC)?;
        state.write_all(&captured_at.to_le_bytes())?;
        state.write_all(&[0; 12])?;
        old.rewind()?;
        let (length, checksum) = copy_with_checksum(old, &state)?;
        state.seek(io::SeekFrom::Start(CONTENT_START))?;
        state.write_all(&length.to_le_bytes())?;
        state.write_all(&checksum.to_le_bytes())?;
        state.sync_all()?;
        // With the checksum, because a damaged state can have the bytes of another version.
        let is_same = |number: &&u64| {
            open_state(&self.state(**number))
                .and_then(|kept| equal_bytes(&kept, &state, CONTENT_START))
                .unwrap_or(false)
        };
        let (same, others) = previous.split_at(previous.iter().take_while(is_same).count());
        drop(state);
        let number = match same.first() {
            Some(number) => *number,
            None => others
                .first()
                .unwrap_or(&0)
                .checked_add(1)
                .ok_or_else(|| io::Error::other("No state number is available."))?,
        };
        let path = self.state(number);
        write.begin_publication()?;
        fs::rename(temporary, &path)?;
        let obsolete = same.iter().skip(1).chain(others.iter().skip(LIMIT - 1));
        let capture = Capture {
            path,
            was_there: !same.is_empty(),
            obsolete: obsolete.map(|number| self.state(*number)).collect(),
        };
        #[cfg(unix)]
        if let Err(error) = File::open(&self.path).and_then(|folder| folder.sync_all()) {
            capture.undo()?;
            return Err(error);
        }
        Ok(capture)
    }
}

/// Creates the folder for the histories of all files. A file gets a folder in there only after this,
/// so later saves need no such sync.
fn create_shared_folder(root: &Path) -> io::Result<()> {
    let shared = root.join("pgn-history");
    #[cfg(unix)]
    if !shared.try_exists()? {
        create_folder(&std::path::absolute(root)?)?;
    }
    fs::create_dir_all(&shared)?;
    #[cfg(unix)]
    if let Err(error) = sync_name(&shared) {
        // What a failed sync has lost no later one saves, so the next save has to write the name
        // again. This does nothing if another file has its folder there.
        fs::remove_dir(&shared).ok();
        return Err(error);
    }
    Ok(())
}

/// A new folder with its owner, beside the place where it belongs.
fn staged_folder(path: &Path, owner: &[u8]) -> io::Result<StagingDirectory> {
    let staging = StagingDirectory::beside(path)?;
    let mut identity = File::create_new(staging.0.join("owner"))?;
    identity.write_all(owner)?;
    identity.sync_all()?;
    #[cfg(unix)]
    File::open(&staging.0)?.sync_all()?;
    Ok(staging)
}

/// Whether a new folder can take this place. A power cut can leave an empty one there.
fn is_free(folder: &Path) -> io::Result<bool> {
    if folder.join("owner").try_exists()? {
        return Ok(false);
    }
    match fs::read_dir(folder) {
        Ok(mut entries) => Ok(entries.next().is_none()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// The number of the next folder with this key.
fn next_collision(parent: &Path, key: &str, after: u64) -> io::Result<Option<u64>> {
    let entries = match fs::read_dir(parent) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        entries => entries?,
    };
    let mut next = None;
    for entry in entries {
        let name = entry?.file_name();
        let number = name.to_str().and_then(|name| name.strip_prefix(key));
        let number = number.and_then(|number| number.strip_prefix('-')?.parse::<u32>().ok());
        let number = number.map(u64::from).filter(|number| *number > after);
        next = next.into_iter().chain(number).min();
    }
    Ok(next)
}

/// Waits until the name of this folder is on the disk.
#[cfg(unix)]
fn sync_name(folder: &Path) -> io::Result<()> {
    crate::Folder::of(folder)?.sync()
}

/// Creates a folder and those above it that are missing. The name of each is on the disk before
/// anything comes into it, so a folder that holds something has been through this.
#[cfg(unix)]
fn create_folder(folder: &Path) -> io::Result<()> {
    let Some(above) = folder.parent() else {
        return Ok(());
    };
    let create = !folder.try_exists()?;
    if create {
        create_folder(above)?;
        fs::create_dir_all(folder)?;
    }
    // A program that was stopped can have created a folder that is found here.
    let Err(error) = sync_name(folder) else {
        return Ok(());
    };
    let unreadable = error.kind() == ErrorKind::PermissionDenied;
    if !create {
        // Somebody else has set up a folder above that nobody may list, and this one in it.
        return if unreadable { Ok(()) } else { Err(error) };
    }
    // The next save writes the name again. This does nothing if something is in there by now.
    fs::remove_dir(folder).ok();
    if unreadable {
        return Err(io::Error::other(format!(
            "Allow reading {}, or create {} yourself.",
            above.display(),
            folder.display()
        )));
    }
    Err(error)
}

struct Capture {
    path: PathBuf,
    /// Whether the history had a state with these bytes before. It stays whatever happens.
    was_there: bool,
    obsolete: Vec<PathBuf>,
}

impl Capture {
    fn undo(&self) -> io::Result<()> {
        if self.was_there {
            return Ok(());
        }
        fs::remove_file(&self.path)
    }

    /// Passes on why the published PGN may not survive a power cut, if that is so.
    fn finish(self, publication: io::Result<Option<io::Error>>) -> io::Result<Option<io::Error>> {
        let unsynced = match publication {
            Err(error) => {
                self.undo()?;
                return Err(error);
            }
            Ok(unsynced) => unsynced,
        };
        // A failed prune can be retried on the next write. The PGN has been published.
        for path in self.obsolete {
            fs::remove_file(path).ok();
        }
        Ok(unsynced)
    }
}

fn open_state(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(ErrorKind::InvalidData.into());
    }
    File::open(path)
}

fn read_header(file: &mut File) -> io::Result<(PgnStateDetails, u32)> {
    if &read_bytes::<8>(file)? != MAGIC {
        return Err(ErrorKind::InvalidData.into());
    }
    let captured_at = u64::from_le_bytes(read_bytes(file)?);
    let length = u64::from_le_bytes(read_bytes(file)?);
    let checksum = u32::from_le_bytes(read_bytes(file)?);
    // The displayed UTC date has four year digits.
    if captured_at > 253_402_300_799
        || file.metadata()?.len().checked_sub(HEADER_BYTES) != Some(length)
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok((
        PgnStateDetails {
            captured_at,
            length,
        },
        checksum,
    ))
}

fn read_state(path: &Path, mut target: impl Write) -> io::Result<()> {
    let invalid = |_| state_error(path);
    let mut file = open_state(path).map_err(invalid)?;
    let (details, checksum) = read_header(&mut file).map_err(invalid)?;
    let mut payload = BufReader::new(file);
    let mut hash = crc32fast::Hasher::new();
    let mut length = 0;
    loop {
        let bytes = payload.fill_buf().map_err(invalid)?;
        let count = bytes.len();
        if count == 0 {
            break;
        }
        target.write_all(bytes)?;
        hash.update(bytes);
        length += count as u64;
        payload.consume(count);
    }
    if (length, hash.finalize()) != (details.length, checksum) {
        return Err(state_error(path));
    }
    Ok(())
}

pub(super) struct SaveTarget {
    pub(super) path: PathBuf,
    history: Option<(u64, Result<StateFolder, HistoryFailure>)>,
}

impl SaveTarget {
    pub(super) fn new(path: PathBuf, history: Option<PgnHistory<'_>>) -> io::Result<Self> {
        let history = history
            .map(|history| {
                let folder = StateFolder::open(history.root, &path, true).and_then(|folder| {
                    folder.ok_or_else(|| HistoryFailure {
                        path: history.root.join("pgn-history"),
                        reason: io::Error::from(ErrorKind::NotFound),
                    })
                });
                match folder {
                    Err(failure) if failure.contended() => Err(failure.reason),
                    folder => Ok((history.captured_at, folder)),
                }
            })
            .transpose()?;
        Ok(Self { path, history })
    }

    pub(super) fn publish(self, staged: Staged) -> io::Result<Option<String>> {
        let risk =
            |error| format!("A power cut in the next seconds could still undo this save. {error}");
        let unsynced = |error| format!("Game saved. {}", risk(error));
        let publish_without_history = |staged: Staged| {
            staged.file.sync_all()?;
            Ok(staged.publish()?.map(unsynced))
        };
        let Some((time, folder)) = self.history else {
            return publish_without_history(staged);
        };
        let old = File::open(&self.path);
        let nothing_to_keep = match &old {
            // The disk may not have the same bytes or their name yet, so they are saved again.
            Ok(file) => equal_bytes(file, &staged.file, 0).unwrap_or(false),
            Err(error) => error.kind() == ErrorKind::NotFound,
        };
        if nothing_to_keep {
            return publish_without_history(staged);
        }
        staged.file.sync_all()?;
        let captured = match &folder {
            Ok(folder) => old
                .and_then(|mut file| folder.capture(&mut file, time, &staged.write))
                .map_err(|reason| {
                    HistoryFailure {
                        path: folder.path.clone(),
                        reason,
                    }
                    .warning()
                }),
            Err(failure) => Err(failure.warning()),
        };
        match captured {
            Ok(capture) => Ok(capture.finish(staged.publish())?.map(unsynced)),
            Err(warning) => Ok(Some(match staged.publish()?.map(risk) {
                Some(risk) => format!("{warning} {risk}"),
                None => warning,
            })),
        }
    }
}

/// Whether two files have the same length, and the same bytes from this place on.
fn equal_bytes(mut left: &File, mut right: &File, start: u64) -> io::Result<bool> {
    let length = left.metadata()?.len();
    if length != right.metadata()?.len() {
        return Ok(false);
    }
    let mut remaining = length.saturating_sub(start);
    left.seek(io::SeekFrom::Start(start))?;
    right.seek(io::SeekFrom::Start(start))?;
    let mut first = [0; 8192];
    let mut second = [0; 8192];
    while remaining > 0 {
        let size = usize::try_from(remaining)
            .unwrap_or(first.len())
            .min(first.len());
        left.read_exact(&mut first[..size])?;
        right.read_exact(&mut second[..size])?;
        if first[..size] != second[..size] {
            return Ok(false);
        }
        remaining -= size as u64;
    }
    Ok(true)
}

/// Lists a PGN's earlier states, newest first. Opening the list never creates a history.
pub fn pgn_states(target: &Path, root: &Path) -> io::Result<Vec<PgnState>> {
    let target = resolve_file(target)?;
    let Some(folder) =
        StateFolder::open(root, &target, false).map_err(HistoryFailure::listing_error)?
    else {
        return Ok(Vec::new());
    };
    Ok(folder
        .numbers()
        .map_err(|_| list_error(&folder.path))?
        .into_iter()
        .take(LIMIT)
        .map(|number| {
            let details = open_state(&folder.state(number))
                .and_then(|mut file| read_header(&mut file))
                .ok()
                .map(|(details, _)| details);
            PgnState { number, details }
        })
        .collect())
}

fn copy_with_checksum(mut source: impl Read, mut target: impl Write) -> io::Result<(u64, u32)> {
    let mut checksum = Hasher::new();
    let mut length = 0;
    let mut buffer = [0; 8192];
    loop {
        let count = match source.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return Ok((length, checksum.finalize()));
        }
        target.write_all(&buffer[..count])?;
        checksum.update(&buffer[..count]);
        length += count as u64;
    }
}

fn stamp(path: &Path, file: &mut File) -> io::Result<String> {
    file.rewind()?;
    let (length, checksum) = copy_with_checksum(&mut *file, io::sink())?;
    Ok(format!(
        "{length}-{checksum}-{:?}-{}",
        file.metadata()?.modified()?,
        path.display()
    ))
}

/// Verifies the chosen state and returns an opaque stamp of the PGN shown for confirmation.
pub fn prepare_pgn_restore(target: &Path, root: &Path, number: u64) -> io::Result<String> {
    let target = resolve_file(target)?;
    let folder = StateFolder::open(root, &target, false)
        .map_err(HistoryFailure::listing_error)?
        .ok_or_else(|| list_error(&root.join("pgn-history")))?;
    read_state(&folder.state(number), io::sink())?;
    stamp(&target, &mut File::open(&target)?)
}

#[derive(Clone, Copy)]
enum ProtectedChange {
    Restore(u64),
    Delete(NonZeroU64),
}

impl std::fmt::Display for ProtectedChange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Restore(number) => write!(formatter, "restore State {number}"),
            Self::Delete(number) => write!(formatter, "delete game {number}"),
        }
    }
}

impl ProtectedChange {
    fn changed(self) -> io::Error {
        match self {
            Self::Restore(_) => io::Error::other("This file changed. Choose the state again."),
            Self::Delete(_) => list_changed(),
        }
    }

    fn version(self, path: &Path, file: &mut File) -> io::Result<String> {
        match self {
            Self::Restore(_) => stamp(path, file),
            Self::Delete(_) => content_version(path, file),
        }
    }

    fn apply(self, path: &Path, history: PgnHistory<'_>, expected: &str) -> io::Result<PathBuf> {
        let deleting = matches!(self, Self::Delete(_));
        let target = resolve_file(path).map_err(|error| {
            if deleting && error.kind() == ErrorKind::NotFound {
                self.changed()
            } else {
                error
            }
        })?;
        let folder = StateFolder::open(history.root, &target, deleting)
            .map_err(|error| error.change_error(self))?
            .ok_or_else(|| list_error(&history.root.join("pgn-history")))?;
        let mut current = open(&target).map_err(|error| {
            if deleting && error.kind() == ErrorKind::NotFound {
                self.changed()
            } else {
                error
            }
        })?;
        if self.version(&target, &mut current)? != expected {
            return Err(self.changed());
        }
        let staged = Staged::beside(&target, Some(&current))?;
        let mut keeps_current = true;
        if let Self::Restore(number) = self {
            read_state(&folder.state(number), &staged.file)?;
            // The disk may not have the same bytes or their name yet, so they are saved again.
            keeps_current = !equal_bytes(&current, &staged.file, 0)?;
        }
        let capture = keeps_current.then(|| {
            let captured = folder.capture(&mut current, history.captured_at, &staged.write);
            captured.map_err(|reason| {
                HistoryFailure {
                    path: folder.path.clone(),
                    reason,
                }
                .change_error(self)
            })
        });
        let capture = capture.transpose()?;
        let publication = (|| {
            if let (Self::Delete(number), Some(capture)) = (self, &capture) {
                // Read from the captured file so the list, range and surviving bytes describe one snapshot.
                let mut snapshot = open_state(&capture.path)?;
                read_header(&mut snapshot)?;
                stage_without_game(path, &target, number, expected, snapshot, &staged.file)?;
            }
            staged.file.sync_all()?;
            let check = |target: &Path, file: Option<&mut File>| {
                let same = resolve_file(path).is_ok_and(|resolved| resolved == target);
                let version = file.and_then(|file| self.version(target, file).ok());
                Ok(same && version.as_deref() == Some(expected))
            };
            staged.publish_if(check, || self.changed())
        })();
        let unsynced = match capture {
            Some(capture) => capture.finish(publication),
            None => publication,
        };
        if let Some(error) = unsynced? {
            let problem = "The file has changed, but a power cut could still undo it.";
            return Err(io::Error::new(error.kind(), format!("{problem} {error}")));
        }
        Ok(target)
    }
}

/// Publishes the chosen bytes only after keeping the current PGN and checking the confirmation.
/// Another program can save at the same moment, see [the limits](crate#two-saves-at-once).
pub fn restore_pgn_state(
    target: &Path,
    history: PgnHistory<'_>,
    number: u64,
    expected: &str,
) -> io::Result<()> {
    ProtectedChange::Restore(number)
        .apply(target, history, expected)
        .map(drop)
}

/// Deletes one listed game after keeping the full PGN. Returns the resolved path that was changed.
/// Another program can save at the same moment, see [the limits](crate#two-saves-at-once).
pub fn delete_pgn_game(
    target: &Path,
    number: NonZeroU64,
    expected: &str,
    history: PgnHistory<'_>,
) -> io::Result<PathBuf> {
    ProtectedChange::Delete(number).apply(target, history, expected)
}

//! Files of the crash journal (ADR-0025). What is in them is decided elsewhere; here
//! they are created readable by the user only, locked while their document is open, and
//! found again after a crash: a journal that nobody has locked is left over.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::IoCtx;
use crate::save::sync_directory;

const EXTENSION: &str = "journal";
/// More are ignored until some are dealt with. Each one is a file the user was editing.
pub const MAX_LEFTOVERS: usize = 64;

/// A journal of this process.
#[derive(Debug)]
pub struct JournalFile {
    file: File,
    path: PathBuf,
    len: u64,
}

impl JournalFile {
    /// A new, empty journal in `dir`, which is created if needed.
    pub fn create(_io: &IoCtx, dir: &Path) -> io::Result<Self> {
        create_private_dir(dir)?;
        for _ in 0..100 {
            let path = dir.join(random_name());
            match new_private_file(&path) {
                Ok(file) => {
                    if lock(&file)? {
                        // So that the file is still there after a power loss.
                        sync_directory(&path)?;
                        return Ok(Self { file, path, len: 0 });
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes written so far.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Adds `bytes` at the end. Not durable before [`sync`](Self::sync).
    pub fn append(&mut self, _io: &IoCtx, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Makes what is written durable. On macOS this is `F_FULLFSYNC`, as for saving
    /// (ADR-0011).
    pub fn sync(&mut self, _io: &IoCtx) -> io::Result<()> {
        self.file.sync_all()
    }

    /// Puts a journal with just `bytes` in the place of this one, in one step: a crash
    /// leaves the old one or the new one.
    pub fn replace(&mut self, io: &IoCtx, bytes: &[u8]) -> io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let mut new = Self::create(io, dir)?;
        let result = new
            .append(io, bytes)
            .and_then(|()| new.sync(io))
            .and_then(|()| std::fs::rename(&new.path, &self.path))
            .and_then(|()| sync_directory(&self.path));
        if let Err(e) = result {
            let _ = std::fs::remove_file(&new.path);
            return Err(e);
        }
        new.path = std::mem::take(&mut self.path);
        // The old file is gone from the directory; closing it releases its lock.
        *self = new;
        Ok(())
    }

    /// Reads up to `max` bytes from the start, through this handle: on Windows, the lock
    /// keeps every other handle out. Writes still go to the end.
    pub fn read_start(&mut self, _io: &IoCtx, max: u64) -> io::Result<Vec<u8>> {
        let mut file = &self.file;
        file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        file.take(max).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Removes the journal: its changes are saved or given up.
    pub fn remove(self, _io: &IoCtx) -> io::Result<()> {
        // While it is still locked, so that nobody takes it for a leftover meanwhile.
        std::fs::remove_file(&self.path)
    }
}

/// A journal left by a process that ended without removing it, now locked by this one.
#[derive(Debug)]
pub struct Leftover {
    journal: JournalFile,
}

impl Leftover {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.journal.path
    }

    /// Reads all of it, if it is at most `max` bytes.
    pub fn read(&mut self, io: &IoCtx, max: u64) -> io::Result<Vec<u8>> {
        if self.journal.len > max {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "the journal is too large to read",
            ));
        }
        self.read_start(io, max)
    }

    /// Reads up to `max` bytes from the start.
    pub fn read_start(&mut self, io: &IoCtx, max: u64) -> io::Result<Vec<u8>> {
        self.journal.read_start(io, max)
    }

    /// Its changes are back in a document, or given up.
    pub fn remove(self, io: &IoCtx) -> io::Result<()> {
        self.journal.remove(io)
    }

    /// Continues it as the journal of a document of this process.
    #[must_use]
    pub fn adopt(self) -> JournalFile {
        self.journal
    }
}

/// Journals in `dir` that no running process holds, at most [`MAX_LEFTOVERS`]. Each
/// is locked now, so that no other process recovers it at the same time.
pub fn leftovers(_io: &IoCtx, dir: &Path) -> io::Result<Vec<Leftover>> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != EXTENSION) {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).append(true).open(&path) else {
            continue;
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) || !lock(&file)? {
            continue;
        }
        let len = file.metadata()?.len();
        found.push(Leftover {
            journal: JournalFile { file, path, len },
        });
        if found.len() == MAX_LEFTOVERS {
            break;
        }
    }
    Ok(found)
}

/// `false` if another process holds it. Where locks do not work, every journal looks
/// left over, and is recovered by whoever looks first.
fn lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Unsupported => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// A name nobody can guess: `RandomState` gets its keys from the system.
fn random_name() -> OsString {
    let a = RandomState::new().hash_one(std::process::id());
    let b = RandomState::new().hash_one(std::time::Instant::now());
    format!("{a:016x}{b:016x}.{EXTENSION}").into()
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn new_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).append(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("otworz-journal-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn io() -> IoCtx {
        IoCtx::for_background_thread()
    }

    // covers: FR-SAVE-7, NFR-SEC-3
    #[test]
    fn journals_are_private_and_locked_while_open() {
        let dir = Dir::new("private");
        let mut journal = JournalFile::create(&io(), &dir.0).unwrap();
        journal.append(&io(), b"one").unwrap();
        journal.sync(&io()).unwrap();
        assert_eq!(journal.len(), 3);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(journal.path()), 0o600);
            assert_eq!(mode(&dir.0), 0o700);
        }
        assert!(
            leftovers(&io(), &dir.0).unwrap().is_empty(),
            "held by its document"
        );
        drop(journal);
        let mut found = leftovers(&io(), &dir.0).unwrap();
        assert_eq!(found.len(), 1);
        assert!(
            leftovers(&io(), &dir.0).unwrap().is_empty(),
            "held by who found it"
        );
        assert_eq!(found[0].read(&io(), 3).unwrap(), b"one");
        assert!(found[0].read(&io(), 2).is_err(), "too large");
        assert_eq!(found[0].read_start(&io(), 2).unwrap(), b"on");
    }

    // covers: FR-SAVE-7
    #[test]
    fn a_journal_is_replaced_in_one_step_and_removed() {
        let dir = Dir::new("replace");
        assert!(
            leftovers(&io(), &dir.0).unwrap().is_empty(),
            "no folder yet"
        );
        let mut journal = JournalFile::create(&io(), &dir.0).unwrap();
        let path = journal.path().to_owned();
        journal.append(&io(), b"long history").unwrap();
        journal.replace(&io(), b"short").unwrap();
        journal.append(&io(), b"!").unwrap();
        assert_eq!(journal.path(), path);
        assert_eq!(journal.len(), 6);
        assert_eq!(journal.read_start(&io(), 100).unwrap(), b"short!");
        let names = std::fs::read_dir(&dir.0).unwrap().count();
        assert_eq!(names, 1, "no other file is left");
        assert!(leftovers(&io(), &dir.0).unwrap().is_empty(), "still locked");
        journal.remove(&io()).unwrap();
        assert!(!path.exists());

        let journal = JournalFile::create(&io(), &dir.0).unwrap();
        drop(journal);
        let leftover = leftovers(&io(), &dir.0).unwrap().pop().unwrap();
        let mut adopted = leftover.adopt();
        adopted.append(&io(), b"more").unwrap();
        assert_eq!(adopted.len(), 4);
        std::fs::write(dir.0.join("notes.txt"), "not a journal").unwrap();
        drop(adopted);
        assert_eq!(leftovers(&io(), &dir.0).unwrap().len(), 1);
    }
}

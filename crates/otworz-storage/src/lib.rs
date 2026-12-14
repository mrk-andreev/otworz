//! Storage layer: every blocking filesystem call Otworz makes lives here.
//!
//! Rules (docs/architecture.md §4.1, ADR-0005, ADR-0008):
//! - All functions block. They are called only from I/O threads, never from the UI
//!   thread. Each one takes an [`IoCtx`] to make that visible at the call site.
//! - Document content is read with positional reads (`pread`), never `mmap`.
//! - Windows handles are opened with full share flags so log writers and rotation
//!   are never blocked (this is the default of `std::fs::File::open`).

pub mod folder;
pub mod journal;
pub mod save;
mod windows_id;

use std::cell::Cell;
use std::fmt::Debug;
use std::fs::File;
#[cfg(unix)]
use std::fs::Metadata;
use std::io;
use std::marker::PhantomData;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

/// Permission to block on storage. Only background threads create one; code on the
/// UI thread must never hold it (ADR-0008).
///
/// It cannot be sent or shared between threads, so one made where blocking is allowed
/// stays there. In debug builds, making one on the thread given to [`mark_ui_thread`]
/// panics (NFR-RES-1): every test that drives the window checks this.
#[derive(Debug)]
pub struct IoCtx(PhantomData<*const ()>);

thread_local! {
    static UI_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Says that the current thread draws the windows and must never block.
pub fn mark_ui_thread() {
    UI_THREAD.set(true);
}

impl IoCtx {
    /// Call once at the start of a thread that is allowed to block.
    ///
    /// # Panics
    ///
    /// In debug builds, on the thread given to [`mark_ui_thread`].
    #[must_use]
    pub fn for_background_thread() -> Self {
        debug_assert!(
            !UI_THREAD.get(),
            "blocking I/O asked for on the UI thread (NFR-RES-1, ADR-0008)"
        );
        Self(PhantomData)
    }
}

/// An open file. Its size is fixed when it is opened.
pub trait FileHandle: Send + Sync + Debug {
    fn size(&self) -> u64;

    /// Reads up to `buf.len()` bytes at `offset`. May return fewer; 0 means the file
    /// ends there.
    fn read_at(&self, io: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Fills `buf` from `offset`, or fails with `UnexpectedEof` if the file is now
    /// shorter than when it was opened.
    fn read_exact_at(&self, io: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.read_at(io, offset + done as u64, &mut buf[done..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the file became shorter after it was opened",
                    ));
                }
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Tells whether two paths name the same file (FR-OPEN-6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileId(Id);

/// Device and inode.
#[cfg(unix)]
type Id = (u64, u64);
/// Volume serial number and file ID (ADR-0031).
#[cfg(windows)]
type Id = windows_id::Id;

impl FileId {
    /// The file at `path` itself: a final symlink is not followed.
    pub(crate) fn of_link(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        return Ok(Stamp::from_metadata(&std::fs::symlink_metadata(path)?).id);
        #[cfg(windows)]
        return Ok(Self(
            windows_id::identify(&windows_id::open(path, false)?, path)?.0,
        ));
    }
}

/// A file at one moment. A different stamp of the same file means that it changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub id: FileId,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Stamp {
    /// The file at `path`, through symlinks.
    pub fn of(io: &IoCtx, path: &Path) -> io::Result<Self> {
        Ok(Self::with_links(io, path)?.0)
    }

    /// The file at `path`, through symlinks, and how many names it has.
    pub(crate) fn with_links(_io: &IoCtx, path: &Path) -> io::Result<(Self, u64)> {
        #[cfg(unix)]
        {
            let meta = std::fs::metadata(path)?;
            Ok((Self::from_metadata(&meta), meta.nlink()))
        }
        // Windows has the ID only for an open file.
        #[cfg(windows)]
        Self::of_open_with_links(&windows_id::open(path, true)?, path)
    }

    /// A file that is open, and was opened at `path`.
    pub(crate) fn of_open(file: &File, _path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        return Ok(Self::from_metadata(&file.metadata()?));
        #[cfg(windows)]
        return Ok(Self::of_open_with_links(file, _path)?.0);
    }

    #[cfg(unix)]
    fn from_metadata(meta: &Metadata) -> Self {
        Self {
            id: FileId((meta.dev(), meta.ino())),
            size: meta.len(),
            modified: meta.modified().ok(),
        }
    }

    #[cfg(windows)]
    fn of_open_with_links(file: &File, path: &Path) -> io::Result<(Self, u64)> {
        let meta = file.metadata()?;
        let (id, links) = windows_id::identify(file, path)?;
        let stamp = Self {
            id: FileId(id),
            size: meta.len(),
            modified: meta.modified().ok(),
        };
        Ok((stamp, u64::from(links)))
    }
}

/// A file on an operating-system filesystem.
#[derive(Debug)]
pub struct OsFile {
    file: File,
    stamp: Stamp,
}

impl OsFile {
    /// Opens a regular file for reading. Directories, devices, FIFOs and sockets are
    /// refused (FR-OPEN-5). They are checked before opening, because opening a FIFO
    /// would block until a writer appears.
    pub fn open(_io: &IoCtx, path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        if meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "this is a directory, not a file",
            ));
        }
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let file = File::open(path)?;
        let stamp = Stamp::of_open(&file, path)?;
        Ok(Self { file, stamp })
    }

    /// The file as it was when it was opened.
    #[must_use]
    pub fn stamp(&self) -> &Stamp {
        &self.stamp
    }
}

impl FileHandle for OsFile {
    fn size(&self) -> u64 {
        self.stamp.size
    }

    #[cfg(unix)]
    fn read_at(&self, _io: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(&self.file, buf, offset)
    }

    #[cfg(windows)]
    fn read_at(&self, _io: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_read(&self.file, buf, offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: NFR-RES-1
    #[test]
    fn blocking_is_refused_on_the_ui_thread_in_debug_builds() {
        let ui = std::thread::spawn(|| {
            let _allowed = IoCtx::for_background_thread();
            mark_ui_thread();
            let _refused = IoCtx::for_background_thread();
        });
        assert_eq!(ui.join().is_err(), cfg!(debug_assertions));
        // Other threads still may.
        let _allowed = IoCtx::for_background_thread();
    }

    // covers: FR-OPEN-5
    #[test]
    fn refuses_directories_and_missing_files() {
        let io = IoCtx::for_background_thread();
        let dir = std::env::temp_dir();
        let err = OsFile::open(&io, &dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::IsADirectory);
        let err = OsFile::open(&io, &dir.join("otworz-no-such-file")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn reads_at_offsets_and_reports_a_short_file() {
        let io = IoCtx::for_background_thread();
        let me = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
        let expected = std::fs::read(&me).unwrap();
        let file = OsFile::open(&io, &me).unwrap();
        assert_eq!(file.size(), expected.len() as u64);
        let mut buf = [0; 100];
        file.read_exact_at(&io, 50, &mut buf).unwrap();
        assert_eq!(buf, expected[50..150]);
        let err = file
            .read_exact_at(&io, file.size() - 10, &mut buf)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    // covers: FR-OPEN-6
    #[cfg(unix)]
    #[test]
    fn stamps_see_through_links_and_notice_changes() {
        let io = IoCtx::for_background_thread();
        let dir = std::env::temp_dir().join(format!("otworz-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [file, hard, soft, other] = ["file", "hard", "soft", "other"].map(|n| dir.join(n));
        for link in [&hard, &soft] {
            let _ = std::fs::remove_file(link);
        }
        std::fs::write(&file, "one").unwrap();
        std::fs::write(&other, "one").unwrap();
        std::fs::hard_link(&file, &hard).unwrap();
        std::os::unix::fs::symlink(&file, &soft).unwrap();

        let opened = OsFile::open(&io, &file).unwrap();
        assert_eq!(*opened.stamp(), Stamp::of(&io, &hard).unwrap());
        assert_eq!(*opened.stamp(), Stamp::of(&io, &soft).unwrap());
        assert_ne!(opened.stamp().id, Stamp::of(&io, &other).unwrap().id);

        std::fs::write(&file, "longer").unwrap();
        let now = Stamp::of(&io, &file).unwrap();
        assert_eq!(now.id, opened.stamp().id);
        assert_ne!(now, *opened.stamp());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // covers: FR-OPEN-6
    #[cfg(windows)]
    #[test]
    fn hard_links_share_the_windows_file_id_and_copies_do_not() {
        let io = IoCtx::for_background_thread();
        let dir = std::env::temp_dir().join(format!("otworz-file-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let [file, hard, copy] = ["file", "hard", "copy"].map(|n| dir.join(n));
        std::fs::write(&file, "one").unwrap();
        std::fs::hard_link(&file, &hard).unwrap();
        std::fs::copy(&file, &copy).unwrap();

        let opened = OsFile::open(&io, &file).unwrap();
        assert!(
            matches!(opened.stamp().id.0, windows_id::Id::File { .. }),
            "NTFS has file IDs: {:?}",
            opened.stamp().id
        );
        assert_eq!(*opened.stamp(), Stamp::of(&io, &hard).unwrap());
        assert_eq!(FileId::of_link(&hard).unwrap(), opened.stamp().id);
        assert_ne!(opened.stamp().id, Stamp::of(&io, &copy).unwrap().id);
        let (_, links) = Stamp::with_links(&io, &file).unwrap();
        assert_eq!(links, 2);
        let (_, links) = Stamp::with_links(&io, &copy).unwrap();
        assert_eq!(links, 1);

        std::fs::write(&file, "longer").unwrap();
        let now = Stamp::of(&io, &hard).unwrap();
        assert_eq!(now.id, opened.stamp().id);
        assert_ne!(now, *opened.stamp());
        // As with `std::fs::metadata`, a folder has a stamp too.
        assert_ne!(Stamp::of(&io, &dir).unwrap().id, now.id);
        drop(opened);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

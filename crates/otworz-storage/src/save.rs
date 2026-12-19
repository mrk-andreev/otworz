//! Writing a document to disk (ADR-0011).
//!
//! [`replace`] is the normal way: a new file takes the place of the old one in one step,
//! so a failure at any point leaves the old file as it was. [`overwrite`] changes the
//! existing file, after the user has confirmed the risk.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crate::{FileId, IoCtx, Stamp};

/// Why a file cannot be replaced without asking the user (FR-SAVE-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// It is not the file that was opened or saved last, or has other content.
    Changed,
    /// There is no file any more.
    Deleted,
    /// Other names for the same file would keep the old content.
    HardLinks,
    /// There seems to be too little room for the new file. This can be wrong (ADR-0016).
    NoSpace {
        needed: u64,
        available: u64,
        /// There is a file that could be overwritten instead.
        exists: bool,
    },
}

/// What must be at a path for a new file to go there without asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expected {
    /// Whatever it is, the user has just chosen this path.
    Anything,
    Nothing,
    File(Stamp),
}

#[derive(Debug)]
pub enum SaveError {
    /// Nothing was written.
    Conflict(Conflict),
    /// The new file is in place, but a power loss now could bring the old one back.
    NotDurable(Stamp, io::Error),
    /// With [`replace`], the old file is as it was.
    Io(io::Error),
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Writes a new file with `write` and puts it at `path`, through a symlink if `path` is
/// one. `needed` is the size of the new file, or `None` to not look for free space.
pub fn replace(
    io: &IoCtx,
    path: &Path,
    expected: &Expected,
    needed: Option<u64>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<Stamp, SaveError> {
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        // A symlink that leads nowhere would be replaced by a file. Better not.
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => path.to_owned(),
        Err(e) => return Err(e.into()),
    };
    check(io, &target, expected)?;
    if let Some(needed) = needed
        && let Some(available) = available_space(&target)
        && available < needed
    {
        return Err(SaveError::Conflict(Conflict::NoSpace {
            needed,
            available,
            exists: target.exists(),
        }));
    }
    let (mut file, temporary) = create_beside(&target)?;
    let result: Result<(), SaveError> = (|| {
        write(&mut file)?;
        if let Ok(old) = std::fs::metadata(&target) {
            ignore_unsupported(file.set_permissions(old.permissions()))?;
            copy_xattrs(&target, &file);
        } else {
            ignore_unsupported(make_public(&file))?;
        }
        // On macOS this is F_FULLFSYNC.
        file.sync_all()?;
        // Writing can take minutes. Do not replace what appeared meanwhile.
        check(io, &target, expected)?;
        std::fs::rename(&temporary, &target)?;
        Ok(())
    })();
    if let Err(e) = result {
        drop(file);
        // The error that matters is the first one.
        let _ = std::fs::remove_file(&temporary);
        return Err(e);
    }
    let stamp = Stamp::of_open(&file, &target)?;
    // On FAT and exFAT the file ID comes from the directory entry, which the rename has
    // just changed. So on Windows it is read from the new name, as later checks read it.
    #[cfg(windows)]
    let stamp = Stamp {
        id: FileId::of_link(&target)?,
        ..stamp
    };
    match sync_directory(&target) {
        Ok(()) => Ok(stamp),
        Err(e) => Err(SaveError::NotDurable(stamp, e)),
    }
}

/// Changes the file at `path` itself, which keeps its identity and its hard links.
/// `write` gets the file opened for reading and writing.
///
/// A failure midway leaves a damaged file.
pub fn overwrite(
    _io: &IoCtx,
    path: &Path,
    write: impl FnOnce(&mut File, &Stamp) -> io::Result<()>,
) -> io::Result<Stamp> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let stamp = Stamp::of_open(&file, path)?;
    write(&mut file, &stamp)?;
    file.sync_all()?;
    Stamp::of_open(&file, path)
}

/// What an in-place save writes into: the open file, or in tests a simulated one that
/// fails on purpose (docs/testing.md §5).
pub trait Target {
    /// Writes all of `bytes` at `offset`, or fails having written any part of them.
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()>;
    /// Like `ftruncate`: a longer file has a hole at the end, which takes no space yet.
    fn set_len(&mut self, len: u64) -> io::Result<()>;
    /// Makes everything written so far durable.
    fn sync_all(&mut self) -> io::Result<()>;
}

impl Target for File {
    #[cfg(unix)]
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        std::os::unix::fs::FileExt::write_all_at(self, bytes, offset)
    }

    #[cfg(windows)]
    fn write_at(&mut self, offset: u64, mut bytes: &[u8]) -> io::Result<()> {
        let mut at = offset;
        while !bytes.is_empty() {
            match std::os::windows::fs::FileExt::seek_write(self, bytes, at) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    bytes = &bytes[n..];
                    at += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        File::set_len(self, len)
    }

    /// On macOS this is `F_FULLFSYNC`.
    fn sync_all(&mut self) -> io::Result<()> {
        File::sync_all(self)
    }
}

fn check(io: &IoCtx, target: &Path, expected: &Expected) -> Result<(), SaveError> {
    let meta = match std::fs::metadata(target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return match expected {
                Expected::File(_) => Err(SaveError::Conflict(Conflict::Deleted)),
                Expected::Anything | Expected::Nothing => Ok(()),
            };
        }
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file").into());
    }
    let (stamp, links) = Stamp::with_links(io, target)?;
    let same = match expected {
        Expected::Anything => true,
        Expected::Nothing => false,
        Expected::File(expected) => stamp == *expected,
    };
    if !same {
        return Err(SaveError::Conflict(Conflict::Changed));
    }
    if links > 1 {
        return Err(SaveError::Conflict(Conflict::HardLinks));
    }
    if meta.permissions().readonly() {
        // Replacing it would work, against the wish of whoever protected it.
        return Err(
            io::Error::new(io::ErrorKind::PermissionDenied, "the file is read-only").into(),
        );
    }
    Ok(())
}

/// Space that the user can still use where `target` is, or `None` if nobody knows.
#[cfg(unix)]
fn available_space(target: &Path) -> Option<u64> {
    // On macOS `statvfs` counts blocks in 32 bits, which is too little for 16 TB.
    #[cfg(target_os = "macos")]
    let (total, available, block) = {
        let found = rustix::fs::statfs(directory_of(target)).ok()?;
        (found.f_blocks, found.f_bavail, u64::from(found.f_bsize))
    };
    #[cfg(not(target_os = "macos"))]
    let (total, available, block) = {
        let found = rustix::fs::statvfs(directory_of(target)).ok()?;
        (found.f_blocks, found.f_bavail, found.f_frsize)
    };
    // Filesystems without a real size report nothing at all.
    (total > 0).then(|| available.saturating_mul(block))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn available_space(target: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let directory: Vec<u16> = directory_of(target)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let (mut available, mut total) = (0, 0);
    // SAFETY: `directory` ends with a NUL and outlives the call. The two out-pointers
    // point to u64s on the stack; the third may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            directory.as_ptr(),
            &raw mut available,
            &raw mut total,
            std::ptr::null_mut(),
        )
    };
    // Filesystems without a real size report nothing at all.
    (ok != 0 && total > 0).then_some(available)
}

#[cfg(not(any(unix, windows)))]
fn available_space(_: &Path) -> Option<u64> {
    None
}

fn directory_of(target: &Path) -> &Path {
    match target.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory,
        _ => Path::new("."),
    }
}

/// A new file that only the user can read, until it has its final permissions.
///
/// It stays locked while it is open. So a file with such a name that is not locked is left
/// from a process that was killed, and is removed: it can be as large as the document.
fn create_beside(target: &Path) -> io::Result<(File, PathBuf)> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file name"))?;
    for n in 0..100 {
        let mut temporary = OsString::from(".");
        // Names can be 255 bytes long, and this one must be too.
        temporary.push(if name.len() < 200 {
            name
        } else {
            "long-name".as_ref()
        });
        // The same names every time, so that leftovers are found without listing the
        // directory, which can be huge.
        temporary.push(format!(".otworz-save-{n}"));
        let temporary = target.with_file_name(temporary);
        remove_abandoned(&temporary);
        match new_file(&temporary) {
            // Another process can take it for abandoned before it is locked.
            Ok(file) if is_locked_by_us(&file, &temporary)? => return Ok((file, temporary)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Locks a file that was just created. Returns `false` if another process was faster and
/// is removing it. Only whoever holds the lock removes or renames it, so after this it
/// stays at `path`.
fn is_locked_by_us(file: &File, path: &Path) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => is_at(file, path),
        Err(TryLockError::WouldBlock) => Ok(false),
        // Where locks do not work, nobody removes it either.
        Err(TryLockError::Error(_)) => Ok(true),
    }
}

/// Removes what a killed process has left. Failing to is no reason not to save.
fn remove_abandoned(path: &Path) {
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
        return;
    };
    if file.try_lock().is_ok() && is_at(&file, path).unwrap_or(false) {
        let _ = std::fs::remove_file(path);
    }
}

fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    match FileId::of_link(path) {
        Ok(there) => Ok(there == Stamp::of_open(file, path)?.id),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// New files get the usual permissions. The umask cannot be read without changing it, so
/// this uses the common default.
#[cfg(unix)]
fn make_public(file: &File) -> io::Result<()> {
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))
}

#[cfg(not(unix))]
fn make_public(_: &File) -> io::Result<()> {
    Ok(())
}

/// Makes the rename itself durable. Windows has no such call.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
pub(crate) fn sync_directory(_target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    match File::open(directory_of(_target))?.sync_all() {
        // Some network filesystems cannot do it. The file is in place already.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) => {}
        result => result?,
    }
    Ok(())
}

/// Best-effort preservation of extended attributes (xattrs) across atomic `replace`
/// (M5, ADR-0011). Bounded in count and size; unsupported filesystems (exFAT, FUSE, SMB)
/// or privileged namespaces are silently skipped so saves never fail because of xattrs.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn copy_xattrs(src: &Path, dst: &File) {
    use rustix::fs::{XattrFlags, fsetxattr, getxattr, listxattr};

    const MAX_NAMES: usize = 64 << 10;
    const MAX_VALUE: usize = 64 << 10;
    const MAX_COUNT: usize = 256;

    let mut names_buf = vec![0u8; MAX_NAMES];
    let Ok(names_len) = listxattr(src, &mut names_buf) else {
        return;
    };
    let names = &names_buf[..names_len];
    let mut value_buf = vec![0u8; MAX_VALUE];
    for name in names
        .split(|&b| b == 0)
        .filter(|n| !n.is_empty())
        .take(MAX_COUNT)
    {
        #[cfg(target_os = "linux")]
        if name.starts_with(b"security.") || name.starts_with(b"system.") {
            continue;
        }
        if let Ok(val_len) = getxattr(src, name, &mut value_buf) {
            let _ = fsetxattr(dst, name, &value_buf[..val_len], XattrFlags::empty());
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn copy_xattrs(_src: &Path, _dst: &File) {}

/// Ignores `Unsupported` errors from filesystems (exFAT, FUSE, SMB) that do not implement
/// POSIX permissions, while propagating real failures (NFR-PORT-3).
fn ignore_unsupported(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(()),
        other => other,
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Relaxed);
            let dir = std::env::temp_dir().join(format!("otworz-save-{}-{n}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, content: &str) -> (PathBuf, Expected) {
            let path = self.0.join(name);
            std::fs::write(&path, content).unwrap();
            let stamp = Stamp::of(&io(), &path).unwrap();
            (path, Expected::File(stamp))
        }

        fn names(&self) -> Vec<String> {
            let entries = std::fs::read_dir(&self.0).unwrap();
            let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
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

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    // covers: FR-SAVE-2
    #[test]
    fn replaces_a_file_and_keeps_its_permissions() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o750)).unwrap();
        let stamp = replace(&io(), &path, &stamp, None, |f| f.write_all(b"new text")).unwrap();
        assert_eq!(read(&path), "new text");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(
            stamp,
            Stamp::of(&io(), &path).unwrap(),
            "can be saved again"
        );
        assert_eq!(dir.names(), ["a"]);
    }

    // covers: NFR-SEC-3
    #[test]
    fn the_temporary_file_is_private_until_it_is_in_place() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644)).unwrap();
        replace(&io(), &path, &stamp, None, |f| {
            let mode = f.metadata()?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "others cannot read what is being written");
            f.write_all(b"new")
        })
        .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    // covers: FR-SAVE-2, FR-SAVE-5, NFR-REL-1
    #[test]
    fn a_failure_leaves_the_file_and_no_rubbish() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        let result = replace(&io(), &path, &stamp, None, |f| {
            f.write_all(b"half")?;
            Err(io::ErrorKind::StorageFull.into())
        });
        assert!(matches!(result, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::StorageFull));
        assert_eq!(read(&path), "old");
        assert_eq!(dir.names(), ["a"]);
    }

    // covers: FR-SAVE-3, FR-SAVE-6, NFR-REL-3
    #[test]
    fn conflicts_are_found_before_and_after_writing() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        let changed = |result| matches!(result, Err(SaveError::Conflict(Conflict::Changed)));
        let result = replace(&io(), &path, &stamp, None, |f| {
            std::fs::write(&path, "by another program")?;
            f.write_all(b"mine")
        });
        assert!(changed(result));
        let never = |_: &mut File| -> io::Result<()> { panic!("must not write") };
        assert!(changed(replace(&io(), &path, &stamp, None, never)));
        assert_eq!(read(&path), "by another program");

        let (path, stamp) = dir.file("b", "old");
        std::fs::hard_link(&path, dir.0.join("c")).unwrap();
        let result = replace(&io(), &path, &stamp, None, never);
        assert!(matches!(
            result,
            Err(SaveError::Conflict(Conflict::HardLinks))
        ));
        std::fs::remove_file(&path).unwrap();
        let result = replace(&io(), &path, &stamp, None, never);
        assert!(matches!(
            result,
            Err(SaveError::Conflict(Conflict::Deleted))
        ));
        assert_eq!(dir.names(), ["a", "c"]);
    }

    // covers: FR-SAVE-3
    #[test]
    fn a_file_that_came_back_is_not_replaced() {
        let dir = Dir::new();
        let path = dir.0.join("a");
        let result = replace(&io(), &path, &Expected::Nothing, None, |f| {
            std::fs::write(&path, "back again")?;
            f.write_all(b"mine")
        });
        assert!(matches!(
            result,
            Err(SaveError::Conflict(Conflict::Changed))
        ));
        assert_eq!(read(&path), "back again");
        std::fs::remove_file(&path).unwrap();
        replace(&io(), &path, &Expected::Nothing, None, |f| {
            f.write_all(b"mine")
        })
        .unwrap();
        assert_eq!(read(&path), "mine");
    }

    // covers: FR-SAVE-2
    #[test]
    fn leftovers_of_killed_saves_are_removed_but_not_running_saves() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        let (left, _) = dir.file(".a.otworz-save-0", "half");
        replace(&io(), &path, &stamp, None, |f| {
            assert_eq!(dir.names(), [".a.otworz-save-0", "a"]);
            assert_eq!(read(&left), "", "a new file");
            // Another save of the same file at the same time.
            replace(&io(), &path, &stamp, None, |g| {
                assert_eq!(dir.names(), [".a.otworz-save-0", ".a.otworz-save-1", "a"]);
                g.write_all(b"second")?;
                Err(io::ErrorKind::StorageFull.into())
            })
            .unwrap_err();
            f.write_all(b"first")
        })
        .unwrap();
        assert_eq!(read(&path), "first");
        assert_eq!(dir.names(), ["a"]);

        // Something else with that name is left alone.
        let (other, stamp) = dir.file("b", "other");
        symlink(&other, dir.0.join(".a.otworz-save-0")).unwrap();
        replace(&io(), &path, &Expected::Anything, None, |f| {
            f.write_all(b"1")
        })
        .unwrap();
        assert_eq!(dir.names(), [".a.otworz-save-0", "a", "b"]);
        assert_eq!(Expected::File(Stamp::of(&io(), &other).unwrap()), stamp);
    }

    // covers: FR-SAVE-5
    #[test]
    fn looks_for_free_space_before_writing() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        let never = |_: &mut File| -> io::Result<()> { panic!("must not write") };
        let huge = Some(u64::MAX);
        let space = |result| match result {
            Err(SaveError::Conflict(Conflict::NoSpace {
                available, exists, ..
            })) => (available > 0, exists),
            other => panic!("{other:?}"),
        };
        let result = replace(&io(), &path, &stamp, huge, never);
        assert_eq!(space(result), (true, true));
        let result = replace(&io(), &dir.0.join("new"), &Expected::Nothing, huge, never);
        assert_eq!(space(result), (true, false));
        assert_eq!(dir.names(), ["a"]);
        replace(&io(), &path, &stamp, Some(3), |f| f.write_all(b"new")).unwrap();
        assert_eq!(read(&path), "new");
        assert_eq!(directory_of(Path::new("a")), Path::new("."));
    }

    // covers: FR-SAVE-1
    #[test]
    fn save_as_creates_or_replaces() {
        let dir = Dir::new();
        let path = dir.0.join("new");
        replace(&io(), &path, &Expected::Anything, None, |f| {
            f.write_all(b"1")
        })
        .unwrap();
        replace(&io(), &path, &Expected::Anything, None, |f| {
            f.write_all(b"2")
        })
        .unwrap();
        assert_eq!(read(&path), "2");
        let (path, _) = dir.file("protected", "old");
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o400)).unwrap();
        assert!(
            replace(&io(), &path, &Expected::Anything, None, |f| f
                .write_all(b"3"))
            .is_err()
        );
        assert_eq!(read(&path), "old");
        assert!(
            replace(&io(), &dir.0, &Expected::Anything, None, |f| f
                .write_all(b"4"))
            .is_err()
        );
    }

    // covers: FR-SAVE-4
    #[test]
    fn a_symlink_stays_one() {
        let dir = Dir::new();
        let (path, stamp) = dir.file("a", "old");
        let link = dir.0.join("link");
        symlink("a", &link).unwrap();
        replace(&io(), &link, &stamp, None, |f| f.write_all(b"new")).unwrap();
        assert!(link.is_symlink());
        assert_eq!(read(&path), "new");
        symlink("nowhere", dir.0.join("broken")).unwrap();
        assert!(
            replace(
                &io(),
                &dir.0.join("broken"),
                &Expected::Anything,
                None,
                |f| f.write_all(b"x")
            )
            .is_err()
        );
    }

    // covers: FR-SAVE-3
    #[test]
    fn overwriting_keeps_the_identity() {
        let dir = Dir::new();
        let (path, _) = dir.file("a", "old text");
        let stamp = Stamp::of(&io(), &path).unwrap();
        std::fs::hard_link(&path, dir.0.join("b")).unwrap();
        let after = overwrite(&io(), &path, |f, _| {
            Target::write_at(f, 0, b"new")?;
            Target::set_len(f, 3)
        });
        assert_eq!(after.unwrap().id, stamp.id);
        assert_eq!(read(&dir.0.join("b")), "new");
    }

    // covers: NFR-PORT-3
    #[test]
    fn portable_save_handles_unsupported_permissions_and_fallbacks() {
        // Filesystems like exFAT/SMB/FUSE may return Unsupported on chmod/set_permissions.
        assert!(
            ignore_unsupported(Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "not supported on exFAT"
            )))
            .is_ok()
        );
        assert!(
            ignore_unsupported(Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "denied"
            )))
            .is_err()
        );

        // Save As to a new path works without an existing target (object-storage/FUSE flow).
        let dir = Dir::new();
        let new_path = dir.0.join("saved-as.txt");
        let stamp = replace(&io(), &new_path, &Expected::Nothing, None, |f| {
            f.write_all(b"portable")
        })
        .unwrap();
        assert_eq!(read(&new_path), "portable");
        assert_eq!(stamp, Stamp::of(&io(), &new_path).unwrap());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn atomic_replace_preserves_extended_attributes() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};

        let dir = Dir::new();
        let (path, stamp) = dir.file("tagged.txt", "before");
        let attr = if cfg!(target_os = "macos") {
            "com.otworz.test"
        } else {
            "user.otworz_test"
        };
        if setxattr(&path, attr, b"keep-me", XattrFlags::empty()).is_err() {
            // Temp filesystem does not support xattrs (e.g. tmpfs without user_xattr).
            return;
        }
        replace(&io(), &path, &stamp, None, |f| f.write_all(b"after")).unwrap();
        assert_eq!(read(&path), "after");
        let mut buf = [0u8; 64];
        let n = getxattr(&path, attr, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"keep-me");
    }
}

#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use std::io::Write;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("otworz-save-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(dir).unwrap();
        let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    fn io() -> IoCtx {
        IoCtx::for_background_thread()
    }

    // The temporary file is found to be ours by its file ID, and the new file is
    // stamped after the rename. Both must hold for a second save to work.
    // covers: FR-SAVE-2, FR-OPEN-6
    #[test]
    fn a_saved_file_can_be_saved_again() {
        let dir = dir("again");
        let path = dir.join("a");
        std::fs::write(&path, "old").unwrap();
        let stamp = Expected::File(Stamp::of(&io(), &path).unwrap());
        let stamp = replace(&io(), &path, &stamp, None, |f| f.write_all(b"new")).unwrap();
        assert_eq!(stamp, Stamp::of(&io(), &path).unwrap());
        let stamp = Expected::File(stamp);
        replace(&io(), &path, &stamp, None, |f| f.write_all(b"newer")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "newer");
        assert_eq!(names(&dir), ["a"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // covers: FR-SAVE-3
    #[test]
    fn a_file_with_hard_links_is_not_replaced_without_asking() {
        let dir = dir("links");
        let (path, other) = (dir.join("a"), dir.join("b"));
        std::fs::write(&path, "old text").unwrap();
        std::fs::hard_link(&path, &other).unwrap();
        let stamp = Stamp::of(&io(), &path).unwrap();
        let never = |_: &mut File| -> io::Result<()> { panic!("must not write") };
        for expected in [Expected::File(stamp.clone()), Expected::Anything] {
            let result = replace(&io(), &path, &expected, None, never);
            assert!(
                matches!(result, Err(SaveError::Conflict(Conflict::HardLinks))),
                "{result:?}"
            );
        }
        assert_eq!(names(&dir), ["a", "b"]);

        // The confirmed override writes in place, which the other name sees.
        let after = overwrite(&io(), &path, |f, _| {
            Target::write_at(f, 0, b"new")?;
            Target::set_len(f, 3)
        });
        assert_eq!(after.unwrap().id, stamp.id);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

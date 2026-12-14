//! Looking into folders, for the path in the status bar (ADR-0019).

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::IoCtx;

/// Further entries are not read, so that a folder with millions of files costs no more.
pub const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, PartialEq, Eq)]
pub struct Folder {
    /// Folders first, then by name without regard to case.
    pub entries: Vec<Entry>,
    /// There are more than [`MAX_ENTRIES`].
    pub has_more: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    /// Also if it is a link to one.
    pub is_folder: bool,
}

pub fn list(io: &IoCtx, path: &Path) -> io::Result<Folder> {
    list_up_to(io, path, MAX_ENTRIES)
}

fn list_up_to(_io: &IoCtx, path: &Path, max: usize) -> io::Result<Folder> {
    let mut found = std::fs::read_dir(path)?;
    let mut entries = Vec::new();
    let mut has_more = false;
    while let Some(entry) = found.next().transpose()? {
        if entries.len() == max {
            has_more = true;
            break;
        }
        let is_folder = match entry.file_type() {
            Ok(kind) if kind.is_symlink() => entry.path().is_dir(),
            Ok(kind) => kind.is_dir(),
            Err(_) => false, // opening it will say why
        };
        let name = entry.file_name();
        entries.push(Entry { name, is_folder });
    }
    entries.sort_by_cached_key(|e| {
        let name = e.name.to_string_lossy().to_lowercase();
        (!e.is_folder, name, e.name.clone())
    });
    Ok(Folder { entries, has_more })
}

/// The path without `.` and `..`. Links are kept, because the user knows the file by that
/// name. Only `..` after a link needs a look at the disk: it leads to somewhere else than
/// the name suggests.
#[must_use]
pub fn tidy(_io: &IoCtx, path: &Path) -> PathBuf {
    // Leaves out `.`.
    let plain: PathBuf = path.components().collect();
    let (Some(parent), Some(name)) = (plain.parent(), plain.file_name()) else {
        return plain;
    };
    if !parent.components().any(|c| c == Component::ParentDir) {
        return plain;
    }
    match std::fs::canonicalize(parent) {
        Ok(parent) => parent.join(name),
        Err(_) => plain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let name = format!("otworz-folder-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(dir).unwrap())
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // covers: FR-UI-6
    #[test]
    fn folders_come_first_and_reading_is_bounded() {
        let (io, dir) = (IoCtx::for_background_thread(), TempDir::new("list"));
        for file in ["b.txt", "A.txt", ".hidden"] {
            std::fs::write(dir.0.join(file), "").unwrap();
        }
        std::fs::create_dir(dir.0.join("src")).unwrap();
        let names = |folder: &Folder| -> Vec<_> {
            let names = folder.entries.iter();
            names
                .map(|e| (e.name.to_str().unwrap().to_owned(), e.is_folder))
                .collect()
        };
        let all = list(&io, &dir.0).unwrap();
        assert!(!all.has_more);
        let expected = [
            ("src", true),
            (".hidden", false),
            ("A.txt", false),
            ("b.txt", false),
        ];
        assert_eq!(names(&all), expected.map(|(n, f)| (n.to_owned(), f)));
        let some = list_up_to(&io, &dir.0, 3).unwrap();
        assert_eq!((some.entries.len(), some.has_more), (3, true));
        assert!(!list_up_to(&io, &dir.0, 4).unwrap().has_more);
        assert!(list(&io, &dir.0.join("none")).is_err());
    }

    // covers: FR-UI-6
    #[cfg(unix)]
    #[test]
    fn paths_are_tidy_but_keep_links() {
        let (io, dir) = (IoCtx::for_background_thread(), TempDir::new("tidy"));
        std::fs::create_dir_all(dir.0.join("real/inner")).unwrap();
        std::os::unix::fs::symlink(dir.0.join("real/inner"), dir.0.join("link")).unwrap();
        let tidy = |path: &str| tidy(&io, &dir.0.join(path));
        assert_eq!(tidy("./link/./a"), dir.0.join("link/a"));
        assert_eq!(tidy("real/../a"), dir.0.join("a"));
        assert_eq!(
            tidy("link/../a"),
            dir.0.join("real/a"),
            "where the system goes"
        );
        assert!(
            list(&io, &dir.0).unwrap().entries[0].is_folder,
            "a link to a folder"
        );
    }
}

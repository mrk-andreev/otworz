//! File identity and hard links on Windows (FR-OPEN-6, FR-SAVE-3, ADR-0031).
//!
//! Which of the IDs Windows reports is used is plain code, so that it is tested on every
//! OS. Only the system calls are Windows-only.

// Elsewhere only the tests use the plain part.
#![cfg_attr(not(windows), allow(dead_code))]

/// What Windows says about an open file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Info {
    /// `dwVolumeSerialNumber` of `GetFileInformationByHandle`.
    pub volume: u32,
    /// `nFileIndexHigh` and `nFileIndexLow` of the same call.
    pub index: u64,
    /// `nNumberOfLinks` of the same call.
    pub links: u32,
    /// The volume serial number and 128-bit file ID of
    /// `GetFileInformationByHandleEx(FileIdInfo)`, where the filesystem answers it.
    pub wide: Option<(u64, [u8; 16])>,
}

impl Info {
    /// The volume and the file in it, or `None` if the filesystem gives no usable ID.
    ///
    /// The 128-bit ID comes first: ReFS, which Dev Drives use, has 128-bit IDs, and the
    /// 64-bit index is not guaranteed to be unique there. The index is the fallback for
    /// filesystems that do not answer `FileIdInfo`. Some network filesystems report 0
    /// for every file, and ReFS reports all ones (`FILE_INVALID_FILE_ID`) for an index
    /// that does not fit; taking those for IDs would make different files equal.
    pub fn id(&self) -> Option<(u64, u128)> {
        if let Some((volume, file)) = self.wide {
            let file = u128::from_le_bytes(file);
            if file != 0 && file != u128::MAX {
                return Some((volume, file));
            }
        }
        (self.index != 0 && self.index != u64::MAX)
            .then(|| (u64::from(self.volume), u128::from(self.index)))
    }
}

/// Tells files apart on Windows.
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Id {
    /// The volume serial number and the file ID. Hard links share it.
    File { volume: u64, file: u128 },
    /// The canonical path, where the filesystem has no usable file ID. It does not see
    /// through hard links, and it never equals a `File`, so a file that changes from one
    /// kind to the other looks changed: a question too many, never a missed change.
    Path(std::path::PathBuf),
}

/// Opens `path` to read its attributes only, through a final symlink if `follow`.
///
/// Share modes do not limit an open for attributes, so this works on files that other
/// programs hold open, and it keeps std's full share flags so that it blocks nobody
/// either. Directories open too, as with `std::fs::metadata`.
#[cfg(windows)]
pub(crate) fn open(path: &std::path::Path, follow: bool) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(flags)
        .open(path)
}

/// The identity and the number of hard links of an open file. `path` is where it was
/// opened, for filesystems without file IDs.
///
/// std's `Metadata` has these numbers only behind an unstable feature
/// (`windows_by_handle`).
#[cfg(windows)]
pub(crate) fn identify(file: &std::fs::File, path: &std::path::Path) -> std::io::Result<(Id, u32)> {
    let info = query(file)?;
    let id = match info.id() {
        Some((volume, file)) => Id::File { volume, file },
        None => Id::Path(std::fs::canonicalize(path)?),
    };
    Ok((id, info.links))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn query(file: &std::fs::File) -> std::io::Result<Info> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let handle = file.as_raw_handle();
    let mut narrow = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` stays open while `file` is borrowed, and the call writes one
    // BY_HANDLE_FILE_INFORMATION into `narrow`.
    if unsafe { GetFileInformationByHandle(handle, &raw mut narrow) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut wide = FILE_ID_INFO::default();
    // SAFETY: as above. The buffer is `wide`, and the size given is its size, which is
    // what FileIdInfo writes.
    let answered = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut wide).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0;
    Ok(Info {
        volume: narrow.dwVolumeSerialNumber,
        index: u64::from(narrow.nFileIndexHigh) << 32 | u64::from(narrow.nFileIndexLow),
        links: narrow.nNumberOfLinks,
        wide: answered.then_some((wide.VolumeSerialNumber, wide.FileId.Identifier)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(index: u64, wide: Option<u128>) -> Info {
        Info {
            volume: 7,
            index,
            links: 1,
            wide: wide.map(|id| (9, id.to_le_bytes())),
        }
    }

    // covers: FR-OPEN-6
    #[test]
    fn the_128_bit_id_wins_and_unusable_ids_are_not_ids() {
        assert_eq!(info(5, Some(6)).id(), Some((9, 6)));
        assert_eq!(info(5, Some(1 << 100)).id(), Some((9, 1 << 100)));
        // A filesystem without FileIdInfo, or with nothing in it.
        assert_eq!(info(5, None).id(), Some((7, 5)));
        assert_eq!(info(5, Some(0)).id(), Some((7, 5)));
        assert_eq!(info(5, Some(u128::MAX)).id(), Some((7, 5)));
        // No ID at all: the caller falls back to the path.
        assert_eq!(info(0, None).id(), None);
        assert_eq!(info(u64::MAX, Some(0)).id(), None);
    }
}

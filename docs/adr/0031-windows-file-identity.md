# ADR-0031: File identity and hard links on Windows

- Status: Proposed (2026-12-18). Written and checked with clippy for
  `x86_64-pc-windows-msvc`; not yet run on Windows.
- Date: 2026-12-18
- Validation: the Windows-only tests
  `hard_links_share_the_windows_file_id_and_copies_do_not` in
  `crates/otworz-storage/src/lib.rs`, and `a_saved_file_can_be_saved_again` and
  `a_file_with_hard_links_is_not_replaced_without_asking` in
  `crates/otworz-storage/src/save.rs`. The choice between IDs is tested on every OS
  in `crates/otworz-storage/src/windows_id.rs`.

## Context

FR-OPEN-6 compares files by (device, inode) "or the Windows file ID, not by path", and
architecture.md §10 names "volume serial + 128-bit file ID" for Windows. FR-SAVE-3 and
ADR-0011 ask before saving a file with more than one hard link. Until now, Windows used
the canonical path as the identity, which does not see through hard links, and did not
look at hard links at all. std's `Metadata` has the volume serial number, file index
and link count only behind the unstable `windows_by_handle` feature.

Windows offers two IDs for an open file:

- `GetFileInformationByHandle`: a 32-bit volume serial number, a 64-bit file index and
  `nNumberOfLinks`. On ReFS, which Dev Drives use, the 64-bit index is not guaranteed
  to be unique.
- `GetFileInformationByHandleEx(FileIdInfo)`: a 64-bit volume serial number and a
  128-bit file ID. Not every filesystem answers it.

Some network filesystems report 0 as the index of every file, and ReFS reports
`FILE_INVALID_FILE_ID` (all ones) for an index that does not fit in 64 bits. FAT and
exFAT derive the ID from the directory entry, so a rename can change it.

## Decision

- Both calls are made on a handle opened for attributes only, with std's full share
  flags (`windows-sys`, already allowed in `otworz-storage`).
- The identity is the volume serial number and 128-bit ID of `FileIdInfo`. Where that
  call fails, or gives 0 or all ones, the 32-bit serial and 64-bit index are used.
  Where those are 0 or all ones too, the canonical path is the identity, as before.
- An identity of one kind never equals one of another kind. If a file seems to change
  kind, it looks changed: Otworz asks once too often, and never misses a change.
- `nNumberOfLinks` > 1 gives `Conflict::HardLinks`, as `nlink` does on Unix.
- After the rename of an atomic save, the new file's ID is read from its name, not
  from the handle that wrote it, because of FAT and exFAT.

## Alternatives considered

- **64-bit index only** (as the `same-file` crate and Go's `os.SameFile` do): one call
  fewer, but different files on ReFS could compare equal, and FR-OPEN-6 would then show
  the wrong tab.
- **128-bit ID only**: no answer on filesystems without `FileIdInfo`, so those files
  could not be opened or saved.
- **Keep the canonical path**: misses hard links (FR-OPEN-6) and cannot detect a file
  replaced under the same name by the identity alone.

## Consequences

- Two system calls per stamp on Windows instead of one `stat`. Stamps are taken on
  open, on focus and on save, not per frame.
- Nothing has run on Windows yet. The tests above, ReFS (Dev Drive), FAT and exFAT on
  removable drives, and SMB shares must be tried before this is Accepted.

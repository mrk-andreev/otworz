# ADR-0016: Ask for free space with `rustix`, and treat it as a hint

- Status: Accepted
- Date: 2026-12-14

## Context

FR-SAVE-5 requires a check for free space before saving, and ADR-0011 makes too little
space one of the reasons to offer an in-place override. Rust's standard library cannot
ask for free space, and core crates must not get a new dependency without an ADR
(CLAUDE.md, rule 7).

The answer of the system is also not exact:

- macOS can free purgeable space (local snapshots, caches) when it is needed, and does not
  count it as available.
- Compressing and sparse filesystems need less than the size of the document.
- Quotas can allow less than is free, and other programs write at the same time.
- Some network and FUSE filesystems report zero blocks or an error.

## Decision

- `otworz-storage` depends on **`rustix`** (feature `fs`) on Unix. It calls `statfs` on
  macOS, where the block counts of `statvfs` have only 32 bits, and `statvfs` elsewhere.
- Before an atomic save, the size of the document is compared with the space available
  to the user on the filesystem of the target. If it is too small, nothing is written and
  the user is asked: *Save as*, *Try anyway*, *Overwrite* (in place, ADR-0011) or *Cancel*.
- *Try anyway* is safe. If the disk does get full, the original is intact and the
  temporary file is removed.
- If the space is unknown (an error, or a filesystem that reports no blocks at all), the
  save goes ahead.
- An in-place override has no separate check. It first extends the file to its new
  length by writing, and takes that back if the disk is full. That is more reliable than
  a number.
- **Windows** has no check yet. It needs `GetDiskFreeSpaceExW` from `windows-sys`, which
  this ADR also allows, and follows when the Windows build is tried for the first time.
  Until then a full disk is noticed while writing, with the same guarantee.

## Alternatives considered

- **`libc`:** the same calls, but with `unsafe` code of our own.
- **A crate that covers all three systems** (such as `fs4` or `sysinfo`): another
  dependency in the tree, for one call on Windows. Not examined further.
- **No check:** safe too, since a full disk leaves the original intact. But the user
  would learn about it only after minutes of writing a large file.
- **Refusing to save:** wrong whenever the number is.

## Consequences

- `rustix` is in the dependency tree of the app already, so nothing new is downloaded or
  built. It becomes part of the core, and the allow-list in `cargo xtask check-deps` names
  it instead of `libc`.
- On copy-on-write filesystems an in-place override can still run out of space midway,
  when the old blocks belong to a snapshot or a clone. The confirmation says that a full
  disk can damage the file.

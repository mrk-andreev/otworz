# ADR-0011: Save strategies: atomic by default, confirmed in-place override

- Status: Accepted, with the per-filesystem capability table pending spike S5.
  Revised on 2026-12-13 to record product decisions D-3 and D-7.
- Date: 2026-12-13

## Context

- The piece-tree model (ADR-0004) means a save writes every byte.
- An atomic replace (temp file plus rename) is crash-safe. However, it changes the
  file's identity, which breaks hard links and `tail -f` readers, and it needs free
  space equal to the whole file.
- An in-place write keeps the file's identity and needs only the growth in size, but a
  crash, power loss or full disk midway corrupts the file.
- Some filesystems cannot rename or write randomly (object-storage FUSE).

Product decisions (requirements.md §10):

- **D-3:** when the file changed on disk or has hard links, *always notify*. A
  confirmed override writes **in place, with no backup**.
- **D-7:** if the original was modified in place, so the document may mix old and new
  bytes, warn explicitly and still allow the override.

## Decision

**Strategy A, atomic replace (normal saves):** used when the target is unchanged
since open or the last save, has one link, and has enough free space.

1. Create a temp file beside the target with `O_EXCL` and mode 0600.
2. Stream the snapshot into it.
3. Flush it: `fsync`, `F_FULLFSYNC` on macOS, or `FlushFileBuffers`.
4. Copy the metadata: mode, owner where permitted, xattrs, ACLs.
5. Re-verify the target's identity.
6. Rename over the target: `rename`, or `ReplaceFileW` on Windows.
7. Flush the parent directory.
8. Re-root the document on the new file.

**Strategy B, in-place override.** It runs only after the user confirms in a dialog
that states the corruption risk. It is triggered when any of these hold:

- the target changed externally;
- the target has more than one hard link;
- there is not enough free space for Strategy A.

Steps:

1. Preflight: free space ≥ the growth in size.
2. Open the target for writing. Unedited content is read through the document's
   existing handle.
3. Write in a safe order:
   - content shifting right: back-to-front from the end;
   - content shifting left: front-to-back;
   - overlapping regions: through a bounded buffer.
   This guarantees that no byte still to be read has been overwritten.
4. Truncate or extend to the final length, then flush.
5. Update the stored identity and fingerprint.

There is no backup copy (D-3). If the original was changed in place by another
program, the dialog also warns that the result may contain that program's bytes in
regions Otworz never read (D-7).

**Strategy C, save-as only:** used where the capability probe shows that neither A nor
B is possible, for example mountpoint-s3.

**Size:** above 4 GiB, every strategy shows its estimated time and space needs before
starting.

## Alternatives considered

- **Always atomic:** safest, but breaks hard links and log readers, and fails without
  free space equal to the file size. It was rejected by the D-3 decision for overrides.
- **In-place with an automatic backup copy:** offered and rejected (D-3). It needs as
  much space and time as an atomic save.
- **Write-ahead journal plus in-place:** safe, but needs to journal the overwritten
  data, and it is complex.

## Consequences

- Normal saves stay crash-safe. Overrides are fast and keep identity, but carry a
  risk the user has accepted.
- The write-ordering logic is subtle. It is covered by property tests against a fresh
  write and by SimStorage crash-point tests (testing.md §6).

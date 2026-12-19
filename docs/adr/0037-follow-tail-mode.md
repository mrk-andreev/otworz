# ADR-0037: Following a growing log file (tail mode)

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: unit tests in `otworz-editor` / `otworz-app` covering append growth,
  truncation, rotation, and scroll-away pause, tagged `// covers: FR-SAVE-8`.

## Context

`FR-SAVE-8` (moved into the MVP by ADR-0034) requires detecting append-only growth of a
file (such as a live log) and following it in a tail mode where the view stays at the
end as bytes arrive, while distinguishing truncation and log rotation from append-only
growth.

Otworz deliberately avoids OS file watchers for every open file in the MVP (architecture
§6.7) and forbids blocking I/O on the UI thread (rule 1). Tail mode is opt-in per tab, so
polling that single file on its existing background session thread is cheap, portable
across local and network filesystems (NFS, SMB, FUSE), and needs no new dependencies.

## Decision

1. **Per-tab toggle (`View › Follow Tail`).**
   - Tail mode is off by default and toggled per active tab via `View › Follow Tail`.
   - Enabling it jumps the view to the end of the file (`Navigator::end()`) and starts
     polling that file on its background session thread.
2. **Polling and change classification (on the background `IoCtx` thread).**
   - While tail mode is active, the session thread polls `OsFile::stat` (or `Stamp`) at a
     bounded interval (default 250 ms; configurable/triggerable in tests without `sleep`
     via an explicit poll trigger).
   - Comparing the new `Stamp` against the open file's `Stamp`:
     - **Same file identity (`same_file`) and `new_size > old_size`:** append-only growth.
       The document extends its original file handle's visible size (or reopens cleanly
       if unmodified, keeping the page cache and index up to `old_size`) and delivers a
       new viewport at the end of the file.
     - **Same file identity and `new_size < old_size`:** truncation. Tail mode reports
       `"file was truncated"` in the status bar and reloads from the new size (when
       unmodified) or pauses and asks (when modified).
     - **Different file identity (`!same_file`, e.g. log rotation) or `NotFound`:**
       rotation. Tail mode reports `"file was rotated"` (or `"file was removed"`) in the
       status bar and stops silently replacing bytes; if a new file exists at the path and
       the buffer is unmodified, the user can reload (F5) or toggle Follow Tail again.
3. **User scrolling and editing.**
   - If the user scrolls up away from the bottom while tail mode is on, auto-scrolling to
     the end pauses (so reading earlier lines is never yanked away) and resumes when the
     user scrolls back to the end or re-enables Follow Tail.
   - If the buffer has unsaved edits, tail mode never overwrites or discards them; it
     pauses and shows the standard external-change notice.

## Consequences

- Works identically on macOS, Linux, Windows, and network filesystems without `notify`
  or kqueue/inotify fd limits.
- Zero UI-thread I/O; zero extra memory growth while following multi-gigabyte logs.

## Alternatives considered

- **OS file watchers (`notify` crate).** Adds a dependency, behaves inconsistently on NFS,
  SMB and FUSE, and is deferred to M5.
- **Unconditionally reload the whole file on every append.** Drops the page cache and
  sparse line index on every tick; instead, unmodified append growth preserves prior
  blocks and only reads the new tail.

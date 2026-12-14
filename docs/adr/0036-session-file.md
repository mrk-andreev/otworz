# ADR-0036: Session file for reopening the last session's tabs

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: unit tests for parsing, writing and missing-file handling, plus UI tests
  tagged `// covers: FR-UI-15`.

## Context

`FR-UI-15` (added to the MVP by ADR-0034) requires that starting Otworz without file
paths reopens the tabs of the last session with their caret positions, from a file kept
next to `settings.toml`, skipping missing files with a note.

Rule 1 forbids blocking I/O on the UI thread, and rule 4 requires bounded files and
lists. `recent.rs` already solves the same problem for `recent-files` using
`user_data::read`, a background `Saver`, and atomic write-through-temp-file.

## Decision

1. **Location and bounds.**
   - Stored in `<user_data>/session` next to `settings.toml` and `recent-files`.
   - Maximum file size read: `256 KiB`. Maximum tabs saved: `64`.
2. **Format.**
   - Plain line-oriented UTF-8 text with `#` header comments, one tab per line:
     - First non-comment line (optional): `active = <index>` (0-based active tab index).
     - Each subsequent line: `<caret_offset>\t<percent-or-raw-path>` — specifically
       `<u64 byte offset>\t<path bytes>` (on Unix raw bytes as in `recent-files`,
       skipping paths containing `\n`, `\r`, or `\0`; untitled tabs are omitted because
       unsaved untitled drafts are already recovered by the crash journal of ADR-0025).
   - Malformed lines are skipped; an unreadable file is reported and never overwritten.
3. **When it is read and written.**
   - Read on a background thread (`IoCtx`) before the first window opens when Otworz is
     started without paths (waiting briefly, like `settings.rs`, so the tabs open cleanly).
   - Saved asynchronously via `user_data::Saver` whenever tabs open, close, reorder, or
     activate, and flushed on quit (bounded by the same 1 s quit wait as settings/recent).
   - When restoring, files that no longer exist (checked on the background open thread,
     never on the UI thread) are skipped and reported in a single status note (e.g.,
     `"skipped N missing file(s) from the last session"`).

## Consequences

- Reopening without paths restores the previous workspace with caret byte offsets,
  without blocking the UI thread.
- Existing tests and CLI invocations with explicit file paths are unaffected.

## Alternatives considered

- **TOML or JSON with serde.** Adds a dependency or parser complexity and cannot
  represent arbitrary non-UTF-8 Unix paths cleanly.
- **Store session inside `settings.toml`.** Mixes user-edited preferences with
  machine-written runtime state.

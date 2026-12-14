# ADR-0025: A crash journal of pieces and inserted bytes

- Status: Accepted (the user asked to go ahead with the crash journal, 2026-12-17).
  The record kinds and part sources are extended by ADR-0028 (format version 2).
- Date: 2026-12-17
- Validation:
  - `otworz-text` (`edits_match_the_reference`): the parts of any edited document,
    put back on the original, give the same bytes (against the `Vec<u8>` model).
  - `otworz-editor::journal` tests:
    - after random edits, undos and saves, the journal gives back the model;
    - a journal torn at any byte gives back a state that was written, or none;
    - a damaged checksum ends the journal;
    - a changed file is noticed;
    - the file stays small, and goes when nothing is unsaved;
    - too much copied text is reported.
  - `otworz-storage::journal` tests: journals are private and locked while open, and
    are replaced in one step.
  - UI tests in `crates/otworz-app/src/pane/tests.rs`: a session that ends as a crash
    would leaves a journal, and opening the file again brings the changes back.
    Saving, or undoing to the saved version, removes the journal. A changed file
    is not touched, and an untitled document comes back in a tab of its own.
  - By hand on macOS, 2026-12-17, with the debug build and its own home folder:
    - a journal written by a separate script in this format was picked up at start
      and taken over;
    - after `kill -9`, the journal it left described the same text, with mode 0600;
    - the next start recovered it again, and the file itself was not touched.

    Typing in the real window before the kill has not been tried.

## Context

Single instance (ADR-0014) means that one crash closes every window, and every unsaved
change is lost (risk R-13). FR-SAVE-7 asks for a journal that makes unsaved changes
recoverable after a crash or a power loss, as long as the original is unchanged.
architecture.md §6.8 sketched an operation log. But undo and redo here do not replay
operations: they put back an older version of the piece tree (ADR-0004). So a log of
keystrokes would not describe the document after an undo.

## Decision

- **What is written.** The document is a file plus the add log, arranged by a list of
  pieces (ADR-0004). The journal holds the bytes appended to the add log, in order, and
  from time to time the piece list of the current version. That describes any version
  exactly, including one reached by undo, without knowing how the document got there.
  Selections, undo history and colours are not kept: after recovery, the caret is at
  the start.
- **After a save** the document goes on reading the file it opened, which is no longer
  at the path, so it is gone after a crash. From then on the journal is about the saved
  file:
  - its pieces of the old file are translated into ranges of the saved one;
  - bytes that the save left out but an undo brought back are copied into the journal,
    at most 64 MiB of them. Beyond that, the user is told that the changes are not safe
    from a crash until they save.
- **Where.** `<user data folder>/journals/` (ADR-0022): one file per document that has
  unsaved changes, readable by the user only (NFR-SEC-3). If Otworz creates the folder, only
  the user can read it too. Untitled documents are journalled too, under their tab's name.
- **Format.** `OTWZJRNL`, then records. Each record is a kind (1 byte), a payload length
  (u32), the payload, and an FNV-1a 64-bit checksum of the three. All numbers are
  little-endian. The kinds are:
  1. header:
     - the format version (u16);
     - whether it is untitled;
     - the path as the system has it (bytes on Unix, UTF-16 on Windows);
     - for a file, its identity: size, modification time, and a fingerprint of the
       size and the first and last 64 KiB.
  2. inserted bytes, with the offset in the add log where they start;
  3. state: the pieces, each a source (file, inserted or copied), a start and a
     length;
  4. copied bytes, with their offset among the copied bytes.

  Reading stops at the first record that is short, has a wrong checksum or does not
  continue what came before. The last complete state wins. A journal over 1 GiB is not
  read.
- **When.** Writing happens on the thread that owns the document, when it has nothing
  else to do, at most once a second, and while there are unsaved changes. Each write is
  flushed (`F_FULLFSYNC` on macOS, as for saves). A power loss can thus cost about the
  last second of typing. When the file is more than twice as large as what it describes
  (plus 1 MiB), it is written again to a new file, which then takes its place by a
  rename.
- **Removal.** The journal is removed:
  - when the document has no unsaved changes any more, because it was saved or undone
    to the saved version;
  - when its tab closes, because the user saved or gave up the changes.

  Quitting closes all tabs this way and waits up to two seconds for the journals to go.
  If the storage does not answer in that time, a journal stays and is offered again at
  the next start.
- **Locking.** A journal is locked while its document is open. A journal that nobody
  holds was left by a process that ended without removing it.
- **Recovery.**
  - When a file is opened and a leftover journal names the same path, the journal's
    identity is compared with the file. Reading the file for the fingerprint happens
    only then.
  - If they match, the last state is applied: the tab opens with the changes, marked
    as not saved, and says that they are back. The old journal is removed once the new
    one has been written.
  - If they do not match, nothing is applied. The user is told where the journal is
    kept, and it stays.
  - At start, after the files asked for, Otworz opens the files of leftover journals
    that are unchanged, and untitled documents in tabs of their own. A file that has
    changed is reported only when the user opens it, so that it does not come back at
    every start.

## Alternatives considered

- **A log of edit operations** (architecture.md §6.8): smaller for typing, but it
  cannot describe undo or redo without logging versions, which is the piece list again.
- **Saving the whole document to a backup file:** as costly as a save, so far too
  slow for a large file every second.
- **Recovering only the edited regions when the original changed:** worth doing later.
  For now, the journal is kept, so that nothing is lost by waiting for it.

## Consequences

- A state costs 17 bytes per piece. After a million scattered edits that is about
  17 MB a second at most, written only while the user edits. Smaller states (only the
  pieces that changed) are possible later in the same format, with a new record kind.
- The journal can be as large as everything inserted (at most 256 MiB per document,
  `MAX_ADDED`) plus what was copied, and about twice that before it is rewritten.
- A crash during recovery leaves the old journal in place, so it can be tried again.
- The journal holds the user's text. It is never sent anywhere and is readable only by
  the user, like the document itself.
- Opening a file now lists the journals folder first: one directory read, and a header
  read for each leftover journal, before the first screen.

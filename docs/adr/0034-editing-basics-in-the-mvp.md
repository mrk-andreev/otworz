# ADR-0034: The editing basics of Notepad++ and Fleet in the MVP

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: each requirement below gets a test tagged `covers:`, and `cargo xtask
  trace` lists the ones still missing.

## Context

The MVP was defined as the smallest product that validates the riskiest assumptions of
the architecture, "not meant to be usable as a daily editor" (roadmap, M3 and M4). On
2026-12-18 the product owner compared Otworz with Notepad++ and Fleet, the editors its
users come from. File handling, search, saving, encodings and recovery are on par or
ahead. Basic editing is not: Enter does not keep the indentation, Tab replaces a
selection instead of indenting it, there are no line operations, no highlight of the
current line or the matching bracket, and tabs cannot be reordered or closed from a
menu. Users notice these in the first hour, and they would judge the architecture by
an editor that feels unfinished.

The comparison is in the conversation of 2026-12-18. What it says about Notepad++ and
Fleet is from memory, not checked against their current documentation: an assumption,
as competitive-analysis.md asks to label it.

## Decision

The MVP also covers the editing basics that Notepad++ and Fleet users expect in the
first hour. It is still not a full daily editor. These requirements are added or moved
into the MVP:

| Requirement | What | Needs its own ADR first |
|---|---|---|
| FR-EDIT-7 | Enter keeps the indentation of the line | |
| FR-EDIT-8 | Tab and Shift+Tab indent and outdent the selected lines; tab width and tabs or spaces are settings | |
| FR-EDIT-9 | Duplicate, delete and move lines; toggle a line comment | |
| FR-EDIT-10 | Copy and Cut with nothing selected take the whole line | |
| FR-EDIT-11 | Triple-click selects the line | |
| FR-VIEW-9 | Highlight of the current line, the matching bracket, and the other occurrences of the selected word near the screen | |
| FR-VIEW-10 | View › Show Whitespace shows spaces, tabs and line endings | |
| FR-ENC-8 | Convert the line endings, and convert to UTF-8, as one undoable edit | Yes: a whole-file transform, like ADR-0028 |
| FR-UI-13 | Tab menu (Close, Close Others, Close to the Right, Copy Path), drag to reorder, middle-click closes | |
| FR-UI-14 | The status bar shows the size of the selection | |
| FR-UI-15 | Starting without paths reopens the tabs of the last session | Yes: a session file on disk |
| FR-OPEN-9 | Dropping files on a window opens them as tabs (from FR-OPEN-2) | |
| FR-SAVE-8 | Follow a growing log file (tail mode), moved from Later | Yes: watching or polling one file, rotation |

They stay out of the MVP: whole-word search and multi-line patterns (FR-FIND-5),
multiple cursors and column selection (FR-EDIT-3), IME (FR-EDIT-5), desktop file
associations, and the power features of Notepad++ (bookmarks, folding, a minimap,
split view, case conversion, sorting, trimming whitespace, auto-closing brackets, word
completion, macros, printing). The non-goals of requirements §1 are unchanged: no find
in files, file tree, VCS, terminal or language servers.

Rules that bind the new features:

- **Everything stays local to the screen or bounded** (CLAUDE.md rule 4). Bracket
  matching and word highlights look only near the screen (a bounded reach), never
  through the file. Line operations on a selection of millions of lines are one edit
  each, bounded like Replace All.
- **Nothing normalizes silently** (ADR-0006). Converting line endings or encodings
  happens only when the user asks, as an undoable edit; Show Whitespace only shows.
- **The UI thread does no I/O** (rule 1). Session restore reads its file on a
  background thread, as the settings do (ADR-0022).

## Consequences

- The MVP definition in the roadmap changes, and 13 more MVP requirements are counted
  by `xtask trace` until each has a test.
- The MVP takes longer. Of the new work, the session file, file following and
  conversions need an ADR each before code; the rest are editor and UI changes inside
  the current architecture.
- "Following a growing log" leaves the list of ideas for after v1 (roadmap, future
  capabilities): it is now MVP scope.

## Alternatives considered

- **Keep the MVP as defined and do these in M6.** It validates the same assumptions
  sooner, but the first people to try Otworz would meet an editor that cannot indent.
- **Move everything from the comparison, multiple cursors and whole word included.**
  Rejected for now: multiple cursors change the selection model throughout the editor
  (FR-EDIT-3) and are the largest single item; they stay in v1.

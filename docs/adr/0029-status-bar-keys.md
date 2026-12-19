# ADR-0029: F6 brings the keys to the status bar

- Status: Proposed (2026-12-18). The user asked for the menus of the status bar to be
  reachable by key; the choice of F6 is open to change.
- Date: 2026-12-18
- Validation: the UI tests `f6_reaches_the_path_and_its_menus_by_key`,
  `f6_reaches_the_encoding_by_key` and
  `keys_other_than_those_of_the_status_bar_go_back_to_the_text` in
  `crates/otworz-app/src/pane/tests.rs`. They run on macOS and Linux.

## Context

NFR-A11Y-3 (MVP) asks for all functionality to be reachable by keyboard. Two parts of
the status bar open menus: each part of the path (FR-UI-6, ADR-0019) and the encoding
(FR-ENC-4, ADR-0018). Once open, both menus work with keys, but only a mouse click
opened them.

## Decision

- **F6, without modifiers, gives the keys to the status bar**, at the name of the file.
  An untitled document has no folder, so there it starts at the encoding. With nothing
  to choose, a note says so.
- **Left and Right go from part to part**, among those the bar shows at the width of the
  window. They stop at the first and the last part.
- **Enter, Space or Down opens the menu of the part.** The menu works as before. Esc
  closes it and leaves the keys at the part. A choice in it gives the keys back to the
  text.
- **Esc or F6 gives the keys back to the text.** So does any other key or a click in
  the text, and that key then does what it does there: a letter is typed, ⌘Z undoes.
- The part that has the keys is drawn as under the mouse, and underlined.
- No hint is shown in the bar: it would take the room of the folders that the arrows
  are meant to reach.

## Alternatives considered

- **One key per menu** (for example ⇧⌘. for the path, as VS Code's breadcrumbs): two
  keys to learn, shifted punctuation differs between keyboard layouts, and the folders
  above the file stay out of reach.
- **Items in the main menu** (Go to Path, Encoding…): the main menu is reachable by
  key, but the path has one part per folder, which a fixed item cannot list.
- **Tab to move focus through all controls:** Tab types a tab in the text.

## Consequences

- F6 moves between regions of a window in many Windows and Linux programs. On Mac
  laptops, F6 needs the Fn key unless the function keys are set to be standard keys.
- While the bar has the keys, other keys leave it rather than being ignored, so nothing
  typed is lost, but a mistyped arrow key after F6 moves the part and not the caret.

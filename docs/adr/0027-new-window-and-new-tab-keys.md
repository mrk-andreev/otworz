# ADR-0027: ⌘N opens a new window and ⌘T a new tab

- Status: Accepted (requested by the user, 2026-12-18)
- Date: 2026-12-18
- Supersedes: in ADR-0024, the rule "⌘N is New File and ⇧⌘N is New Window, also as
  keys". The rest of ADR-0024 stands.
- Validation: the UI test `keys_open_a_new_window_and_a_new_tab` in
  `crates/otworz-app/src/pane/tests.rs` presses ⌘N and sees a second window, then
  presses ⌘T in the find bar and sees an untitled tab. With the old keys, the test
  fails. The tests of the File menu check the keys it shows.

## Context

ADR-0024 gave ⌘N to New File, which is an untitled tab, and ⇧⌘N to New Window. The user
asked for Ctrl+N to open a new window and Ctrl+T a new tab.

## Decision

- **⌘N (Ctrl+N elsewhere) is New Window.** It opens a window without tabs, as the menu
  item does.
- **⌘T (Ctrl+T elsewhere) is New File,** an untitled tab in this window. The item keeps
  its name, New File, which FR-UI-12 uses.
- **⇧⌘N does nothing any more.** Each item has one key, the one that the menu shows.
- The File menu and the window without tabs show the new keys.

## Consequences

- Users of the old keys get a window where they expected a tab.
- The keys work wherever the window has the keys, the find bar included, because the
  field has no use for them.

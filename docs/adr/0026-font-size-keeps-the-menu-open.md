# ADR-0026: The font size items keep the main menu open

- Status: Accepted (requested by the user, 2026-12-17)
- Date: 2026-12-17
- Supersedes: in ADR-0024, the rule that choosing Increase, Decrease or Reset Font Size
  closes the menu, "as every item does". The rest of ADR-0024 stands.
- Validation: the UI test `the_font_size_changes_with_the_menu_and_the_keys` in
  `crates/otworz-app/src/pane/tests.rs` clicks Increase Font Size twice in one open
  menu, sees the size in the menu change, resets it, uses Enter, and checks that
  another item (a theme) still closes the menu. With the change undone, the test fails.

## Context

The font size is found by trying: one step, a look at the text, maybe another. With the
menu closing after each step, every step took three moves: ☰, View, the item. The user
asked that a click to change the font size not close the menu.

## Decision

- **Increase, Decrease and Reset Font Size leave the menu open,** by click and by Enter.
  The menu is drawn again at once, so its `Font Size: N px` line shows the new size, and
  the text behind it is already drawn at that size.
- **If the item is off after the step** (Increase at 32 px, Decrease at 8 px, Reset at the
  default), it is no longer chosen, and the arrow keys go on from where it was.
- **Every other item still closes the menu,** themes included. Escape, a click outside
  or ☰ closes it as before.
- Which actions keep the menu open is said in one place, `Action::keeps_menu_open` in
  `tabs/main_menu.rs`.

## Consequences

- Several steps take one click each.
- The menu covers part of the text while the size is tried. The text is still visible on
  the right and below the menu.
- The keys (⌘= / ⌘− / ⌘0, Ctrl elsewhere) are unchanged; they work with the menu closed.

# ADR-0030: Characters are typed through the input handler of the system

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: the UI tests in `crates/otworz-app/src/pane/tests/input.rs`
  (`a_dead_key_and_the_next_key_type_one_character`,
  `composed_text_is_replaced_until_it_is_committed`,
  `a_dead_key_types_in_a_one_byte_charset`, `the_find_bar_takes_composed_characters`),
  which drive the input handler as the system would, and every UI test that types, which
  now types through it. They run on macOS and Linux. Windows is reasoned from the GPUI
  source and not yet run.

## Context

The key handlers of the pane typed `Keystroke::key_char` on every key. That breaks dead
keys: ´ then e must give é, but `key_char` of the dead key is already ´, and a handler
that uses the key keeps it from the system, which then never composes. Input methods
(FR-EDIT-5) fail for the same reason, and their text being composed was never shown.

GPUI 0.3 delivers text in two ways. Key-down events reach the handlers of the window
first. A key that no handler used then goes to the input handler that the focused
element registers while it paints (`Window::handle_input`), in a way of each platform:

- macOS gives the key to its input context, which calls `insertText` (a character),
  `setMarkedText` (a dead key or an input method composing) or `doCommandBySelector`
  (which GPUI turns back into the key). While text is composed, and for keys without a
  character such as the arrows, the input context sees the key before the handlers.
- Windows translates an unused key into `WM_CHAR`, and a dead key into `WM_DEADCHAR`,
  so the key after a dead key arrives as the composed character. A used key is not
  translated. Input methods send `WM_IME_COMPOSITION`.
- Linux composes with xkb before the key event: a dead key is sent as marked text and
  the next key carries the composed character. GPUI passes the character of an unused
  key with no modifier but Shift to the input handler.

## Decision

- **Key handlers do not type.** `text_key` and `bar_key` leave every key that would
  type a character unused, and the system types it through the input handler of the
  pane (`crates/otworz-app/src/pane/input.rs`). This is one path for all characters,
  with and without dead keys, so none arrives twice. Tab and Enter stay with the key
  handlers, as they insert a tab and a line ending of the file rather than a character
  of the keyboard. On Windows, a key that types with AltGr is no shortcut either, so
  that Polish AltGr+C types ć instead of Alt+C.
- **Composed text is not in the document.** The pane keeps it apart and paints it in
  the row of the caret, underlined, in place of the selection; in the find bar, in its
  field. Only committed text goes to the document, through `Action::Type` (or
  `Action::Paste` if it has line breaks), so charsets, undo, the crash journal and the
  caret animations see what a key would have typed. An empty composition, as after
  Escape, types nothing. Composed text that the system accepts as it is (after a click,
  `unmarkText`) is committed.
- **Input methods see the row of the caret.** UTF-16 offsets count from its start, or
  from the start of the find bar's field. The pane reads nothing for them: the row is on
  the screen. A replacement range, as the accent menu of macOS sends, is selected first.

## Consequences

- Dead keys work on all three platforms, with the accent shown on macOS and Linux while
  it waits. Windows does not show it, as GPUI ignores `WM_DEADCHAR`.
- Input methods of Chinese, Japanese and Korean get what they need, but this is not
  tested with real ones yet, so FR-EDIT-5 is not claimed. Their candidate window is
  placed at the text, and only roughly in the find bar.
- Input methods cannot look beyond the row of the caret, so reconversion of text in
  other rows is not offered.
- Linux delivers no character for Ctrl+Alt with a key; the old rule that typed it as
  AltGr is gone. xkb reports AltGr as a level of its own, which works.
- Tests cannot use a real input method off screen. They offer the key to the window and
  then call the input handler as the system does.

## Alternatives considered

- **Type in the key handler, and use the input handler only for marked text**: the
  handler cannot tell a dead key from a plain ´ on macOS or Windows, so the accent
  would be typed at once.
- **Put the composed text into the document and replace it later**, as Zed does: each
  step of an input method would be an edit, journaled and undoable, and could be
  refused by the charset while it is still incomplete.

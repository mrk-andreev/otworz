# ADR-0024: A main menu in the title bar, untitled documents, new windows and recent files

- Status: Accepted (requested by the user, 2026-12-16; View added 2026-12-17)
  The font size items no longer close the menu: superseded there by ADR-0026
  (2026-12-17). The keys of New File and New Window: superseded by ADR-0027
  (2026-12-18). The rest stands.
- Date: 2026-12-16, updated 2026-12-17
- Supersedes: the gear and its panel of settings in ADR-0022 (its **Menu** item, and the
  gear in the bar outside macOS). The rest of ADR-0022 stands.
- Validation:
  - UI tests in `crates/otworz-app/src/pane/tests.rs` open the menu and its submenus by
    mouse and by key, and run the Edit and View items. They clear the recent files, open
    a window without tabs, save an untitled document, and change and save the settings.
  - Tests in `recent/tests.rs` cover the file of recent files.
  - Nobody has checked by hand yet that the save dialog for an untitled document or the
    browser for Report an Issue opens. Tests cannot answer the system's dialogs.

## Context

The user asked for a menu behind a ☰ button with these submenus:

- File: New File, New Window | Open, Open Recent | Save File, Save As | Close Tab, Close
  Window.
- Edit: Undo, Redo | Cut, Copy, Paste | Find, Find Next, Find Previous.
- Help: Report an Issue, which opens
  `https://github.com/mrk-andreev/otworz/issues/new`, and the version, which is always
  off.

A day later the user asked to move the settings from the gear on the right of the title
bar (ADR-0022) into this menu, as View, so that every item is in one menu and the gear
goes away.

Most of these items were keys before. Four were new:

- New File: a new tab with an empty document, as in Fleet. Every tab used to read from a
  file.
- New Window: there was no window without a file.
- Open Recent: nothing remembered which files were opened.
- Report an Issue: nothing opened a link.

## Decision

- **The menu is drawn by Otworz, not by the system.** It is in the title bar on every
  system: on macOS right of the buttons to close, minimize and zoom, elsewhere at the
  left edge. The macOS menu bar stays as it is for now.
- **How it works:**
  - Submenus open beside their item when the mouse rests on it.
  - The arrow keys, Enter and Escape also work. While the menu is open, the text behind it
    sees no keys without modifiers, so nothing is typed into it unseen.
  - A click outside the menu closes it and does nothing else.
- **The items:**
  - Each item does what its key does, through the same code (`Pane::run`), and shows that
    key as the platform writes it (⌘S on macOS, Ctrl+S elsewhere).
  - An item is off when it would do nothing:
    - every item for a file, in a window without one;
    - Undo and Redo without a step to take back or do again;
    - Cut and Copy without a selection.
  - Each screen the reader sends (`Viewport`) says whether Undo and Redo can be done, so
    the menu asks nothing of the background thread.
  - Find Next and Find Previous open the find bar if nothing was searched for yet, as
    their keys do.
  - ⌘N is New File and ⇧⌘N is New Window, also as keys.
- **View has the settings of ADR-0022, and the gear is gone.** The menu is File, Edit,
  View and Help.
  - Theme is a submenu with Dark and Light; a check mark is at the chosen one.
  - Then the font size, as an item that is always off (`Font Size: 13 px`), and Increase,
    Decrease and Reset Font Size with their keys (⌘= / ⌘− / ⌘0, Ctrl elsewhere). Each is
    off where it would do nothing: at 32 px, at 8 px, at the default.
  - Choosing one closes the menu, as every item does; the panel used to stay open so both
    themes could be tried. Changes still apply to all windows at once and are saved as
    ADR-0022 says.
  - The title bar has only ☰ (and on macOS the name of the file). Outside macOS the bar
    below the system's title bar stays, for ☰.
- **New File opens an untitled tab, as in Fleet.** It adds a tab named `Untitled` (then
  `Untitled 2` and so on, whichever no open tab has) with an empty document in no file.
  - The document reads from an empty source in memory (`Nothing` in `session.rs`), so its
    text is all edits, with undo as usual. Nothing touches the disk until it is saved.
  - Save, and the question when closing it with changes, ask where with the system's save
    dialog (Save As), starting in the home folder. Saving then works as for any file.
  - After its first save the tab is an ordinary file: it is in the recent files, and its
    name may tell its language, which is looked for once, on the reader thread.
  - Until then there is no disk to check or reload from, and its name in the status bar
    is plain text, not a path to browse.
  - An overwrite (`SaveMode::Overwrite`) of a document that was opened from no file writes
    every byte, since nothing of it is read from the file being written.
  - An untitled tab with no changes closes without a question.
- **New Window opens a window without tabs.** The window shows Open, New File and up to
  eight recent files. Closing the last tab still closes its window, as before.
- **Recent files:**
  - The list is in `recent-files`, in the folder of `settings.toml` (ADR-0022).
  - It has one absolute path per line, newest first, at most 15. Paths are written as
    bytes on Unix, so they need not be UTF-8. Paths that contain a newline are left out.
  - Lines starting with `#` are comments. The file is read up to 256 kB.
  - A file is added when its tab opens it. Clear Recently Opened empties the list.
  - The list is read on a thread before the first window. It is written as
    `settings.toml` is, by temp file and rename on a thread of its own (the saver in
    `user_data.rs`, which both files now use), with the newest list winning.
  - Nothing is written until the file has been read. Files opened meanwhile are put
    before the list that was read. A file that cannot be read is never overwritten.
- **Report an Issue gives the link to the system** (`open_url`), which opens the user's
  browser. Otworz itself sends nothing, so NFR-SEC-1 (no network access) holds. The page
  is not opened unless the user picks the item.
- **The version** is `CARGO_PKG_VERSION` of `otworz-app`.

## Alternatives considered

- **The system menu bar on macOS** (GPUI's `set_menus`). It is the macOS way and gives
  the keys to VoiceOver, but it is not where the user asked for the menu, and Windows and
  Linux would still need this one. It can come later, with the same actions.
- **New File asks where first, and makes an empty file there.** That was the first version
  of this decision. It needs no document without a file, but it leaves empty files behind
  and asks a question before the user has written anything. The user asked for Fleet's
  way instead.
- **Keeping recent files in `settings.toml`.** That file is written by hand too. A list
  that changes with every open would rewrite it all the time, and paths that are not
  UTF-8 do not fit in TOML strings.
- **Reading the recent files when the menu opens.** That would need blocking I/O on the
  UI thread, or a menu that fills in late.

- **Keeping the gear for the settings.** It is one click shorter to a theme, and the
  panel stays open to compare themes. But it is a second menu with its own rules for
  keys and clicks, and the user asked for one menu.

## Consequences

- Otworz writes a second file in the user's settings folder. It holds the paths of opened
  files, which is private. It stays on the machine and is never sent anywhere.
- A window can have no tabs. Code that assumed a pane in every window now checks.
- A tab can have no file. Code that used the stamp or the path of a tab's file now checks
  for an untitled one. A missing path given on the command line still fails to open;
  FR-OPEN-4 (it opens as an empty document that is created on save) stays in v1.
- Trying both themes takes the menu twice; ⌘= / ⌘− / ⌘0 still change the font size
  without it.
- The menu is not yet reachable by screen readers. The macOS menu bar would fix that.

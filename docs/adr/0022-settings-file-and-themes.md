# ADR-0022: A settings menu, a settings file and two themes in the MVP

- Status: Accepted (requested by the user, 2026-12-16). Brings FR-UI-3 (settings file)
  into the MVP. FR-UI-5 (themes that follow the OS) stays in v1. The gear and its panel
  (the **Menu** item, and the gear in the bar outside macOS) are superseded by ADR-0024,
  which puts the settings in View of the main menu (2026-12-17). The rest stands.
- Date: 2026-12-16
- Validation: `settings::tests` (reading, writing, links, files it must not overwrite,
  the writer thread) and the UI tests `view_changes_the_theme_…` (until 2026-12-17 `the_gear_opens_the_settings_…`),
  `the_font_size_changes_…` and `settings_are_saved_and_problems_are_shown`.

## Context

The user asked for a gear on the right of the title bar. It opens a menu with
"Theme: Dark / Light" and "Font size − +", and the choices must be kept between runs. Until
now the window had one dark look and a fixed font size of 13 px, both as constants in the
code. The requirements put a settings file (FR-UI-3) and themes that follow the OS
(FR-UI-5) in v1. The hard rules apply: no blocking I/O on the UI thread, everything
bounded, and no new dependency without a reason.

## Decision

- **Menu.** A gear (⚙) on the right of the title bar opens a panel below it with two
  rows. **Theme** has the buttons Dark and Light; **Font size** has −, the size and +.
  Changes apply at once to all windows, and the panel stays open so both themes can be
  tried. The gear, Escape or a click elsewhere closes it. ⌘= / ⌘− / ⌘0 (Ctrl elsewhere)
  make the font larger, smaller or the default, as in browsers and most editors.
- **What the font size changes.** Only the text of files: the line height (18 px at 13 px)
  and the advance used for the gutter follow it. Bars, tabs and menus keep their size.
  Sizes are 8 to 32 px; the default stays 13 px.
- **Themes.** Every colour of the window is in one `Theme` (`otworz-app/src/theme.rs`).
  Dark is the look the window had before. Light follows it part by part, with the syntax
  colours of common light editor themes. Rows keep token classes, not colours, so a new
  theme needs no new rows. In the light theme, the title bar and the status bar are light
  grey instead of black; the status bar is red while something fails, in both themes.
- **Elsewhere than macOS** the system draws the title bar. The window then shows a bar of
  its own below it, the same height, with the gear on the right and no name.
- **The file** is `settings.toml` in the folder for application settings:
  `~/Library/Application Support/Otworz/` on macOS, `%APPDATA%\Otworz\` on Windows, and
  `$XDG_CONFIG_HOME/otworz/` (or `~/.config/otworz/`) elsewhere. It is TOML, with two
  keys at the top: `theme = "dark"` or `"light"`, and `font_size = 13`.
- **Reading** is lenient: a value that is wrong or missing keeps its default, and nothing
  stops the window from opening. Only the top-level keys are read; a table ends them.
- **Writing** changes only the lines of these keys, keeps every other line and comment as
  it is, and adds missing keys at the top. It writes as a document is saved (ADR-0011): a
  new file in the same folder, flushed (`F_FULLFSYNC` on macOS), renamed over the old one,
  then the folder is flushed. A link is followed, so the file can live in a folder of
  dotfiles. A file that cannot be read, is not UTF-8 or is larger than 64 kB is never
  overwritten; saving then fails and says so.
- **No I/O on the UI thread.** The file is read on a thread started before the
  application. The first window waits for it for at most 300 ms, and otherwise opens with
  the defaults and takes the settings when they arrive, unless the user changed a setting
  meanwhile. Writes go to one thread that keeps only the newest settings, so holding ⌘=
  writes a few times, not once per key. Quitting waits for that write for at most 1 s.
  Problems are shown in the status bar of the window the user works in.
- **No dependency.** The two keys are read and written by about a hundred lines of code.

## Alternatives considered

- **The `toml` crate.** It is in the lock file only as a build dependency of
  `embed-resource` (Windows resources), not at run time. It would rewrite the whole file
  and drop the user's comments, which `toml_edit` avoids at the cost of two more crates.
  For two keys, neither pays for itself; when the file has more settings (v1), a
  dependency can be weighed again in its own ADR.
- **Following the OS appearance (FR-UI-5)** instead of a choice. The user asked for a
  choice. Following the OS can come in v1 as a third choice, "System".
- **Saving on the UI thread when a setting changes.** Small, but a home folder on a
  network share can hang, which rule 1 forbids.
- **Scaling the whole window.** The user asked for a font size, and editors such as Fleet
  and VS Code scale only the text of files with it.

## Consequences

- One more file on disk, and one more thread while the application runs (it waits on a
  condition variable and does nothing until a setting changes).
- Every new colour must go into both themes; `Theme` has no defaults, so the compiler
  checks this.
- Another program, or another Otworz process that is not the single instance, can write
  the file at the same time; the last write wins. Changes made by hand while Otworz runs
  are read at the next start, and lines other than these two keys survive the next write.
- Outside macOS, the bar under the system title bar is not yet tested on Linux or
  Windows; CI builds it there.

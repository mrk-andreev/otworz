# ADR-0033: Soft wrap, local to the screen and on by default

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: `rows_wrap_between_words`, `wide_characters_and_escapes_take_their_columns`
  and `wrapped_rows_fit_and_keep_every_byte` in `crates/otworz-text/src/display.rs`;
  `other_spacings_are_bounded_and_local` in `crates/otworz-text/src/rows.rs`;
  `every_wrapped_viewport_matches_the_reference` and
  `the_caret_moves_through_wrapped_rows` in `crates/otworz-editor/src/view.rs`; the UI
  test `long_lines_wrap_and_view_turns_it_off`; `soft_wrap_is_on_by_default` in the
  settings tests; the `frames` benchmark (`scroll_long_line_wrapped_frame_ms`).

## Context

FR-VIEW-6 asked for soft wrap in v1, with wrapping only near the viewport on large files
and a byte-based scrollbar. Without it, a line longer than the window scrolls sideways,
and a line longer than 512 bytes is cut into rows at fixed byte positions (`rows.rs`),
with `⋯` in the gutter. Prose, Markdown and minified files are hard to read that way.
The product owner asked for soft wrap in the MVP, on by default, with View › Soft Wrap
to turn it off, as in IntelliJ IDEA.

The row model is what keeps any position cheap to show in a file of any size: a row
start is decided by the bytes near it (at most `MAX_ROW_LEN` before it), never by a scan
from the start of a line. Wrapping must keep that.

## Decision

- **Where wrapping happens:** in the editor model, on the background thread, by columns.
  The app sends the number of columns that fit beside the gutter with every screen
  request (`Request::wrap`), and `FileView::row_starts`, which every screen, page step
  and caret move goes through, returns wrapped rows. The UI keeps drawing rows as they
  come; it does not wrap text itself, so rows on screen and rows that Up, Down and Page
  Down move by are the same.
- **Locality:** with wrap on, long lines are cut at forced breaks `WRAP_BREAK` (8 KiB)
  apart instead of 512 bytes, by the same rule, and the text between two breaks is
  wrapped as a whole. A row start therefore depends on at most `WRAP_MAX_ROW_LEN`
  (16 KiB + 3) bytes before it, for any file size; wrapping is local to the screen on
  every file, not only on large ones. Lines shorter than 8 KiB, which is nearly all
  text and code, wrap as one. A longer line has one shorter row every 8 KiB, where it
  is cut.
- **Where rows break:** after the last space or tab that fits, and inside a word only if
  the word alone is wider than the screen. One space may hang past the edge, where it
  is not seen, so that a row does not start with the space between two words.
  Characters, escapes such as `⟨FF⟩`, and combining marks with their character are
  never split.
- **Columns:** 2 for East Asian wide and fullwidth characters and most emoji, 0 for
  combining marks and other characters without width, 1 otherwise, from a small
  hand-written table in `otworz-text` (`display::columns`). Core crates take no new
  dependencies (CLAUDE.md rule 7), and a full East_Asian_Width table is not needed to
  decide where a row breaks. Text is still placed by the font: where a font is wider
  than the table says, a row can run past the edge, and the view then scrolls sideways
  as far as that row needs, and no further.
- **Width of a column:** the app measures it by shaping a run of characters in the font
  of the text, and leaves room for the caret after the last one. `Metrics::char_width`
  is rounded up for the gutter and would leave about 30 pixels empty at 200 columns;
  the first version did, which a user saw at once.
- **Bounded reads:** wrapped rows can be up to 16 KiB long (a run of combining marks),
  but are usually far shorter, so moving by rows and filling a screen look as far as
  unwrapped rows could reach first, and four times further each time that is not
  enough, up to the bound. Unwrapped rows read exactly as before.
- **Scrollbar and positions:** unchanged. The scrollbar stays byte-based, positions
  stay byte offsets, and line numbers count lines, not rows. A wrapped row shows no
  number and no `⋯`; with wrap off, `⋯` still marks a line cut into rows.
- **Caret:** Up and Down move by screen rows, Home and End go to the ends of the screen
  row. A position where a row is wrapped is shown at the start of the next row, as
  positions at forced breaks already were.
- **Setting:** `soft_wrap` in the settings file (ADR-0022), `true` by default, for all
  windows and tabs; View › Soft Wrap shows it with a check mark and turns it off and on.
  There is no key for it: IntelliJ IDEA has none by default, and the keys other editors
  use (Alt+Z, Option+Z) type characters on many layouts.

## Consequences

- FR-VIEW-6 moves from v1 into the MVP, and wrapping is local on every file, which is
  stricter than "on large files".
- Each screen does a little more work on the background thread: it reads up to 16 KiB
  more on each side of what it shows and wraps it. The UI thread does no wrapping.
- The UI tests and screenshots now see wrapped rows by default. Tests about sideways
  scrolling turn wrap off.
- With wrap off, nothing changes: the same row starts, reads and tests as before.

## Alternatives considered

- **Wrap in the UI with the text system's line wrapping.** Rejected: the rows that the
  editor moves by (Up, Down, Page Down, the last screen) would differ from the rows on
  screen, and the editor would need pixel widths from the UI to agree with them.
- **Wrap each 512-byte row of `rows.rs` on its own.** Simple and local, but every line
  longer than 512 bytes, such as a long paragraph, gets a short row every 512 bytes. It
  was the first version; the screenshot showed it plainly.
- **Wrap whole lines from their start.** Exact for every line, but finding the row of a
  position in a 1 GiB line would read from the start of the line, against NFR-PERF-7.
- **Off by default, as in VS Code.** Rejected by the product owner: Otworz is first a
  viewer of files nobody formatted for this window, and wrapped text is readable
  without scrolling sideways.

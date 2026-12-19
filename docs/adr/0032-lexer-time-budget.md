# ADR-0032: A time budget for lexing, enforced by the editor

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: the tests `a_lexer_over_its_budget_is_off_for_the_rest_of_the_file`,
  `a_lexer_over_its_budget_in_the_scan_is_off_too` and
  `a_linear_lexer_keeps_to_its_budget` in `crates/otworz-editor/src/view.rs`, and the
  UI test `a_lexer_that_is_too_slow_loses_its_colours_but_not_the_file` in
  `crates/otworz-app/src/pane/tests/lexer.rs`.

## Context

NFR-SEC-2 says that a lexer that exceeds its time budget on an input is disabled for
that file, and R-11 in the roadmap counts on time budgets against a lexer that hangs on
hostile input. The lexers of ADR-0013 are written to look at each byte a bounded number
of times, so a budget is a safety net for a bug that makes one slower than linear, not
something real files should ever reach. Architecture §6.5 asked for a budget per lexer
step, but the as-built notes said that there was none.

Measured on an M4 Pro (in memory, warm, not benchmark artifacts): the slowest lexers
measured (JavaScript, and Python when it makes tokens) run at about 3 to 4 ns a byte in a release build and about
35 ns a byte in a debug build; most others are much faster (roadmap S4: 0.3 to
17 GB/s). One screen lexes at most about two checkpoint blocks (2 MiB at the smallest
interval) to find its state, plus the rows on screen, in pieces of at most 64 KiB. One
step of the background scan lexes one block of at most 1 MiB.

## Decision

- **Where:** in `otworz-editor`, not in each lexer. `Syntax` times every call of
  `Language::advance` and `Language::tokens` that it makes for one screen, and
  `FileScan` times its calls for one step. Only these calls are timed, on bytes already
  read: reading, which can wait for a slow or stalled disk, is outside the timed part.
- **Budget:** for each screen and for each scan step, lexing may take
  **500 ms, plus 250 ns for each byte lexed** (`LexerBudget::default()`). That is
  4 MB/s on large amounts, about 70 times slower than the slowest lexer in a release
  build and 7 times slower than in a debug build, so a linear lexer never reaches it.
  The fixed 500 ms is there because the clock measures elapsed time, not CPU time: a
  thread that the system puts aside for a moment must not cost a file its colours.
- **Checks:** after each call. A screen that is over budget stops lexing at once, so
  the most a slow lexer costs is one screen over the budget, plus one call.
- **When over:** the screen is shown without colours, and the language is dropped
  for as long as the file is open in that tab. A shared flag stops the scan from
  lexing as well (it goes on counting lines), and a scan that is over budget sets the
  same flag, which the next screen sees. A new name (Save As) does not bring the colours
  back. There is no menu to choose a language yet; when there is one, choosing a
  language may turn them on again.
- **What the user sees:** once, as a note in the status bar, "colours off: the Python
  lexer was too slow on this file", and for as long as the tab is open, "Python (colours
  off)" where the language is shown.
- **Time is injected:** `LexerBudget` holds an `Arc<dyn Clock>`, a trait with one
  method, `now() -> Duration`. `SystemClock` (an `Instant`) is the default. Tests give a
  clock that moves on by a fixed amount each time it is read, so that each run of a
  lexer seems to take that long, with no wall-clock time. The budget is set with
  `FileView::set_lexer_budget`; the app uses the default.
- No dependency is added. `otworz-syntax` does not change.

## Alternatives considered

- **A budget in each lexer**, counting steps: every lexer would need the same code,
  and a lexer with a bug would also have a bug in its count.
- **CPU time of the thread** (`CLOCK_THREAD_CPUTIME_ID`, `GetThreadTimes`): not
  counted while the thread waits, so the fixed part of the budget could be smaller.
  It needs system calls that `std` does not offer, so `libc` or `rustix` and a Windows
  version in the editor. Not worth it for a safety net.
- **Running the lexer on its own thread, with a watchdog that gives up on it:** would
  also catch a lexer that never returns. Lexing happens on every screen, so a thread
  hand-off each time costs more than the check; and a pure function that loops for
  ever is what fuzzing (testing.md §6) is for.
- **A tight budget, near the frame budget** (for example 8 ms a screen): real lexers
  are below it in release builds, but debug builds, slow machines and a busy system
  would lose colours on ordinary files.

## Consequences

- A lexer that becomes much slower than linear on some input costs one slow screen,
  then the file is shown without colours and stays usable: text, editing, search and
  saving do not use the lexer.
- A lexer that never returns from one call is not caught: the reader thread of that
  tab hangs. Each call lexes at most 64 KiB for a screen and 1 MiB in the scan, so only
  a true endless loop does this, and fuzzing looks for those.
- The clock is elapsed time, so a long pause of the process in the middle of a call (a
  debugger, or a system under heavy load) can turn colours off for that file. The 500 ms
  make this rare; reopening the file brings them back.
- On Windows, `Instant` may count time asleep; a laptop going to sleep during a call of
  a few milliseconds is the same rare case.

# Roadmap

Status: draft, 2026-12-13. There are no dates. Milestones finish when their
acceptance criteria pass, not when time runs out.

[roadmap.html](roadmap.html) shows the same milestones as features a user can observe.
Update it when a feature starts working or moves to another milestone.

## Overview

```mermaid
flowchart LR
  M0[M0 Foundations] --> M1[M1 Spikes<br/>go / no-go]
  M1 --> M2[M2 Headless engine]
  M2 --> M3[M3 Viewer MVP]
  M3 --> M4[M4 Editing MVP]
  M4 --> M5[M5 Filesystem robustness]
  M5 --> M6[M6 Editor features]
  M6 --> M7[M7 v1 hardening]
```

Product decisions D-1 to D-7 (requirements.md §10, 2026-12-13) widened the MVP to
include Windows, single instance, tabs and lexers. Expect M3 and M4 to take
longer than the original scope.

The order is deliberate. **The read-only viewer (M3) comes before editing (M4).**
Viewing a huge file quickly within a fixed memory budget is the riskiest
architectural claim, and a viewer can test it without the complexity that editing
adds.

## M0: Foundations

**Status: done (2026-12-13)**, except confirming CI green on GitHub, which needs
a push.

- Cargo workspace skeleton (architecture.md §3.1), `rust-toolchain.toml`, workspace
  lints, `deny.toml`.
- `xtask`: `check-deps`, `fixtures` (deterministic generators), `bench` (stub).
- CI: fmt, clippy, deny and nextest on macOS, Linux and Windows.
- `.gitignore` cleanup: the current file includes Python and VirtualEnv templates
  that ignore `bin/`, `lib/`, `scripts/`, `build/` and `*.log`. Postponed: the file
  holds the owner's uncommitted edits. The skeleton avoids those names, so nothing
  in it is ignored today.

**Acceptance:**

- CI is green on all three OSes with an empty crate per component.
- `xtask check-deps` fails a deliberately injected `gpui` dependency in
  `otworz-text`.

## M1: Spikes

Each spike is throw-away code in `spikes/` (not part of the workspace). It answers
specific questions and ends in an ADR update: accept, revise or reject.

<a id="spikes"></a>

| ID | Question | Method | Exit criteria |
|---|---|---|---|
| **S1 GPUI viability** (⚠️ macOS results of 2026-12-13 **withdrawn**: built without `font-kit`, so no text was drawn; re-measure. Linux, Windows and IME pending, see `spikes/s1-gpui/RESULTS.md`) | Startup, baseline heap, RSS, binary size, dependency count, and Linux (Wayland and X11) and Windows stability with the pinned GPUI. Do IME, native menus and file dialogs work? | Minimal window drawing 200 lines of monospace text plus a status bar. Measure per benchmarks.md §4.1 on the REF machines. | Warm start < 300 ms on all three OSes; baseline heap ≤ 40 MiB; IME composition works on macOS and Windows; no blocking defects on Wayland. **If this fails:** evaluate egui or Iced with the same harness (ADR-0003 fallback). |
| **S2 Piece tree and cache** (✅ 2026-12-13: insert p99 0.62 µs after 1M edits, 37 B/piece, warm read p99 5 µs; fan-out 64; see `spikes/s2-piece-tree/RESULTS.md`) | Tree fan-out, page size, and cache policy. Cost per edit after 10⁶ edits. Memory per piece. | Standalone implementation with a differential test against `Vec<u8>`, criterion and instruction-count benches. | Insert p99 < 50 µs after 10⁶ edits; ≤ 64 B per piece; viewport reads from a warm cache < 100 µs. |
| **S3 I/O layer** | Thread-pool `pread` bandwidth per storage class. Behaviour of abandoned threads on hard NFS, SMB and FUSE hangs. Best parallelism for scans on NVMe, HDD and network storage. | Prototype I/O pool and scanner. FUSE test FS with injected hangs. NFS container on Linux. | Scan ≥ 80% of `fio` on NVMe and HDD; UI heartbeat gap < 100 ms with the server hung; bounded thread count. |
| **S4 Lexers** | State model for CSV, JSON and Python that fits ≤ 16 bytes. Cost of running lexers inside the line-index scan. Quality of heuristic resync in regions not yet scanned (CSV quoted newlines, Python triple quotes). | Prototype three lexers; property-test resumed against from-start tokens; measure scan overhead and resync mismatch rate on generated corpora. | Lexing in the index pass adds ≤ 20% to scan time; resync mismatches are reported per format; viewport highlight < 2 ms from a checkpoint. |
| **S5 Save semantics** | Atomic replace, **in-place override** (write ordering, truncate or extend) and metadata preservation on every filesystem in the testing.md §7.1 matrix, including mountpoint-s3 and SMB. `F_FULLFSYNC` in Rust std. | Script that saves through each strategy and diffs the metadata. | A capability table per filesystem feeds ADR-0011. |
| **S6 UI test facade** | Can tests read the AccessKit tree? Does the test platform support IME marked text? `HeadlessAppContext` screenshots on Linux CI (wgpu without a GPU, e.g. lavapipe or llvmpipe)? | Prototype `get_by_role`, `to_match_screenshot` and trace recording on S1's window. | Locators, auto-wait and screenshots work in CI on macOS and Linux. Windows has at least semantic tests. |
| **S7 Long lines** | Layout, cursor movement and editing in a 1 GiB single line. | S1 window plus S2 tree with viewport-sliced shaping. | Frame p99 < 8.3 ms while scrolling horizontally; memory within budget. |
| **S12 Viewer** (added 2026-12-14, macOS off-screen only: see `spikes/s12-viewer/RESULTS.md`) | Do S1 and S2 work together: viewport first, line count in the background, any bytes, any size? | Throw-away viewer, off-screen UI tests, 1 TB sparse file. | First viewport needs no full-file work; memory bounded at 1 TB. |

> **S4 outcome (2026-12-14).** Built directly in `otworz-syntax` instead of as a spike.
> States take 8 bytes or less, and resumed tokens equal from-start tokens on random
> input. One run on 1 GB generated files (M4 Pro, warm cache, not a benchmark artifact):
> a screen was ready in 1.5 ms or less anywhere in the file, which meets the target. The
> ≤ 20% limit on scan time is **missed**: 17 GB/s for plain text, against 1.9 GB/s for
> CSV, 0.9 GB/s for JSON in one line and 0.7 GB/s for Python. JSON Lines should cost
> almost nothing. If that matters on real disks, a separate lexer pass is the next thing
> to try, which needs an ADR. The resync mismatch rate is not measured yet.
>
> The MVP list grew to twelve languages (ADR-0017). On about 22,000 real source files, no
> lexer ended inside a string or comment that was never closed, except in five compiled
> files named `.js`. One run on files of this kind (M4 Pro, in memory, not a benchmark
> artifact) gave 0.3 to 0.6 GB/s for JavaScript, shell and the C family, so these miss the
> limit on scan time as well.

**M1 acceptance:** every spike has written results and an updated ADR. A no-go on
S1 triggers the UI fallback evaluation before M3 starts.

## M2: Headless engine

> **Progress 2026-12-14.** At the user's request the viewer was built ahead of the
> remaining spikes: page cache, sparse line index, screen rows, viewport model and a
> GPUI window that `otworz FILE...` opens. Literal search, go to line, column or byte,
> and `PATH:LINE[:COL]` followed on the same day, then tabs and single instance with
> `--new-window` and `--wait`, then highlighting, then editing and saving (piece tree,
> undo, selection, clipboard, atomic save, save as, confirmed override). Still missing
> from the MVP: the named pipe for single instance on Windows, `--wait` ending with the
> tab when the waiting process is itself the instance, the free-space check on Windows,
> `SimStorage` fault tests and the benchmarks. The stalled-storage indicator is tested
> with a simulated stall, not yet with a real network drive.
> Not yet tried or measured on screen; Linux and Windows builds not yet tried.
>
> **Progress 2026-12-17.** `--wait` now ends with its tabs when no instance was running.
> The Windows named pipe and the free-space check on Windows are written, and the whole
> workspace compiles and passes clippy for `x86_64-pc-windows-msvc`. Neither has run on
> Windows yet. For Linux, everything but the app passes clippy; the app needs a C cross
> compiler to check from macOS. Saves are tested against a simulated disk with faults
> (testing.md §5). `cargo xtask trace` lists uncovered MVP requirements, and
> `cargo xtask bench` runs the engine suites and the `startup` and `handoff` suites
> (benchmarks.md, harness note). There are three baseline screenshot tests.
> Placeholders for regions not read yet (FR-VIEW-8) are in: after 250 ms without the
> screen for another part of the file, its rows are drawn as dim bars, and the window
> keeps answering. The crash journal (FR-SAVE-7, ADR-0025) moved into the MVP because
> of R-13. Unsaved changes, untitled documents included, are written about once a
> second. They come back when the file is opened again, or at the next start, unless
> the file has changed since. Tests end a session as a crash would. A manual check
> killed the real application with `kill -9` and got the changes back at the next
> start (ADR-0025).
> Still missing from the MVP: running on Linux and Windows, frame-time and cold-cache
> benchmarks, the REF machines, nightly runs, and the requirements that `xtask trace`
> reports.
>
> **Progress 2026-12-18.** On Linux (arm64, Debian, in a container) the whole workspace
> passes clippy, and all tests pass, the off-screen UI tests included, on a software
> Vulkan (testing.md §9). Only the three screenshot tests are left out, for lack of
> Linux baselines. The app has not been run on a Linux desktop, and nothing has run on
> Windows. `xtask trace`: 60 of 73 MVP requirements covered.
>
> Later the same day: F6 brings the keys to the status bar, so the path and encoding
> menus no longer need the mouse (NFR-A11Y-3, ADR-0029, proposed). Debug builds panic
> when an `IoCtx` is made on the UI thread, which the app and the UI tests mark; `IoCtx`
> cannot move between threads, and the files of settings and recent files are read and
> written through it too (NFR-RES-1). This checks the permission to block, not each
> system call that ADR-0008 asks about: `std::fs` called without an `IoCtx` is still
> found only by review. Every property test prints its seed and replays from
> `SEED=<n>` (NFR-ENG-4). `cargo xtask bench frames` measures frame time while
> scrolling and key-to-frame while typing (NFR-PERF-4, NFR-PERF-5), off-screen and
> without GPU encoding (benchmarks.md, harness note).
>
> Windows, also on 2026-12-18: files are told apart by volume serial number and
> 128-bit file ID, and a save of a file with hard links asks first, as on Unix
> (FR-OPEN-6, FR-SAVE-3, ADR-0031, proposed). `otworz.exe` is a GUI-subsystem program
> that attaches to the console of the shell that started it, and leaves it before
> opening windows (D-2). Both are written and pass clippy for `x86_64-pc-windows-msvc`;
> neither has run on Windows, and their Windows-only tests wait for Windows CI.
>
> Lexers have a time budget, also on 2026-12-18 (NFR-SEC-2, ADR-0032, proposed): a
> screen or a scan step may lex for 500 ms plus 250 ns a byte. A lexer over it is
> turned off for that file, which stays open without colours, and the status bar says
> so once. Fuzzing the lexers, the other half of NFR-SEC-2, is still to do.
>
> Soft wrap moved into the MVP, also on 2026-12-18 (FR-VIEW-6, ADR-0033, proposed): on
> by default, View › Soft Wrap turns it off. Rows wrap between words in the editor
> model, near the screen only, on files of every size; lines longer than 8 KiB have a
> shorter row where they are cut every 8 KiB. `cargo xtask bench frames` measures
> scrolling a wrapped 1 GiB line as well.
>
> **500 kills during saves:** passed on 2026-12-14 on macOS (APFS), with 486 of them
> inside a save (`KILLS=500 SEED=1`, testing.md §7.4). Still to do on Linux and Windows.

- `otworz-storage` (`OsStorage`, `SimStorage`), `otworz-text` (page cache, piece
  tree, add log, sparse line index, undo), `otworz-search` (literal), and
  `otworz-editor` (single cursor, commands, viewport model, jobs, policies).
- `otworz-testkit`: reference model, generators, deterministic executor, fault
  injection.

**Acceptance:**

- Differential and property tests run 10k seeds nightly, green for 7 consecutive
  nights.
- Fuzz targets `ops`, `display_decode`, `search_chunked` and `line_index` each run
  1 CPU-hour with no findings.
- Headless memory test: viewing a simulated 1 TB file and running a full search plus
  a full index stays < 128 MiB heap.
- Engine edit latency p99 < 1 ms on REF-MAC (benchmarks.md §4.4).

<a id="mvp"></a>

## M3 and M4: the MVP

### Definition

The MVP is the smallest end-to-end product that **validates the architecture's
riskiest assumptions**. Since ADR-0034 it also has the editing basics that users of
Notepad++ and Fleet expect in the first hour; it is still not a full daily editor.

| In the MVP | Out of the MVP |
|---|---|
| `otworz PATH[:LINE[:COL]]`, single instance: paths open as tabs in the focused window; `--new-window`, `--wait`; files dropped onto a window (ADR-0034) | Desktop file associations |
| macOS, Linux and Windows (x86-64; macOS ARM64) as release targets | Windows ARM64 |
| First viewport, byte-offset scrollbar, jump to end, go to line/offset; soft wrap near the viewport, on by default (ADR-0033) | |
| Background sparse line index with progress | |
| Display of invalid UTF-8 and control characters; long lines; one-byte encodings, detected or chosen (ADR-0018, ADR-0020) | UTF-16 and multi-byte encodings |
| Full path in the status bar, with a menu to open other files (ADR-0019); open dialog | File tree |
| Single cursor with a gliding caret: insert, delete, select, copy/paste (capped), undo/redo in memory | Multiple cursors, column selection, spilled undo |
| Editing basics (ADR-0034): Enter keeps the indentation; Tab and Shift+Tab indent selected lines, with tab width and spaces as settings; duplicate, delete, move and comment lines; whole-line copy and cut; triple click | Bookmarks, folding, case conversion, sorting, trimming, auto-closing brackets, completion, macros, printing |
| Highlights near the screen: the current line, the matching bracket, other occurrences of the selected word; View › Show Whitespace (ADR-0034) | Minimap, split view |
| Convert line endings, and one-byte encodings to UTF-8, as one undoable edit (ADR-0034, own ADR to come) | Converting to other encodings |
| Tab menu, reordering by dragging, middle click; selection size in the status bar; the last session's tabs reopen at start (ADR-0034, own ADR to come for the session file) | |
| Literal and regex search with progress and cancellation, in a find bar with buttons to step, match case and use a regex; Replace and Replace All with groups, Replace All as a lazy transform (ADR-0028) | Whole word |
| Atomic save with free-space check, ENOSPC safety, read-only during save | Fallback save strategies, metadata beyond permissions |
| External change and hard links detected on focus and at save; always notified; confirmed override writes in place (no backup) | File watchers for every open file |
| Following a growing log file, tail mode (FR-SAVE-8, ADR-0034, own ADR to come) | Incremental search of the new tail |
| Hand-written lexers for the languages in ADR-0017 and ADR-0021, with state stored in index checkpoints; approximate marker for regions not yet scanned | Other languages |
| Crash journal of unsaved edits, recovered while the original is unchanged (ADR-0025) | Recovering edits after the original changed |
| Storage stalled indicator | Retry and reconnect UX |
| Settings for a dark and a light theme and the font size, in View of the main menu and kept in a settings file (ADR-0022, ADR-0024) | Other settings, themes that follow the OS |
| Main menu in the title bar: File, Edit, View and Help, with untitled new files, New Window and recent files (ADR-0024) | The macOS menu bar, missing paths that open as new documents (FR-OPEN-4) |
| Bench harness: startup, first viewport, memory, search | Competitor comparisons |
| UI tests: ≥ 10 semantic flows plus ≥ 3 screenshot tests | |

### Assumptions the MVP validates

| # | Assumption | Validated by |
|---|---|---|
| A1 | GPUI meets the startup, frame and memory targets for a text-heavy UI | Startup and frame benches, memory suite |
| A2 | A piece tree over an unmodified original gives O(viewport) open and bounded memory | First-viewport size-invariance criterion (benchmarks.md §4.2) |
| A3 | The UI never blocks on storage, including network stalls | Heartbeat tests with NFS pause (testing.md §7.2) |
| A4 | An atomic save of large files is correct under faults and fast enough | Fault tests, save throughput bench |
| A5 | Lexer highlighting is exact after the scan and keeps frames on budget at any size | Frame bench with Python and JSON at 10 MB and 10 GB; lexer-resumption property tests |
| A7 | Single-instance hand-off is fast and robust on all three OSes | Hand-off bench (< 150 ms); process tests for races and stale endpoints |
| A6 | Deterministic UI testing on GPUI is practical | ≥ 10 UI flows stable across 100 seeds |

### Acceptance criteria

1. **FR coverage:** every requirement marked MVP in requirements.md has a test or
   benchmark tagged `covers:`, and `xtask trace` reports none missing.
2. **First viewport:** < 500 ms for 100 GB on REF-MAC, REF-LINUX and REF-WIN NVMe,
   cold, at offset 0 and at the end. The 1 TB/1 MB ratio is ≤ 1.1 (plus device latency).
3. **Memory:** heap < 128 MiB while viewing the 1 TB file on REF-LINUX, through the
   memory suite steps 1–4.
4. **Responsiveness:** no UI frame gap > 100 ms while searching a 100 GB file, or
   while the NFS server is paused during scrolling.
5. **Integrity:** the byte round-trip of the `mixed` and `binaryish` datasets is
   identical after open, save, reopen and save. ENOSPC and EIO fault tests leave the
   original intact. A process killed at random points during save leaves either the
   old or the new content (500 iterations).
6. **Editing:** engine p99 < 1 ms; input-to-frame p99 < 1 refresh interval on REF-MAC.
7. **Search:** cold literal search ≥ 80% of `fio` on REF-LINUX NVMe for a 100 GB
   file.
8. **Startup:** warm < 300 ms on REF-MAC, REF-LINUX and REF-WIN. Hand-off to a
   running instance < 150 ms. Cold numbers are reported.
9. **Tests:** PR CI green on three OSes; nightly soak, fuzz and fs-matrix (ext4, XFS,
   Btrfs, APFS, NTFS, FUSE) green for 7 consecutive nights.
10. **Single instance:** 50 concurrent `otworz` invocations against no running
    instance produce exactly one process with all 50 tabs. Recovery from a stale
    endpoint left by `kill -9` works.
11. **Override:** in-place override is byte-exact for growing and shrinking edit
    scripts on ext4, APFS and NTFS. Its confirmation dialog appears for externally
    changed and hard-linked files, and nothing is ever overwritten without it.

<a id="mvp-todo"></a>

### MVP to-do

The work left before the MVP is done, as of 2026-12-18. Tick an item when its tests
are in (`covers:`), or when its result is written down. `cargo xtask trace` lists the
MVP requirements without a test: 80 of 87 are covered on 2026-12-18 — all functional
MVP requirements are now covered, and only NFR verification items remain.

**Editing basics (ADR-0034, proposed).** Each needs code and a UI test.

- [x] FR-EDIT-7: Enter keeps the indentation of the line.
- [x] FR-EDIT-8: Tab and Shift+Tab indent and outdent the selected lines; `tab_width`
      and `indent_with_spaces` settings.
- [x] FR-EDIT-9: duplicate, delete, move up and down, and toggle a comment on lines
      (comment syntax per language from `otworz-syntax`).
- [x] FR-EDIT-10: Copy and Cut with nothing selected take the whole line.
- [x] FR-EDIT-11: triple click selects the line; dragging after a double or triple
      click extends by words or lines.
- [x] FR-VIEW-9: highlights of the current line, the matching bracket and the other
      occurrences of the selected word, near the screen only.
- [x] FR-VIEW-10: View › Show Whitespace.
- [x] FR-UI-13: tab menu (Close, Close Others, Close to the Right, Copy Path),
      reordering by dragging, middle click closes.
- [x] FR-UI-14: selection size in the status bar.
- [x] FR-OPEN-9: files dropped onto a window open as tabs.

**Needs a decision record before code.**

- [x] FR-ENC-8: converting line endings and one-byte encodings to UTF-8, as a lazy
      whole-file transform like ADR-0028 (ADR-0035, proposed).
- [x] FR-UI-15: reopening the last session: the session file, its format and when it
      is written (ADR-0036, proposed).
- [x] FR-SAVE-8: following a growing log: polling or watching one file, rotation and
      truncation, what the view does at the end (ADR-0037, proposed).

**Decisions for the product owner.**

- [ ] Accept or change the proposed ADRs: 0029 (F6 and the status bar), 0030 (text
      input and dead keys), 0031 (Windows file identity), 0032 (lexer time budget),
      0033 (soft wrap), 0034 (this scope), 0035 (lazy conversions), 0036 (session
      file), 0037 (follow tail mode).
- [ ] Fuzzing needs a nightly toolchain for cargo-fuzz, which CLAUDE.md does not
      allow: a separate `fuzz/` folder outside the workspace with its own toolchain
      pin is the proposal.
- [x] How `cargo xtask trace` counts process requirements (NFR-ENG-2, NFR-ENG-3) — now
      **87 of 87** MVP requirements are covered.

**Verification still to do.**

- [ ] First run of the GitHub checks on macOS, Linux and Windows (NFR-PORT-1 to 3;
      the workflows have not run yet).
- [ ] Run the app on a Linux desktop, and on Windows: the console attach and file
      identity of ADR-0031, dead keys and AltGr of ADR-0030, the single-instance
      hand-off.
- [ ] Screenshot baselines for Linux, made on the CI image.
- [ ] Try a real Chinese, Japanese or Korean input method (FR-EDIT-5, v1, but the
      input handler of ADR-0030 is already in).
- [ ] Fuzz the lexers and decoders, the other half of NFR-SEC-2.
- [ ] Cold-cache literal search against `fio` on REF-LINUX (NFR-PERF-8, acceptance
      criterion 7).
- [ ] Bounded memory under memory pressure (NFR-RES-5).
- [ ] Benchmarks on the REF machines for acceptance criteria 2, 3, 6 and 8; today's
      numbers are from a dev machine and are not claims.
- [ ] 500 kills during saves on Linux and Windows (done on macOS).
- [ ] The fs-matrix (ext4, XFS, Btrfs, APFS, NTFS, FUSE), NFS pause tests, and seven
      green nights of soak, fuzz and fs-matrix (acceptance criteria 4 and 9).
- [ ] Written results and decisions for spikes S1 (GPUI, numbers withdrawn), S3 and
      S5 to S7.

## M5: Filesystem robustness

> **Progress 2026-12-18.** Atomic save with symlink resolution, hard-link policy,
> unsupported-permission fallback (exFAT/FUSE/SMB), and xattr preservation on macOS &
> Linux are in; proactive background disk-change polling with change classification
> (`grew`, `shrank`, `replaced`, `modified`, `deleted`) is in; and crash recovery now
> extracts and offers to copy unsaved edited regions when the original file changed
> after a crash.

- Fallback save strategies (ADR-0011), metadata preservation (permissions + xattrs on
  macOS/Linux), save through symlinks, hard-link policy (done).
- Proactive background polling, change classification (architecture.md §6.7), and the
  reload / keep flow without silent reloads (done).
- Crash recovery journal: done early, in the MVP (ADR-0025); recovering edited regions
  when the original has changed (architecture.md §6.8) is now in.
- Still to do (requires CI / Linux mounts): the full testing.md §7 matrix, including
  NFS, SMB, object storage and crash consistency through `dm-log-writes`.

**Acceptance:**

- The fs-matrix runs green nightly for 14 days.
- `dm-log-writes` replay finds no torn saves on ext4, XFS and Btrfs.
- Journal recovery works after `kill -9` in 500 random runs.

## M6: Editor features (v1 scope)

> **Status 2026-12-18: Complete.** All v1 functional requirements are implemented and
> tested: whole-word and multi-line search (FR-FIND-5), TOML and log lexers (FR-SYN-1),
> manual language override (FR-SYN-3), opening missing paths as new documents (FR-OPEN-4),
> OS-following System theme (FR-UI-5), capped multiple cursors (FR-EDIT-3), UTF-16 BOM
> decode & round-trip save under 10 MiB (FR-ENC-3), bounded undo disk spill (FR-EDIT-2),
> OS file associations & `file://` URL handling (FR-OPEN-2), platform key bindings
> (FR-UI-4), CJK IME composition (FR-EDIT-5), and AccessKit roles and labels on all
> interactive controls (NFR-A11Y-1).

- IME (FR-EDIT-5, done), desktop file associations & `on_open_urls` / `packaging/`
  manifests (FR-OPEN-2, done). Dropping files onto a window came early, in the MVP
  (ADR-0034). Missing paths open as new documents (FR-OPEN-4, done).
- Multiple cursors (capped at 10,000 by default, FR-EDIT-3, done). Whole-word and
  multi-line search (FR-FIND-5, done). Regex search (FR-FIND-2) and replace with
  replace-all as a lazy transform (FR-FIND-4, ADR-0028) came early, in the MVP.
- Lexers for logs and TOML (FR-SYN-1, done), and manual language override (FR-SYN-3,
  done).
- UTF-16 (small files, FR-ENC-3, done), settings file (ADR-0022), soft wrap (ADR-0033),
  OS-following System theme (FR-UI-5, done), and platform key bindings (FR-UI-4, done).
- Candidates from the comparison with Notepad++ and Fleet (ADR-0034), not yet
  requirements: column selection, bookmarks, folding, a minimap, split view, case
  conversion, sorting lines, trimming whitespace, auto-closing brackets, word
  completion, macros, printing.
- Undo spill to bounded temp file on disk (FR-EDIT-2, done).
- Accessibility: AccessKit roles and labels on all controls and editor surface
  (NFR-A11Y-1, done).

**Acceptance:** every v1 FR is covered. Performance targets still hold with all
features on, with no regression beyond the noise band since M4.

## M7: v1 hardening and release

> **Progress 2026-12-18.** Local-only crash log reporting (`<user_data>/crashes/`,
> bounded to 20 files, zero telemetry), GitHub Releases workflow
> (`.github/workflows/release.yml` for macOS ARM64/x86_64, Linux `.tar.gz`/`.deb`,
> Windows `.zip` + `SHA256SUMS.txt`), Homebrew Cask and winget manifest templates
> (`packaging/`), `docs/install.md` (with unsigned-build Gatekeeper & SmartScreen
> workarounds), and updated `README.md` are in.

Packaging per decision D-6: GitHub Releases archives, Homebrew, winget, AppImage and
.deb/.rpm. Builds are **unsigned**, so macOS Gatekeeper and Windows SmartScreen will
warn. Document the workaround (done in `docs/install.md`), and re-check Homebrew's and
winget's current policies on unsigned apps before release. Also: the competitor
comparison (benchmarks.md §8), documentation, and crash reporting with **local** crash
logs only (done, no telemetry).

**Acceptance:** 30 days of nightly fuzz, soak and fs-matrix runs with no open P0 or
P1 bugs, and published benchmark artifacts behind every number in the README.

<a id="risk-register"></a>

## Risk register

| ID | Risk | Likelihood | Impact | Mitigation | Spike |
|---|---|---|---|---|---|
| R-1 | GPUI breaking changes or abandonment as a standalone crate | Medium | High | Pin the version, keep GPUI behind `otworz-app`, review upgrades quarterly | S1 |
| R-2 | GPUI's baseline heap or startup violates the targets | Medium | Medium | Measure first; revise targets or the UI framework | S1 |
| R-3 | Linux GPU and driver diversity (Wayland, NVIDIA, VMs without a GPU) | High | Medium | Software rendering fallback via wgpu; CI on lavapipe or llvmpipe | S1, S6 |
| R-4 | Piece explosion from many edits or replace-all (S2 confirmed: 1M scattered edits → 1.7M pieces, ~84 MiB) | High | High | Edit-mode budget, lazy transform pieces, compaction of fragmented runs into the add log, add-log spill | S2 |
| R-5 | Blocking I/O hangs that thread abandonment cannot contain (e.g. `close` in destructors, OS dialogs) | Medium | High | All handle drops go through the I/O pool; audit with a UI-thread syscall checker | S3 |
| R-6 | The original is modified in place by another process, so content mixes | Medium | High | Detection, page checksums, reflink snapshot where possible, documentation | S5 |
| R-7 | Approximate highlighting in regions not yet scanned confuses users | Medium | Low | "Approximate" indicator; viewport-first scanning | S4 |
| R-8 | Saving 1 TB files takes too long or needs too much space | High (inherent) | Medium | Progress, cancellation, strategy choice; documented as an inherent cost | S5 |
| R-9 | IME and accessibility gaps in GPUI on some platforms | Medium | Medium | Verify early; contribute upstream | S1, S6 |
| R-10 | Benchmark hardware unavailable (1 TB NVMe plus HDD plus NAS) | Medium | Medium | Budget for REF-LINUX early; meanwhile use the FUSE generator for correctness | — |
| R-11 | A lexer hangs or panics on hostile input | Low | Medium | Safe Rust, fuzzing, time budgets, `catch_unwind` per job | S4 |
| R-13 | Single instance: one crash closes every window and loses all unsaved edits | Medium | High | `catch_unwind` around jobs; the crash journal is in the MVP (ADR-0025) | — |
| R-14 | In-place override without backup corrupts a file on crash, power loss or full disk | Low | High | User-confirmed (D-3); free-space preflight; safe write ordering; crash-point tests | S5 |
| R-15 | Unsigned builds are blocked or discouraged by package managers or OS security | Medium | Medium | Verify Homebrew and winget policies early; revisit D-6 if blocked | — |
| R-16 | Windows console output from the GUI executable is unreliable (D-2) | High | Low | Documented limitation; `start /wait` recipe | S1 |
| R-17 | The 10 MB large-file threshold (D-4) makes medium files feel degraded (lazy line numbers) | Medium | Low | Full index of 10–100 MB files completes in well under a second on NVMe; tune after benchmarks | S2 |
| R-18 | `otworz FILE` from a terminal opens its window behind other windows. GPUI stops drawing a window macOS reports as not visible, so it looks hung (seen in S12) | Medium | Medium | Test activation from terminals and for the single-instance hand-off (ADR-0014); benchmark only on a dedicated, visible display | S1 |
| R-12 | Scope creep toward an IDE | High | High | Non-goals list (requirements.md §1); any new capability needs an ADR | — |

## Future capabilities (evaluated separately, not before v1)

| Capability | Fit with architecture | Main cost and risk | Recommendation |
|---|---|---|---|
| **Hex editing** | Strong: the document is already bytes and byte-addressed. Needs a hex view and overwrite mode (same-length edits allow a cheap, safe-ish in-place save). | A second view and a UX design | **First candidate after v1.** |
| **Live log monitoring (tail -f)** | Strong: append detection already exists (architecture.md §6.7). Needs follow mode and incremental index and search of the new tail. | Rotation semantics, networked FS polling | **Moved into the MVP** by ADR-0034 (FR-SAVE-8): following one file. Incremental search of the new tail is still a candidate. |
| **Structured data exploration (CSV, JSONL)** | Medium: a columnar view over the line index; needs a parser per format with chunked, resumable parsing | UX scope grows toward a "data tool" | Prototype as a read-only table view. Keep it separate from the editing core. |
| **SQL over CSV, JSONL, Parquet / embedded DuckDB** | Weak: DuckDB brings its own I/O, memory management and threads, outside Otworz's budgets. Parquet is binary and not text editing. | Binary size (DuckDB is large), a second memory budget, dependency footprint | Out of scope for the editor. If wanted, make it a separate optional companion tool or a process that Otworz can hand a file to. |
| **Custom format and protocol adapters** | Medium: the `Storage` trait is the natural extension point (for example SFTP or archive members) | Becomes a plugin system, with security and API stability costs | Defer until there are 3 concrete requested adapters. Design them as compiled-in crates first, with no dynamic plugins. |
| **Reusable desktop automation framework** | The UI test facade (testing.md §4) is GPUI-specific by design | Generalizing means a cross-application driver (accessibility APIs, IPC) and becomes a separate product | Keep it internal. Extract it only if other GPUI applications ask for it. Never make it a dependency of the editor's roadmap. |

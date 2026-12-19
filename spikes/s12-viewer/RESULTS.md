# Spike S12: file viewer. Results

Date: 2026-12-14. Apple M4 Pro (developer machine, not a reference machine), macOS
27.2.1, Rust 1.100.1, release build. Throw-away code joining S1 (window) and S2
(piece tree, page cache).

```sh
cargo run --release -- FILE                      # the viewer
cargo run --release --example headless -- FILE   # reader and line count, no window
cargo test --release                             # includes off-screen UI tests
```

## How it works

- A reader thread opens the file and answers "show the row at this offset, moved by N
  rows". The UI thread does no file I/O. Only the newest request is served.
- The line count starts after the first viewport. It stores at most ~1M checkpoints
  (8 MB). Until it passes the viewport, line numbers are estimates marked `≈`.
- Rows break at newlines, or near every 512 bytes inside a long line. The rule needs
  only 512 bytes of lookback, so rows never exceed 1,024 bytes.

## Measured without a window (OS cache warm)

| File | Viewport read (0 / 50 / 99 %) | Line count | Process RSS |
|---|---|---|---|
| 1 GB log | 0.24 / 0.50 / 0.23 ms | 6.6 GB/s, matches `wc -l` | 3.9 MB |
| 200 MB, one line | 0.96 / 0.67 / 0.26 ms | 6.4 GB/s | 3.8 MB |
| 50 MB, binary | 1.16 / 0.78 / 0.71 ms | 5.3 GB/s, matches `wc -l` | 4.2 MB |
| 1 TB, **sparse** (400 MB real data) | 0.29 / 0.46 / 0.07 ms | 9.7 GB/s, stopped at 53 % after 60 s | 8.7 MB |

The 1 TB file is almost all holes, which the filesystem returns without disk reads. It
validates offsets, index size and memory, **not** disk throughput.

Page down, key to drawn, off-screen, 44 new log rows: p50 1.1 ms, p99 1.3 ms. Includes
the file read and text shaping; excludes GPU presentation.

## Findings

1. **GPUI on macOS draws no text without `font-kit`**, with only a log warning. Both
   spikes lacked it. S1's numbers are withdrawn. The real `Viewer` is now checked by
   off-screen screenshots (`target/shots/`).
2. **Windows that macOS reports as not visible are not drawn.** GPUI stops its frame
   clock (`start_display_link` checks `occlusionState`). In automated launches while
   the machine was in use, 6 of 20, 0 of 20 and 3 of 20 runs never drew within 5 s. In
   stuck runs the app also stopped handling messages; App Nap is a likely cause but
   this was not verified.
3. **No valid on-screen startup number exists.** The ~160–230 ms seen here came from
   builds that drew no text.
4. **Licences:** `font-kit` brings `option-ext` (macOS) and `dwrote` (Windows), both
   MPL-2.0. `cargo deny` rejects them under the current policy.

## Not covered

Real window with text (needs a manual run), cold cache, network files, files changing
while open, Linux, Windows. A character split by a forced row break shows as `�`.

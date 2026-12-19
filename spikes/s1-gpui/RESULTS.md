# Spike S1: GPUI viability. Results (macOS only)

> **INVALID, re-measure (found 2026-12-14).** These runs were built without
> `gpui_platform`'s `font-kit` feature. On macOS GPUI then uses `NoopTextSystem` and
> **draws no text**. Startup, heap, footprint, frame time, binary size and dependency
> counts below therefore exclude fonts and text shaping, and the "GO" verdict is
> withdrawn. `Cargo.toml` is fixed; the measurements have not been repeated.

Date: 2026-12-13. GPUI 0.3.0 and gpui_platform 0.3.0 (crates.io), Rust 1.100.1.

**Machine:** Apple M4 Pro, 48 GB RAM, macOS 27.2.1, internal display at 120 Hz.

This is an ad-hoc developer machine, not a reference machine, so the numbers are
indicative. **Linux and Windows were not measured**: there was no access to them from
this session.

## How to reproduce

```sh
cd spikes/s1-gpui
cargo build --release
python3 -I measure.py 20 3                     # 20 measured runs after 3 warmups
cargo run --release -- --hold                  # window stays open after scrolling (for `footprint -p`)
cargo run --release --example ime              # manual IME test (GPUI's input example)
```

- **What the app shows:** a 1,200 × 800 window with a `uniform_list` of 1,000,000
  monospace lines (Menlo, generated on demand, like viewport reads) and a status bar.
- **`--measure`:** records timings relative to the harness spawn time
  (`OTWORZ_SPAWN_UNIX_NS`), scrolls 3 lines per frame for 600 frames, prints one JSON
  line and exits.
- **Watchdog:** if no frame arrives for 5 s, the app reports a stall instead of
  hanging.

## Results (20 warm runs, 3 warmups; raw output in `results-warm.txt`)

| Metric | Median | p95 | Target | Verdict |
|---|---|---|---|---|
| Spawn → `main()` | 9.8 ms | 10.8 ms | — | |
| Spawn → GPUI app ready | 90.8 ms | 100.3 ms | — | |
| **Spawn → first frame** | **163 ms** | **169 ms** | < 300 ms warm | ✅ (with runtime shader compilation, see caveats) |
| Rust heap at first frame (counting allocator) | 2.6 MB | 2.6 MB | ≤ 40 MiB | ✅ |
| Rust heap peak after 600 scroll frames | 2.8 MB | 2.8 MB | ≤ 40 MiB | ✅ |
| **CPU frame time, scrolling, p50 / p99** | **0.46 / 0.95 ms** | 0.47 / 1.17 ms | p99 < 8.3 ms | ✅ (about 9× headroom) |
| Frame interval p50 | 8.33 ms | | 120 Hz | Display-bound, as expected |
| Frame interval p99 | 12.5 ms | 16.5 ms | — | Occasional missed vsync. Investigate under the frame benchmark (benchmarks.md §4.3). |

### Process memory (outside the application-managed budget)

| Source | Idle after first frame | After scrolling |
|---|---|---|
| `footprint -p` total (dirty) | 60 MB | 75 MB |
| … IOSurface (window drawables) | 30 MB | 45 MB |
| … malloc (all, including Objective-C and Metal) | 12 MB | 12 MB |
| … reclaimable graphics memory | 64 MB | 40 MB |
| `proc_pid_rusage` `ri_phys_footprint` | 19 MB | 182 MB |

The drawables follow from the window size and backing scale: 2,400 × 1,600 × 4 bytes
≈ 15 MB each, triple-buffered. `ri_phys_footprint` counts reclaimable (purgeable)
graphics memory, so it overstates real pressure. benchmarks.md §3 should report the
`footprint` tool's dirty figure.

### Build and dependencies

| Metric | Value |
|---|---|
| Release binary (line tables) | 12.2 MB |
| Stripped | 8.4 MB |
| Clean release build (M4 Pro, 14 cores) | ~35 s wall |
| Normal dependencies, macOS target | 259 crates |
| Normal dependencies, all targets | 477 crates |
| Crates present in more than one version | 21 |

### Policy check against `deny.toml`

GPUI's dependency tree failed the original policy. After investigation it passes, with
narrow, documented exceptions:

- **`tokio`:** web target only (`wasm-bindgen-futures`). Fixed by limiting the
  `[graph] targets` to the five desktop release targets.
- **`smol`:** used internally by `gpui_platform_linux`. Allowed only through that
  crate (`wrappers`). `xtask check-deps` exempts the GPUI host crate from the runtime
  rule, and our own crates remain banned from it.
- **MPL-2.0 crates:**
  - `cbindgen` is a build-time tool (licence exception, not shipped).
  - `dwrote` and `option-ext` come through `zed-font-kit` on target combinations that
    are never built, and do not appear in any desktop target's tree.

## Exit criteria (roadmap S1)

| Criterion | Status |
|---|---|
| Warm start < 300 ms on all three OSes | ✅ macOS (163 ms). ⏳ Linux, Windows |
| Baseline heap ≤ 40 MiB | ✅ macOS (2.6 MB Rust heap) |
| IME composition works on macOS and Windows | ⏳ manual test: `cargo run --release --example ime` with a Japanese or Chinese input method |
| No blocking defects on Wayland or X11 | ⏳ needs a Linux machine or a CI runner with a GPU or lavapipe |

**Verdict so far: GO on macOS.** ADR-0003 stays *Proposed* until Linux, Windows and IME
are checked.

## Caveats and findings

1. **Runtime shaders.** Xcode's `metallib` tool is missing on this machine, so the
   build uses `gpui_platform/runtime_shaders`, which compiles Metal shaders at
   startup. Production builds will use precompiled shaders (`xcodebuild
   -downloadComponent MetalToolchain`), so 163 ms is an upper bound.
2. **First launch after a build costs about 150–250 ms** extra (macOS code assessment).
   It affects every fresh binary, including a trivial one (160 ms). Benchmarks must use
   warmups, and "first launch after install" must be a separate, reported-only
   metric.
3. **Occlusion stops frames.** In the first harness attempts, one run hung and one
   exited with no output while the desktop was in use. GPUI produces no frames for
   occluded windows. UI benchmarks need a dedicated, visible display and a stall
   watchdog. Benchmark machines must not be in use during runs.
4. **The frame CPU time measurement method** goes from the start of the frame
   (next-frame callbacks run before drawing) to the paint of a final canvas element,
   just before present. It excludes GPU time and present.
5. The text is simple ASCII in one font. Shaping costs for mixed scripts, long lines
   and syntax-coloured runs remain for spike S7 and the frame benchmarks.

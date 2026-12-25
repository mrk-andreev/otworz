# Testing strategy

Status: draft, 2026-12-13.

## 1. Principles

1. **Most correctness is tested headlessly.** The core crates have no GUI, threads or
   clock (architecture.md §1), so the bulk of the tests are fast, deterministic and
   run on every PR on all three OSes.
2. **Every randomized test is reproducible.** A failure prints a seed, and running
   with `SEED=<n>` replays it exactly. GPUI's test macro already follows this
   convention. Property tests take their configuration from
   `otworz_testkit::proptest_config(cases)`, which prints the seed; the test harness
   shows it only for a test that fails.
3. **Use the reference model as the oracle.** Every buffer operation is
   differentially tested against a trivially correct model (`Vec<u8>`).
4. **Real filesystems check the assumptions behind the simulation.** Simulated
   storage gives breadth and determinism. Real filesystems in CI confirm that the
   simulation's assumptions hold.
5. **No sleeps.** Waiting is condition-based under virtual time. A test that needs
   wall-clock time is a benchmark, not a test.

## 2. Test layers

| Layer | Scope | Tooling | Runs |
|---|---|---|---|
| Unit | Functions and modules in core crates | `cargo test` / `cargo nextest` | PR, all OSes |
| Property | Invariants of the piece tree, line index, search, selections | `proptest` | PR (short), nightly (long) |
| Differential | Piece tree against `Vec<u8>`; search against a naive scan; line index against a full count | `otworz-testkit::reference` + proptest | PR / nightly |
| Simulation | Editor and jobs against `SimStorage` with faults, latency and crashes, under seeded scheduling | `otworz-testkit::sim`, GPUI `TestDispatcher` | PR (100 seeds), nightly (10k seeds) |
| Fuzz | Op sequences, UTF-8 decoding and display mapping, regex chunking, lexers | `cargo-fuzz` (libFuzzer) | Nightly, continuous corpus |
| Process | Single-instance hand-off, `--new-window`, `--wait`, stale-endpoint recovery, simultaneous first launches | Real binaries spawned with an isolated runtime dir | PR, all OSes |
| UI (headless) | Views, keyboard and mouse flows, focus, dialogs | GPUI `TestAppContext` / `VisualTestContext` plus the Otworz facade (§4) | PR, all OSes |
| Visual | Screenshots of key states | GPUI `HeadlessAppContext::capture_screenshot` (real renderer) | PR on macOS and Linux; nightly on all OSes |
| Filesystem integration | Real FS semantics: save, rename, metadata, faults | loop images, containers, native runners (§7) | Nightly, plus on PRs touching `otworz-storage` |
| Crash consistency | Power loss during save | `dm-log-writes` replay (§7.4) | Weekly |
| Performance | Micro and end-to-end benchmarks | criterion, instruction counts, `xtask bench` | PR (instruction counts), nightly (wall clock on dedicated hardware) |

## 3. GPUI's existing testing infrastructure

This section was checked against `zed-industries/gpui` at `main` on 2026-12-13. It
must be re-verified against the exact version pinned in spike S1, because the
crates.io release (0.3.0) lags `main`.

| Capability | GPUI provides | Source (verified) | Gap for Otworz |
|---|---|---|---|
| Deterministic scheduling | `#[gpui::test]` with `seed`, `seeds(...)`, `iterations`, `SEED` and `ITERATIONS` env vars, `PENDING_TRACES=1` | `.agents/skills/gpui-test/SKILL.md`, `gpui_macros/src/test.rs` | None. Otworz builds on this. |
| Virtual time | `advance_clock(Duration)`, `run_until_parked()` | `app/test_context.rs`, `app/headless_app_context.rs` | Real I/O threads are invisible to the scheduler, so `SimStorage` must deliver completions as scheduler tasks (architecture.md §5). |
| Property tests | `#[gpui::property_test]` integrating proptest with the scheduler seed | `gpui_macros/src/property_test.rs` | None |
| Mock platform | `TestAppContext` with `TestPlatform`: windows, prompts, path pickers, clipboard, displays, scale factor | `app/test_context.rs` (`simulate_prompt_answer`, `simulate_new_path_selection`, `simulate_window_resize`, …) | None |
| Input automation | `simulate_keystrokes("cmd-s")`, `simulate_input`, `simulate_mouse_move/down/up/click`, `dispatch_action` | `VisualTestContext` in `app/test_context.rs` | Locator-based clicking (§4.1) |
| Element lookup | `.debug_selector(..)` on elements and `VisualTestContext::debug_bounds(selector)`. Recorded only in test or debug builds with `test-support`. | `elements/div.rs`, `app/test_context.rs` | It is a flat string map, so there is no role or name query, and no hierarchy. |
| Accessibility tree | `.role()`, `.aria_label()`, `.aria_toggled()`, … exposed to the OS through AccessKit | `docs/src/app/accessibility.md` | Not verified: whether tests can read the AccessKit tree directly. That is spike S6. |
| Screenshots | `HeadlessAppContext::capture_screenshot(window) -> RgbaImage` using real renderers (Metal, D3D11, wgpu); `VisualTestAppContext` (macOS) | `app/headless_app_context.rs`, `gpui_visual_tests/README.md` | Baseline management and diff reports. GPUI's own catalog (`gpui_visual_tests`) is `publish = false`, so Otworz reuses its approach and not the crate: per-platform baselines and a tolerance of ≤ 2 per channel on the same platform. |
| Traces | Not found | — | Must be built (§4.5). |

**Conclusion:** GPUI already covers about 70% of what a Playwright-like framework
needs: determinism, virtual time, input simulation, a mock platform and real-renderer
screenshots. Otworz adds a **thin facade** on top: locators, auto-wait assertions,
traces and session isolation. It is **not** a separate driver process or an OS-level
automation framework. A reusable cross-application automation framework is a
*Later* item and is evaluated separately (roadmap).

## 4. Otworz UI test facade (`tests/ui`, later perhaps `otworz-uitest`)

### 4.1 Semantic locators

Lookup works in this order of preference:

1. **Role and name** (`get_by_role(Role::Button, "Save")`), backed by the AccessKit
   tree if spike S6 confirms access to it. Otherwise it is backed by a test-only
   registry that Otworz's own widgets fill in alongside `.role()` and `.aria_label()`.
2. **Test ID** (`get_by_test_id("status-bar.encoding")`), backed by `debug_selector`.
3. **Text in the editor** (`editor.locate_text("ERROR 42")`), resolved through the
   editor model, not pixels. It returns the byte range and the screen bounds.

A locator is lazy and is resolved again at each use, as in Playwright, so it survives
re-renders.

### 4.2 Keyboard and mouse automation

- `press("cmd-s")` and `type_text("hello")` wrap `simulate_keystrokes` and
  `simulate_input`. A platform-neutral `primary-` modifier maps to `cmd` on macOS and
  `ctrl` elsewhere.
- `locator.click()` resolves bounds, then calls `simulate_click` at the centre.
  `drag(from, to)` produces mouse down, move and up.
- IME composition is simulated through the platform input handler. Whether the test
  platform supports marked text is to be verified in spike S6.

### 4.3 Automatic waiting

`expect(locator).to_have_text("…")` loops: `run_until_parked()`, then check, then
`advance_clock(step)`. It stops at a virtual-time timeout (default 5 s virtual). There
is no wall clock and no sleep. A timeout failure prints the last observed state and
the pending task traces (`PENDING_TRACES`).

### 4.4 Screenshot assertions

- `expect(window).to_match_screenshot("open-large-file")` renders with
  `HeadlessAppContext`. The test uses bundled fonts (no system fonts), a fixed scale
  factor, fixed theme colours and no cursor blinking.
- **Baselines are per OS** (`tests/ui/__screenshots__/<os>/<name>@<scale>x.png`),
  because antialiasing differs between platforms, as GPUI's own visual tests note.
- **Tolerance:** ≤ 2 per channel per pixel on the same OS, with a count of differing
  pixels allowed per test (default 0). `UPDATE_SCREENSHOTS=1` regenerates baselines.
  Diffs are written as expected, actual and diff images into the trace.
- Screenshot tests are few: key layouts only, about 30. Behaviour is asserted
  semantically, never through pixels.
- **As built (2026-12-19):** `Ui::assert_screenshot` in `crates/otworz-app/src/pane/tests.rs`,
  with baselines in `crates/otworz-app/tests/ui/__screenshots__/<system>/` and diffs in
  `target/ui-traces/<name>/`. Three tests so far, macOS only. They use the system font,
  not a bundled one, which draws text a little differently in each major macOS version
  and on each processor. So on macOS `<system>` is `macos-<major>-<arch>`, for example
  `macos-26-aarch64`, and a system without such a folder is not compared. The CI runners
  have their own (macOS 15 Intel and 26 arm64): their images come from the
  `ui-traces-<runner>` artifact that a failed CI run keeps. The status bar is left out,
  because it shows a temporary path.

### 4.5 Execution traces

Each UI test records a trace to `target/ui-traces/<test>/<seed>/`:

- every facade action, with its virtual timestamp;
- the dispatched actions and keystrokes;
- a `DisplaySnapshot` dump (text, cursors, selections) after each action;
- storage operations from `SimStorage`;
- screenshots, on failure or when `TRACE_SCREENSHOTS=1` is set.

`xtask trace-view <dir>` renders this as a static HTML timeline. CI keeps traces
only for failed tests. The trace format is JSON Lines plus PNGs, so it is
diffable.

### 4.6 Isolated sessions

Each test builds a fresh `App` with:

- a temporary settings and data directory;
- `SimStorage`, or a temp-dir-rooted `OsStorage` for integration tests;
- fixed fonts, locale, theme and scale factor;
- its own clipboard, and no access to the real OS clipboard.

Tests share no global state, so `cargo nextest` runs them in parallel processes.

### 4.7 Example (illustrative sketch)

```rust
#[gpui::test(iterations = 20)]
async fn edit_and_save_large_file(cx: &mut TestAppContext) {
    let session = Session::new(cx)
        .with_file("/big.log", Generated::log_lines(seed(), 10 * GIB)) // lazily generated
        .with_latency(StorageProfile::Nfs { rtt_ms: 20 })
        .open("/big.log");

    session.expect(session.editor()).to_show_line_starting_with("2026-").await;
    session.press("primary-end");                       // jump to end, file not indexed
    session.type_text("\nappended");
    session.press("primary-s");
    session.expect(session.get_by_test_id("status-bar.save")).to_have_text("Saved").await;
    session.storage().assert_file_tail("/big.log", b"\nappended");
    session.assert_memory_budget(); // counting allocator ≤ budget
}
```

## 5. Deterministic simulation

`otworz-testkit::sim` provides:

- **`SimStorage`:** an in-memory filesystem whose files can be lazily generated, so
  they can be "1 TB" without allocating. Per-operation latency distributions, error
  injection by rule ("the 3rd write to path X returns ENOSPC after 1,000 bytes"),
  hangs (an operation never completes until released), short reads and writes,
  ESTALE, and external mutation events (append, truncate, replace, in-place write).
- **Crash points:** a simulated crash drops unflushed writes according to a
  configurable model. Possible models are "lose everything since the last fsync" and
  "lose or reorder unflushed writes". The journal and save path are then checked for
  recoverability.
- **Scheduling:** all completions go through GPUI's `TestDispatcher` in app-level
  tests. Core-only tests use a minimal deterministic executor in `testkit`, so
  interleavings are seed-controlled.

**As built (2026-12-17):** `otworz-testkit::SimDisk` is one file in memory that a save
writes into and the document reads from at the same time. It can run out of space,
fail any chosen operation and shorten sequential writes, and it remembers what was
synced, for "lose everything since the last sync". `otworz-editor::save` tests run
in-place and new-file saves against it under proptest (`save::faults`), including a
check that the in-place order never overwrites bytes still to be read. The rest of the
list above (latency, hangs, external mutation, seeded scheduling) is not built yet.

Example invariants:

- A save that completes leaves the target bytes equal to the snapshot.
- A save that fails at any point leaves the target bytes equal to the original.
- The UI thread never issues a blocking storage call.
- Memory budgets hold after every step.

## 6. Property, differential and fuzz testing

- **Differential buffer test:** random sequences of insert, delete, replace, undo,
  redo, snapshot and save, applied to both the piece tree and `Vec<u8>`. Afterwards
  the test compares bytes, length, line counts (where known), offset-to-line
  mappings and search results. Inputs are biased towards boundaries: page edges,
  piece edges, CRLF split across pieces, invalid UTF-8 sequences split across pieces,
  empty documents, and 0-byte or 1-byte pieces.
- **Line index:** the result after any sequence of edits and partial scans equals a
  full recount.
- **Search:** chunked search equals a naive scan for every chunk size and every
  overlap. Regexes are generated with a max-length bound.
- **Display mapping:** byte offset to visual position and back round-trips for
  arbitrary bytes.
- **Lexer resumption:** for every lexer and arbitrary input, the tokens produced by
  resuming from any stored checkpoint state equal the tokens from lexing from the
  start. After an edit, incremental relexing equals a full relex. For line-local
  lexers (logs, JSON), lexing from any line start equals lexing from the start.
- **In-place override:** for random edit scripts (growing, shrinking, mixed), an
  in-place write produces the same bytes as a fresh write. Run under SimStorage crash
  points, it documents which states a crash can leave behind.
- **Fuzz targets:**
  - `ops` (an op sequence decoded from bytes);
  - `display_decode`;
  - `search_chunked`;
  - `line_index`;
  - `lexers`: every lexer on arbitrary bytes, with a time cap, to find hangs and
    panics.
  The corpus is stored as a CI artifact. Crashes are minimized and turned into
  regression tests.
- **Optional reference model:** `ropey` can serve as a second reference for
  char-index APIs, but only as a dev-dependency.

## 7. Filesystem integration testing

### 7.1 Matrix

| Filesystem | Runner | How | Priority |
|---|---|---|---|
| ext4, XFS, Btrfs | Linux VM runner (GitHub-hosted Ubuntu) | Loop-device images (`truncate` + `mkfs` + `mount -o loop`), with sudo on the runner. Docker is not needed. | MVP |
| exFAT, NTFS (ntfs3) | Linux VM runner | Loop images (`mkfs.exfat`, `mkfs.ntfs`) | v1 |
| APFS | macOS runner | `hdiutil create -fs APFS` disk image, then attach | v1 |
| NTFS (native), ReFS (optional) | Windows runner | VHDX via `New-VHD` / `diskpart`, or the system drive | v1 |
| exFAT on macOS and Windows | macOS and Windows runners | Disk image or VHDX formatted exFAT | v1 |
| NFSv3 / NFSv4 | Linux VM runner | Server in a container (Testcontainers), kernel client mounted on the runner host | v1 |
| SMB 2/3 | Linux runner (Samba container, `cifs` mount); Windows runner (local share) | Testcontainers plus host mount | v1 |
| FUSE | Linux runner | Purpose-built test FUSE filesystem in `xtask` (`fuser`) that injects latency, errors and hangs, and generates huge files lazily | MVP |
| Object storage | Linux runner | MinIO container plus `mountpoint-s3` and `rclone mount` | v1 |

**Note on containers:** the kernel NFS and SMB *clients* must run on the runner host,
because mounting requires host privileges. Containers provide only the servers.
Testcontainers (the Rust `testcontainers` crate) manages the server lifecycle from
inside `cargo test`. APFS cannot be tested in Docker at all: Docker on macOS runs a
Linux VM.

### 7.2 Network conditions

- **Latency and jitter:** `tc qdisc ... netem delay 50ms 10ms` on the container
  network interface. Alternatively, Toxiproxy in front of TCP-based NFS and SMB, which
  gives latency and bandwidth limits and also lets a test cut the connection.
- **Disconnections:** pause or kill the server container mid-read or mid-save. Test
  both hard and soft NFS mounts.
- **Assertions:** the UI stays responsive, which a UI-thread heartbeat checks (no
  frame gap > 100 ms). Stalled-storage status appears within 2 s, and no data is
  lost.

### 7.3 Fault scenarios (each a named test)

| Scenario | Technique |
|---|---|
| Disk full during save | Small loop image (e.g. 64 MiB) filled to near capacity; also SimStorage |
| Short and partial writes | FUSE test FS; SimStorage |
| EIO on read or write | `dm-error` / `dm-flakey` device-mapper targets on Linux; FUSE test FS |
| Slow disk | `dm-delay` |
| Concurrent external modification | A helper process appends, rewrites in place or truncates while the editor reads or saves |
| Log rotation | Both `logrotate` modes: create (rename + new file) and copytruncate |
| File replaced by another editor's atomic save | Helper performs temp + rename |
| Permission changes mid-session | `chmod` / ACL change before save |
| Hard links and symlinks | Save through a symlink; save a file with 2 links |
| Files larger than RAM | §7.5 |

### 7.4 Crash consistency (save integrity)

- **Linux:** use `dm-log-writes` to record every block write of a save on a test
  device, then replay to each flush/FUA point and to points in between. At every
  replay point, mount the filesystem and check that the target is either the complete
  old content or the complete new content. This is the technique `xfstests` and
  CrashMonkey use. Run on ext4, XFS and Btrfs weekly.
- **macOS and Windows:** process-kill tests only. The process is killed at random
  points during a save, with `kill -9` or `TerminateProcess`, and the same invariant
  is asserted. Power-loss simulation is not available there, and this limitation is
  documented.
- **As built (2026-12-14):** `crates/otworz-editor/tests/killed_saves.rs` does this on
  every system. A child process saves a changing file again and again, and the parent
  kills it at a random point of a save. The file must then be exactly the last version
  that the child reported as saved, or the next one. `cargo test` kills 20 times, and
  `KILLS=500 SEED=<n>` sets more. The moments also depend on the machine, so a seed
  does not repeat a failure exactly. The test fails if no kill hit a save. It covers the
  save code, not the window around it.

### 7.5 Files larger than physical memory

- **CI:** runners have 7–16 GB of RAM. Tests use a 32 GB generated file on runner disk
  where space allows, and Linux tests constrain the process with a cgroup v2
  `memory.max` (e.g. 512 MiB via `systemd-run --scope -p MemoryMax=512M`). Page cache
  is charged to the cgroup, so this genuinely creates "file larger than memory"
  conditions with small files.
- **Terabyte-scale files:** the FUSE test FS serves a deterministic, generated 1–16 TB
  file without storing it, which checks correctness at scale. Real-device 1 TB
  benchmarks run only on the dedicated benchmark machine (benchmarks.md §2).

## 8. Performance regression testing

See [benchmarks.md](benchmarks.md). The summary for CI:

- **PR gate:** instruction-count microbenchmarks (`iai-callgrind`-style, Linux only)
  for piece-tree operations, line-index scanning and search kernels. They are
  deterministic, so the gate is ±2%.
- **PR gate:** a deterministic memory-budget test. A counting allocator in headless
  tests checks peak heap usage while viewing generated 10 GB and 1 TB (simulated)
  files.
- **Nightly:** wall-clock end-to-end benchmarks on a dedicated, self-hosted machine
  for each OS. Results are stored as JSON, trends are charted, and an alert fires on
  regression beyond the noise band.

## 9. CI layout

| Workflow | Trigger | Jobs |
|---|---|---|
| `ci.yml` | PR, push | fmt, clippy (`-D warnings`), `cargo deny`, `xtask check-deps`, nextest on macOS, Linux and Windows, short property and simulation tests, headless UI tests, instruction-count benches, memory-budget tests; calls `package.yml` |
| `package.yml` | Called by `ci.yml` and `release.yml` | Release build and packages for every platform, `packaging/verify/*` checks, Linux package installs on clean distributions. Publishes nothing |
| `release.yml` | `v*` tag | Calls `package.yml`, then publishes the GitHub Release |
| `visual.yml` | PR (macOS, Linux), nightly (all) | Screenshot tests |
| `fs-matrix.yml` | Nightly; PRs touching `otworz-storage` or save code | §7.1 matrix |
| `fuzz.yml` | Nightly | Each fuzz target for N minutes; corpus artifact |
| `soak.yml` | Nightly | Long property and simulation runs (10k seeds) |
| `crash.yml` | Weekly | dm-log-writes replay |
| `bench.yml` | Nightly on self-hosted runners | End-to-end benchmarks |

**Linux from a Mac (2026-12-18).** Only `ci.yml` exists so far. Until it runs, Linux is
checked in a container (arm64, the native architecture of Apple Silicon), with
lavapipe for the UI tests and the DejaVu font the app asks for:

```sh
docker run --rm -v "$PWD":/src:ro -v otworz-linux-target:/target \
  -v otworz-linux-cargo:/usr/local/cargo/registry -e CARGO_TARGET_DIR=/target \
  -w /src rust:1-bookworm sh -c '
    apt-get update -qq && apt-get install -y -qq libfontconfig-dev libwayland-dev \
      libxkbcommon-x11-dev libx11-xcb-dev mesa-vulkan-drivers libvulkan1 fonts-dejavu-core
    cargo clippy --locked --workspace --all-targets -- -D warnings &&
    cargo test --locked --workspace --all-targets'
```

The UI tests are written with the keys and menu labels of macOS. `on_this_os` and
`as_on_mac` in `crates/otworz-app/src/pane/tests.rs` translate them, so one test
checks both systems. The screenshot tests are ignored on Linux until their baselines
are made on the CI image, because lavapipe's pixels depend on the Mesa version. GPUI
0.3 has no off-screen renderer for Windows, so there the UI tests do not compile.

## 10. Conventions

- Test names state behaviour: `save_leaves_original_intact_on_enospc`.
- Each test of a requirement states it: `// covers: FR-SAVE-5`.
- **Flaky tests are bugs.** A flaky test is quarantined within 24 h with an issue
  link, and fixed or deleted within 2 weeks. Retries are not allowed in the PR gate.
- Fixtures are generated by `xtask fixtures`, never committed. The only exception is
  small hand-written edge-case files under 64 KiB. Note: the current `.gitignore`
  ignores `*.log` and `bin/`/`lib/`-named directories through its Python template, so
  check that fixtures and test sources are not silently ignored.

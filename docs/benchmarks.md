# Benchmarks: targets and methodology

Status: draft, 2026-12-13. **No result in this document has been measured yet.**
Every number is a target until `xtask bench` produces an artifact for it on
reference hardware.

## 1. Rules

1. A performance claim in docs, README or release notes must link to a benchmark
   artifact: JSON results, environment, commit. Otherwise it is phrased as a target.
2. Each result states its **cache state** (cold or warm), **storage** (device, FS,
   local or network), **file shape** (size, line-length distribution) and **what was
   measured** (engine, frame, end-to-end).
3. Application memory is reported apart from OS page cache, mapped files and GPU
   memory.
4. Initial rendering (first viewport) and full-file processing (index, search, save)
   are separate metrics. Never report one as the other.
5. Comparisons with other editors use the same machine, file and cache state, and a
   documented protocol (§8).

**Harness as built (2026-12-17):** `cargo xtask bench SUITE` writes
`target/bench/SUITE/<unix-time>-<commit>.json`. Engine suites
(`crates/otworz-editor/benches/engine.rs`): `first_viewport` (simulated 1 MB to 1 TB,
plus `--file`), `memory` (§3 steps 1–4 and the edits of step 5, without the save, on a
simulated file of `--size`, default 16 GiB), `edit` (engine latency of typing), `search`
and `index` (a generated 1 GB `log` file, warm), `replace` (Replace All on a simulated
log of `--size`, default 256 MiB: the pass, screens after it, and screens through 1 to 8
Replace Alls on top of each other, ADR-0028). App suites, which open windows and
need a visible display: `startup` and `handoff`, from process spawn to the frame after
the first rows of a one-line file, reported by the app when `OTWORZ_REPORT_FRAMES` is
set. `frames` (2026-12-18) drives the off-screen window of the UI tests in a release
build (`crates/otworz-app/src/pane/tests/frames.rs`), so it needs no display: CPU time
of the UI thread per frame while scrolling 10 MB of Python and a 1 GiB single line
(§4.3), and the time from a key to the first drawn frame with its character in the
middle of a 100 MB log (§4.4). A frame there is input handling, layout, shaping and
paint; encoding for the GPU and presenting are not in it, and neither is the 100 GB
page-down workload, which needs REF-LINUX. Not built yet: cold-cache runs, save
throughput, process footprint, and runs on the REF machines. Reports name the machine
given with `--machine`, or "unlisted".

## 2. Reference environments

| ID | Machine | Purpose |
|---|---|---|
| REF-MAC | Apple Silicon laptop (e.g. M-series, 16 GB, internal NVMe), macOS current | Primary for latency and startup |
| REF-LINUX | x86-64 desktop, 16 GB, PCIe 4 NVMe (≥ 2 TB free), 7200 rpm HDD (≥ 2 TB), ext4 and XFS partitions, 1 GbE | 1 TB benchmarks, HDD, network FS |
| REF-WIN | x86-64, 16 GB, NVMe, NTFS, Windows 11 | Windows parity |
| REF-NAS | NFS and SMB server on 1 GbE, plus `tc netem` profiles: LAN (0.5 ms), WAN (20 ms), bad (100 ms, 1% loss) | Network storage |
| CI | GitHub-hosted runners | Instruction counts and memory-budget tests only. No wall-clock gating, because the runners are too noisy. |

The exact models are recorded in `bench/machines/*.toml` once purchased or chosen.
**The targets are validated on these machines only.** Slower hardware gets reported
numbers, not guarantees.

## 3. Memory accounting

| Quantity | How measured | Target applies? |
|---|---|---|
| **Application-managed heap** (current and peak) | Counting `#[global_allocator]` wrapper, enabled in bench builds, exported via a debug endpoint or trace | **Yes: < 128 MiB in viewing mode** |
| Otworz page cache occupancy | Internal counter (part of the above) | Reported |
| Process physical footprint | macOS: dirty total from `footprint -p <pid>`. `ri_phys_footprint` includes reclaimable graphics memory and overstated real use by up to ~100 MB in S1; Linux `PSS`/`USS` from `/proc/self/smaps_rollup`; Windows private working set (`PROCESS_MEMORY_COUNTERS_EX2`) | Reported, informational |
| GPU memory | Platform tools (Metal `currentAllocatedSize`, DXGI budget queries); best effort | Reported |
| OS page cache attributable to the file | Linux: `fincore`/`mincore` on the file; macOS: `mincore`; Windows: not available | Reported |

The memory benchmarks are:

1. Open a 1 TB file and view its first page.
2. Scroll through 10,000 random positions.
3. Run a full literal search.
4. Run a full index scan.
5. Make 100,000 random edits, then save.

Peak and steady-state heap are recorded at each step.

## 4. Metrics and procedures

### 4.1 Startup latency (NFR-PERF-1)

- **Definition:** time from `posix_spawn` or `CreateProcess` of `otworz` (no file
  argument) to the first frame *presented*. The end point is the frame callback after
  present, logged by the app with a monotonic timestamp that the harness reads.
- **Variants:**
  - *warm*: the binary and libraries are in the page cache; median of 30 runs after 3
    warmups.
  - *cold*: after a cache drop (§6); 10 runs.
  - *first launch after install*: on macOS this includes Gatekeeper; reported only.
    S1 found that macOS also assesses every freshly built binary on its first launch
    (+150–250 ms, even for a trivial program), so warmups after each build are
    mandatory.
- **Visibility:** GPUI produces no frames for occluded windows. UI benchmarks run on a
  dedicated, visible display with a stall watchdog (S1 harness:
  `spikes/s1-gpui/measure.py`).
- **Target:** warm < 300 ms on REF-*. Cold is reported. It becomes a target after
  spike S1.
- **Hand-off (single instance, NFR-PERF-1a):** from `otworz FILE` spawn while an
  instance runs, to the new tab's first content frame. Target < 150 ms warm.
- **Breakdown spans:** process init, GPUI app init, font loading, GPU device creation,
  window creation, first layout, first present.

### 4.2 Time to first viewport (NFR-PERF-2)

- **Definition:** from process spawn with `otworz FILE` to the first presented frame
  that contains file text. The app emits a `first_content_frame` trace event.
- **Files:** 1 MB, 100 MB, 10 GB, 100 GB and 1 TB (§5). The viewport is at offset 0,
  at end of file (`+end`), and at 50% (`+@50%`).
- **Cache:** cold (the file pages are evicted) and warm.
- **Target:** < 500 ms for 100 GB local NVMe, cold, offset 0 and end. The **size
  invariance criterion** requires that, for the same device, the 1 TB result is within
  10% of the 1 MB result plus the device's random-read latency. It is the key
  architectural property and matters more than the absolute number.
- **Network:** reported per REF-NAS profile, with the expected bound
  `local_result + 3 × RTT + server cold read`.

### 4.3 Frame time while scrolling (NFR-PERF-5)

- **Definition:** CPU time from the start of the frame (input dispatched) to the GPU
  commands submitted, per frame, from GPUI frame timing or Otworz trace spans.
- **Workloads:**
  - continuous smooth scroll through 10 MB of short lines, highlighted Python;
  - the same through a 1 GiB single-line file, scrolled horizontally;
  - page-down × 1,000 on a 100 GB file with a cold cache. Frames showing placeholders
    count, and frames must never wait for I/O.
- **Target:** p99 < 8.3 ms, p99.9 < 16.6 ms. On top of that, the number of frames
  where the UI thread was blocked on I/O is **0**, checked with an instrumented build.

### 4.4 Editing latency (NFR-PERF-3, NFR-PERF-4)

Three distinct numbers:

| Metric | Definition | Target |
|---|---|---|
| Engine latency | `editor.handle(insert_char)` entry to new snapshot available (excludes layout) | p99 < 1 ms; expected ≪ 100 µs |
| Input-to-frame | OS input event timestamp to the frame containing the edit submitted | p99 < 1 refresh interval |
| Keystroke-to-photon | Physical key to pixel change, measured with high-speed camera or photodiode rig | Informational only; reported against Zed, Sublime and VS Code |

Workloads: typing at 30 chars/s in the middle of a 100 MB file, in a file with
100,000 prior edits, in a 1 GiB line, and with 100 cursors (v1).

### 4.5 Search throughput (NFR-PERF-8, NFR-PERF-9)

- **Definition:** bytes of document scanned per second, from "search started" to
  "search complete" (count of all matches), excluding UI.
- **Baselines on the same file, device and cache state:**
  - device bandwidth: `fio --rw=read --bs=4M --direct=0` (cold);
  - `rg -c NEEDLE FILE` (ripgrep), cold and warm;
  - `grep -c -F`, for reference.
- **Needles:**
  - rare literal (0–10 matches);
  - frequent literal (one per line);
  - case-insensitive literal;
  - regex `\d{4}-\d{2}-\d{2}T\S+ ERROR` (v1).
- **Targets:**
  - cold, rare literal: ≥ 80% of `fio` bandwidth;
  - warm, rare literal: ≥ 50% of ripgrep (provisional; ripgrep is a highly tuned
    tool);
  - regex: reported against ripgrep, no absolute target.

### 4.6 Indexing throughput

- **Definition:** full line-index scan time, from document open to "indexed 100%".
- **Target:** ≥ 80% of `fio` bandwidth, cold. Also measured with concurrent
  scrolling, to confirm that viewport reads are not starved, with a p99 viewport
  fetch below 50 ms while the scan runs.

### 4.7 Save throughput

- **Definition:** from save start to `rename` complete plus directory fsync.
- **Workloads:**
  - 1 edit at offset 0 of a 10 GB file;
  - 1 edit at end of file;
  - 100,000 scattered edits;
  - 1 TB on REF-LINUX.
- **Target:** ≥ 70% of `cp`-equivalent copy bandwidth on the same device. The source
  and the temp file are on the same device, so the expected ceiling is about half the
  sequential bandwidth.

### 4.8 Slow and unreliable storage

| Scenario | Measurement | Target |
|---|---|---|
| Open on WAN profile (20 ms RTT) | First viewport | < 500 ms + 3 × RTT + server read |
| Server paused mid-scroll | Max UI frame gap (heartbeat) | < 100 ms |
| Server paused | Time to "storage stalled" indicator | ≤ 2 s |
| Server resumes | Time to recover and refill viewport | ≤ 1 s after server resume |
| Hard-mount hang during save | UI frame gap; abandoned thread count; data loss | < 100 ms; ≤ cap; none |

## 5. Datasets

All datasets come from `xtask fixtures --seed N`. They are deterministic and never
committed.

| ID | Shape | Sizes |
|---|---|---|
| `log` | Timestamped log lines, 80–200 bytes, ASCII, ~1 match per 10⁶ lines for the rare needle | 1 MB … 1 TB |
| `longline` | One line of minified JSON | 1 MB, 100 MB, 1 GiB, 10 GiB |
| `mixed` | UTF-8 multi-script text with 0.01% invalid bytes and CRLF/LF mix | 1 MB … 10 GB |
| `source` | Python, JSON and CSV generated from templates, including multi-line constructs (triple-quoted strings, quoted CSV newlines) | 100 KB, 10 MB, 100 MB, 10 GB |
| `binaryish` | Random bytes with sparse newlines | 1 MB … 10 GB |
| `csv` | Wide CSV | 1 GB, 100 GB |

- **1 TB on a real device:** generated once onto the REF-LINUX benchmark volume, with
  its checksum recorded.
- **1 TB to 16 TB synthetic:** served by the FUSE generator filesystem
  (testing.md §7.5). It is used for correctness and memory benchmarks only, not for
  throughput claims, since FUSE overhead dominates.
- **Sparse files** (holes) are not used for throughput measurement. They read as zeros
  without device I/O.

## 6. Cold and warm cache procedures

| OS | Cold procedure | Notes |
|---|---|---|
| Linux | `sync; echo 3 > /proc/sys/vm/drop_caches` (root), or per-file `posix_fadvise(DONTNEED)` via `xtask evict FILE` | Per-file eviction is preferred because it leaves the binary warm |
| macOS | `sudo purge` | Purges all caches, including the binary's, so the result is a cold start of everything. Reported as such. |
| Windows | Per-file: open with `FILE_FLAG_NO_BUFFERING` to flush, or use RAMMap "Empty Standby List" (Sysinternals) | Document the tool version |
| Any | Use a file ≥ 2 × RAM and measure a region not touched recently | Fallback |

Warm means the same operation was run 3 times before measuring, and the file pages
are resident (checked with `fincore` where available).

## 7. Statistics and regression detection

- At least 30 iterations for warm measurements and 10 for cold, with
  machine-specific overrides. The report gives median, p95 and p99 with bootstrap 95%
  confidence intervals, and min/max.
- Percentiles (p99) of latency metrics come from ≥ 10,000 samples within a run, not
  from 30 runs.
- **Regression rule (nightly):** a metric regresses when the median is outside the
  rolling noise band (the last 20 nightlies' median ± 3 MAD) for 2 consecutive
  nights. That opens an issue automatically.
- **Pinned noise sources:** CPU governor `performance`, no turbo changes, laptops on
  AC, background services minimal, fixed display refresh, and the screen
  never asleep during UI benchmarks.

## 8. Competitor comparison protocol

- **Editors:** Zed, VS Code, Sublime Text, EmEditor (Windows), and a large-file
  viewer (klogg) where relevant. Use the latest stable version and default settings,
  and record the version and settings.
- **Metrics measured externally** (equal treatment, no app instrumentation):
  - startup and first viewport by screen-capture timing at 240 fps, or by polling
    accessibility APIs for the presence of the first line text, with the spawn time as
    the start;
  - peak process footprint (§3);
  - whether the file opens at all, and how long until editing is possible.
- **Files:** `log` at 100 MB, 1 GB, 10 GB, 100 GB and 1 TB; `longline` at 100 MB and
  1 GiB.
- **Publication rule:** publish raw data and scripts. Name versions and dates. Report
  where competitors win, for example warm search on small files where in-memory
  editors should be faster.

## 9. Report format

`target/bench/<suite>/<timestamp>-<commit>.json`:

```json
{
  "commit": "…", "machine": "REF-LINUX", "os": "…", "fs": "xfs", "device": "…",
  "suite": "first_viewport", "dataset": "log", "size": 100000000000,
  "cache": "cold", "iterations": 10,
  "metrics": { "first_content_frame_ms": { "median": 0, "p95": 0, "p99": 0, "ci95": [0, 0] } },
  "memory": { "heap_peak_bytes": 0, "footprint_peak_bytes": 0, "page_cache_file_bytes": 0 }
}
```

## 10. Target status

| Target | Status | Confidence before measurement | Biggest risk |
|---|---|---|---|
| Startup < 300 ms | Unvalidated | Medium on macOS, low-medium on Linux cold | GPU init, font discovery (S1) |
| First viewport 100 GB < 500 ms | Unvalidated | High (O(viewport) by design) | Hidden O(n) steps, e.g. file identity or fingerprint reads on network FS |
| Engine edit p99 < 1 ms | Unvalidated | High | Piece explosion after millions of edits |
| Frame p99 < 8.3 ms | Unvalidated | Medium | Shaping long lines; highlight span merging |
| Heap < 128 MiB viewing | Unvalidated | Medium | GPUI baseline heap unknown (S1) |
| 1 TB benchmark | Unvalidated | High for viewing, medium for save (time) | Benchmark hardware availability |
| Search ≥ 80% bandwidth | Unvalidated | High for rare literals | Frequent-match result handling overhead |

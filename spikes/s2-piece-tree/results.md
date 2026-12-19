# Spike S2: piece tree and page cache. Results

Date: 2026-12-13. Apple M4 Pro, macOS 27.2.1, Rust 1.100.1, release build. This is a
developer machine, not a reference machine. Raw output is in `results.md`.

## What was built

- **`tree.rs`:** a persistent (copy-on-write, `Arc`) B+tree of 24-byte pieces.
  - The source tag is packed into the top bit of the start offset.
  - Summaries hold the byte count and newline count, where the newline count may be
    unknown.
  - Typing coalesces into the previous piece.
  - Deletes rebalance by merging underfull siblings.
- **`add_log.rs`:** append-only storage in 64 KiB `Arc` chunks. A snapshot clones
  the chunk list. Appending after a snapshot copies at most one chunk.
- **`cache.rs`:** CLOCK page cache with a byte budget.
- **`document.rs`:** `pread`-backed reads through the cache. Snapshots are O(1).

## Correctness

The differential property tests (`tests/differential.rs`) apply random insert,
delete and snapshot sequences to the tree and to a `Vec<u8>`.

- **Coverage:** 2 × 2,000 cases, with fan-out 4 and 16-byte pages to force splits,
  merges and page-boundary reads.
- **Checked after each step:** tree invariants (uniform depth, no empty nodes, fresh
  summaries, no zero-length pieces).
- **Checked at the end:**
  - the final content;
  - every 13-byte window;
  - all held snapshots still unchanged;
  - newline counts wherever they are known.

**Mutation check:** I injected four bugs. Three were caught:

- off-by-one in delete trimming;
- disabled typing coalescing;
- wrong newline split.

The fourth, a changed merge threshold, affects tree shape only, not correctness, as
expected.

## Results

### 1M random edits on a 100 MB original (80% insert 1–16 B, 20% delete 1–64 B)

| Fan-out | Edit p50 / p99 / p99.9 / max (µs) | Depth | Tree B/piece | Heap MiB | Warm 16 KiB read p99 (µs) | Snapshot (µs) | 1st edit after snapshot (µs) |
|---|---|---|---|---|---|---|---|
| 16 | 0.29 / 0.71 / 1.6 / 78 | 6 | 46.4 | 98.6 | 5.5 | 1.8 | 16.0 |
| 32 | 0.25 / 0.58 / 1.6 / 78 | 5 | 40.3 | 88.4 | 5.3 | 2.9 | 15.9 |
| **64** | **0.25 / 0.62 / 1.6 / 103** | **4** | **37.4** | **83.6** | **5.3** | **0.8** | **17.9** |
| 128 | 0.38 / 0.88 / 2.0 / 97 | 4 | 36.0 | 81.3 | 5.3 | 2.2 | 12.5 |

The run ends with 1,735,420 pieces. Typing 1M characters at a moving cursor takes
0.04 µs per keystroke and leaves **3 pieces**.

A first run measured 71–81 B/piece. That came from a capacity bug: a mid-piece split
temporarily needs `max + 2` slots, so the `Vec` doubled, and the left half kept the
doubled allocation. Fixed by sizing nodes at `max + 2` and shrinking after splits.

### Page size: 20,000 16 KiB viewport reads from a 1 GB file

These ran with a 64 MiB cache and the OS page cache warm (70% local scrolling, 30%
jumps).

| Page | Read p50 / p99 (µs) | Hit rate | MB read |
|---|---|---|---|
| 4 KiB | 1.67 / 5.4 | 52.7% | 194 |
| 16 KiB | 0.50 / 6.1 | 59.7% | 264 |
| 64 KiB | 0.38 / 13.8 | 67.1% | 537 |
| 256 KiB | 0.50 / 43.7 | 70.6% | 1,635 |

## Exit criteria (roadmap S2)

| Criterion | Result | Verdict |
|---|---|---|
| Insert p99 < 50 µs after 10⁶ edits | 0.62 µs (fan-out 64) | ✅ about 80× headroom |
| ≤ 64 B per piece | 37.4 B | ✅ |
| Warm-cache viewport read < 100 µs | 5.3 µs p99 | ✅ |

## Decisions and recommendations

1. **Fan-out 64.** Depth 4 at 1.7M pieces, the lowest memory except 128, and 128 has
   worse latency.
2. **Page size: keep 64 KiB tentatively.**
   - With a warm OS cache, smaller pages give lower miss latency.
   - On real cold storage, the per-request cost dominates: NVMe ~50–100 µs, HDD seek
     ~8 ms, network round trips. That favours larger pages.
   - Decide in S3 with cold-cache and network measurements.
3. **Editing-mode memory needs compaction (risk R-4 confirmed).**
   - 1M *scattered* edits produce 1.7M pieces and **~84 MiB** of heap, about 5× the
     proposed editing budget of 8 + 8 MiB.
   - Typing does not fragment. Only scattered edits do: macros, multi-cursor, and
     replace-all without transform pieces.
   - **Plan:** when the piece budget is exceeded, *compact* fragmented regions.
     Copy the bytes of a run of many small pieces into one new add-log piece. The
     add log then spills to disk past its budget.
   - Replace-all still needs the lazy transform piece (ADR-0004).
4. **The first edit after a snapshot costs 12–18 µs**, mostly copying the 64 KiB
   add-log chunk. That's acceptable. A 16 KiB chunk would cut it if snapshots become
   frequent.

## Not covered (next)

- **Line index.** Original ranges report newlines as unknown. The sparse index with
  checkpoints (ADR-0007) and lexer state (ADR-0013) build on this tree's summaries.
- **Cold-cache and network reads, the I/O thread pool, `try_read` vs `read_blocking`**
  (S3).
- **Compaction and add-log spill** (above).

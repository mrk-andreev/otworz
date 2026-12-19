# ADR-0004: Persistent piece tree over an immutable original

- Status: Accepted. Tree fan-out, page size and budgets are Proposed until spike S2.
  The piece layout is superseded by ADR-0028, which adds transform pieces.
- Date: 2026-12-13
- Validation: S2; first-viewport size-invariance benchmark; differential tests

## Context

Opening must cost O(viewport) regardless of file size (NFR-PERF-2), and memory must
be bounded (NFR-PERF-6). Edits must be applied in < 1 ms (NFR-PERF-3). Snapshots are
needed for background search, highlighting and saving while the user edits.

The brief proposed a "disk-backed piece tree".

## Decision

- **Structure:** the document is a **persistent (copy-on-write) B-tree of pieces**,
  held in memory. Each piece references `Original[range]` or `Added[range]`.
- **Summaries:** nodes carry composable summaries: byte length, and newline count,
  which may be unknown.
- **Original:** the original file is treated as immutable and is read on demand
  through the page cache (ADR-0005). It is never copied at open.
- **Added:** an append-only add log, kept in memory up to a budget and then spilled
  to a temp file.
- **Snapshots:** a snapshot is an O(1) clone of the root.
- **Replace-all (v1):** a replace-all over many matches is stored as a lazy *transform
  piece* (range, pattern, replacement) materialized on read, and not as one piece per
  match.
- **"Disk-backed":** applies to *content*, not to the tree. The tree is small relative
  to the budget and is kept in memory.

## Spike S2 results (2026-12-13)

Details are in `spikes/s2-piece-tree/RESULTS.md`.

- **Parameters chosen:**
  - fan-out 64;
  - 24-byte pieces, with the source tag in the offset's top bit;
  - add log in 64 KiB `Arc` chunks.
  Page size stays at 64 KiB tentatively, pending S3 cold-cache data.
- **After 1M random edits on a 100 MB original:**
  - insert p99 0.62 µs;
  - 37.4 B of tree per piece;
  - warm 16 KiB read p99 5.3 µs;
  - snapshot ~1 µs.
- **Typing coalesces:** 1M keystrokes leave 3 pieces.
- **Follow-up required:** scattered edits fragment the tree (1.7M pieces, ~84 MiB).
  Editing mode therefore needs budgeted *compaction*, which copies fragmented runs
  into one add-log piece, and add-log spill to disk. It also still needs transform
  pieces for replace-all.

## Alternatives considered

- **Rope (ropey, xi-rope, Zed's rope):** owns its text in memory, so it needs O(file)
  load time and memory, which is the very failure this project addresses.
- **Gap buffer:** same problem, plus O(n) moves.
- **Block or paged temp-file copy (EmEditor-style spill):** O(file) I/O at open,
  needs 1× the file size of temp space, and is simpler to reason about.
- **Disk-resident tree (B-tree pages on disk):** adds a storage engine's complexity.
  The tree never reaches sizes that need it: about 64 B per piece, and pieces come
  only from edits.

## Consequences

- The document **depends on the original staying unchanged**. Detection and the
  mitigations in architecture.md §7 are mandatory. This is a fundamental limitation
  and is documented for users.
- Saving must write every byte. There is no "patch in place" for length-changing
  edits (see ADR-0011).
- Piece count grows with edits, so editing mode has a budget.

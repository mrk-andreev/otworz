# ADR-0007: Sparse line index and byte-offset addressing

- Status: Accepted. Default budgets are Proposed until spike S2.
- Date: 2026-12-13

## Context

A full line index costs about 8 bytes per line. For a 1 TB file of 100-byte lines
that is 80 GB, which is impossible within the budget. A full scan of 1 TB takes
minutes on NVMe and hours over a network, so line numbers cannot be known at open.

## Decision

- **Addressing:** all positions are byte offsets. Line and column are derived.
- **Checkpoints:** a background scan records `(offset, line)` checkpoints. Their
  granularity adapts so the index stays within its budget (default 16 MiB,
  1 M checkpoints).
- **Lookup:** finding a line inside a block scans that block.
- **Scan order:** the viewport neighbourhood first, then the file from start to end.
- **Summaries:** piece-tree summaries carry newline counts where they are known, so
  edits never invalidate the whole index.
- **Display:** the UI shows exact line numbers only where they are known, and marks
  estimates (`~N`) otherwise. The scrollbar is byte-proportional until the index is
  complete.

## Consequences

- "Go to line N" may wait for indexing up to N. It shows progress and can be
  cancelled.
- Line-based features (line count in the status bar, "line 1,234,567 of ?") must
  handle the unknown state.

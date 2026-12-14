# ADR-0009: Size-gated Tree-sitter highlighting

- Status: **Superseded by [ADR-0013](0013-hand-written-resumable-lexers.md)** (product decision D-5, 2026-12-13)
- Date: 2026-12-13

## Context

- Highlighting is required for popular languages (FR-SYN-1).
- Tree-sitter parses from the start of the document, builds a tree whose memory grows
  with the input, and offers incremental reparsing. It cannot start accurately in
  the middle of a file.
- Files can be 1 TB, the memory budget is 128 MiB, and frames have an 8.3 ms budget.
- Grammars are generated C code that parses untrusted input.

## Decision

- **Small files:** below the highlight threshold (default 16 MiB, to be tuned) use a
  full, incremental Tree-sitter parse on a background thread. Text is fed through
  the chunked input callback straight from snapshot pieces.
- **Large files:** at or above the threshold, parse a window around the viewport
  (default ±256 KiB), starting at a line boundary chosen by a per-language "safe
  start" heuristic. Mark the result as approximate in the UI. Users can turn
  large-file highlighting off, or that becomes the default if S4 shows poor quality.
- **Caps:** each parse has a time cap and a tree-memory cap. A grammar that exceeds
  them is disabled for that document.
- **Grammars:** grammars are selected through Cargo features. The v1 set is
  finalized after measuring binary size. All grammars shipped are fuzzed.

## Alternatives considered

- **syntect (TextMate or Sublime grammars):** regex-based and slower per byte, but
  its line-state model can checkpoint parser state, which allows correct resumption
  mid-file once a prefix has been scanned. It is the main alternative for large
  files and is compared in S4.
- **Hand-written lexers for log, CSV and JSON:** cheap and exact for simple formats,
  which are the most common huge files. Candidates to complement Tree-sitter.
- **No highlighting above the threshold:** simplest, and the fallback if S4 fails.

## Consequences

- Highlighting on huge files may be imperfect. This is visible to users and
  documented.
- Two highlight modes must be tested: full and windowed.

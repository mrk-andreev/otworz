# ADR-0013: Hand-written resumable lexers for syntax highlighting

- Status: Accepted (decision D-5, 2026-12-13). The state encoding per language is
  pending spike S4. Supersedes ADR-0009. The language list is superseded by ADR-0017.
- Date: 2026-12-13

## Context

- Highlighting must work on files of any size, within a constant memory budget,
  without blocking display (FR-SYN-1, FR-SYN-2, NFR-PERF-6).
- Tree-sitter parses from the start of the file, its tree grows with the input, and
  each grammar adds generated C code.
- The product is a simple editor, not an IDE. Token-level highlighting is enough
  (D-5).

## Decision

- **Lexers:** each language has a **hand-written lexer** in `otworz-syntax`: a
  byte-level state machine in safe Rust.
  - Its state at a line start fits in ≤ 16 bytes.
  - It emits token spans: keyword, string, number, comment, punctuation, invalid
    bytes, and format-specific classes such as CSV column index or log level.
- **Checkpoints:** the lexer runs inside the line-index scan, and each checkpoint
  stores its state (ADR-0007). Highlighting resumes from the nearest checkpoint.
- **Line-local formats** (logs, JSON) are exact from any line start. Other formats use
  a per-language resync heuristic in regions not yet scanned, and those regions are
  marked approximate.
- **Edits:** relex from the previous checkpoint until the state converges with the
  stored state.
- **Languages:** MVP: CSV, JSON, Python. v1: + logs, Markdown, YAML, TOML, shell, SQL,
  XML/HTML.
- **Dependencies:** none beyond the standard library.

## Alternatives considered

- **Tree-sitter (ADR-0009):** gives structural understanding and hundreds of existing
  grammars. However, it cannot be exact on huge files within budget, its memory grows
  with input, and it adds C dependencies.
- **syntect (TextMate grammars):** has a resumable line-state model, but it is
  regex-heavy and slow per byte, and needs a grammar runtime and a regex engine.
- **No highlighting:** simplest, but it fails the product requirement.

## Consequences

- Highlighting is exact at any size once scanned, uses constant memory, and adds no
  dependencies.
- There is no structural highlighting, folding or outline. Each new language costs
  roughly 200–500 lines plus tests.
- Correctness is checked by a property test: tokens from a resumed state equal tokens
  from lexing from the start (testing.md §6).

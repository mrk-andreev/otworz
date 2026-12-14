# ADR-0006: Bytes-first document model

- Status: Accepted
- Date: 2026-12-13

## Context

Arbitrary bytes, including invalid UTF-8, must be preserved (FR-ENC-1, NFR-REL-2).
Many Rust text crates assume `str` (valid UTF-8).

## Decision

- **Bytes:** the document, every position and every edit is defined over **bytes**
  (`u64` offsets, `&[u8]` content). No core API takes or returns `&str` for document
  content.
- **UTF-8 is an interpretation:** decoding happens locally for display, cursor
  movement and column computation. Invalid sequences are displayed as escapes and
  treated as single "characters" for cursor movement.
- **Inserted text** is UTF-8, because it comes from keyboard or clipboard input.
- **Search and regex** run on bytes: `memchr` and `regex-automata` / `regex::bytes`.
- **Other encodings** (UTF-16 in v1, legacy encodings later) are a transcoding layer
  that applies only below the large-file threshold.

## Alternatives considered

- **A `String`/`str`-based model with lossy decoding:** breaks byte preservation.
- **Validating and rejecting invalid files:** contradicts "any file".

## Consequences

- Line and column APIs must handle invalid sequences. Property tests cover this
  (testing.md §6).
- Syntax lexers (ADR-0013) run on bytes and treat invalid UTF-8 as a token class of
  its own.

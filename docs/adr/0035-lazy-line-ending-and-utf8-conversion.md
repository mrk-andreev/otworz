# ADR-0035: Converting line endings and one-byte encodings as a lazy transform

- Status: Proposed (2026-12-18)
- Date: 2026-12-18
- Validation: unit and differential tests in `otworz-editor` and UI tests in `otworz-app`
  tagged `// covers: FR-ENC-8`.

## Context

`FR-ENC-8` (added to the MVP by ADR-0034) requires converting a document's line endings
to LF or CRLF, and converting a document read in a one-byte encoding to UTF-8, only when
the user explicitly asks, as one undoable edit that does not grow memory with file size.

ADR-0028 introduced lazy `Transform` pieces in `otworz-text` so that Replace All can
transform a file of any size in bounded memory by storing a sparse table of output-length
and newline checkpoints over an immutable `Snapshot` of the input. Whole-file line-ending
and encoding conversions have the exact same shape: a deterministic, chunked byte
transform from an input `Snapshot` to an output byte stream.

## Decision

1. **Lazy `Transform` implementation (`otworz-editor::convert`).**
   - `Conversion` has three variants: `ToLf`, `ToCrLf`, and `ToUtf8(Charset)`.
   - A resumable, budgeted job `ConvertJob::step(&IoCtx)` scans the input `Snapshot` in
     fixed 64 KiB chunks, computing exact output length, newline count, and a bounded
     checkpoint table (stride automatically doubles when the table reaches its cap of
     16,384 checkpoints, matching ADR-0028's bounded memory guarantee).
   - A split `\r\n` across chunk boundaries is handled via a 1-byte carry (`pending_cr`)
     so chunk boundaries never change the converted output.
   - `ConvertJob::finish()` produces an `Arc<Converted>` implementing
     `otworz_text::transform::Transform`, which `FileView::apply_conversion` applies as
     one undoable edit (`Document::apply_transform`). When `ToUtf8(_)` is applied,
     `FileView` switches its view charset to `Charset::Utf8` (and restores the previous
     charset on Undo, re-applying UTF-8 on Redo).
   - Output reads locate the nearest checkpoint by binary search on output offset and
     re-convert only the enclosing chunk.
2. **Never silent (ADR-0006).**
   - Conversion happens only when the user chooses an item in `Edit` or the status bar
     charset/line-ending menu (or via `Action`/session command).
   - If the document was edited before the conversion job finishes, the stale result is
     discarded without modifying the document.
3. **Crash journal.**
   - Just as with Replace All (ADR-0028), a conversion is an unsaved change; until the
     journal format is extended for conversion transforms, a conversion saves cleanly via
     normal atomic save (streaming from the `Transform`).

## Consequences

- Converting a 10 GB file to LF, CRLF, or UTF-8 uses bounded memory (< 1 MiB for
  checkpoints + one 64 KiB read buffer), is cancellable, and is undone in one step.
- No new crate dependencies are needed.

## Alternatives considered

- **Materialize the converted bytes into the add log.** Violates bounded memory (rule 4)
  on large files.
- **Reuse `otworz-search::ReplaceAll` with regexes.** Works for LF/CRLF only, cannot
  decode one-byte charsets to UTF-8, and is slower than a direct byte loop.

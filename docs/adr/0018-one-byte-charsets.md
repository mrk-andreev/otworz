# ADR-0018: One-byte charsets are read in place, at any file size

- Status: Accepted (requested by the user, 2026-12-14). "Nothing guesses a charset" is
  superseded by ADR-0020. Supersedes two points of
  ADR-0006: "Inserted text is UTF-8", and "Other encodings are a transcoding layer that
  applies only below the large-file threshold" as far as it concerns one-byte charsets.
  The rest of ADR-0006 stays in force.
- Date: 2026-12-14

## Context

The user wants to choose the encoding from the status bar, as in other editors. ADR-0006
planned to transcode such files, which needs a second copy of the document and so a size
limit. Old logs and exports in Windows-1251 or Latin-1 are often the large ones.

## Decision

- A **charset** tells how the bytes of the document are shown, typed and searched. It
  belongs to the view. The document, its offsets and its history stay bytes, so choosing
  a charset is not an edit and never converts the file.
- The list has UTF-8 and 13 charsets with one byte per character whose first half is
  ASCII: Windows-1250, 1251, 1252, 1253, 1254 and 1257, ISO-8859-2 and 15, Mac Roman,
  DOS 437 and 866, KOI8-R and KOI8-U. In all of them a line ends with byte 10, so the
  line index and the lexers stay valid.
- Bytes without a meaning in the charset are shown as escapes, like invalid UTF-8.
- Typed and pasted text is encoded in the charset. If a character is missing there, the
  edit is refused with a message, and nothing is replaced by `?`.
- The tables are written into `otworz-text`: 128 characters for each charset, and no new
  dependency.
- The user chooses. UTF-8 is the default, and the status bar says "not UTF-8" if it does
  not fit. Nothing guesses a charset.

## Alternatives considered

- **Transcoding the file into UTF-8 when it is opened:** proportional to the file size,
  and saving could no longer promise that only edited bytes change.
- **`encoding_rs`:** complete and well tested, but a dependency in a core crate for what
  is a table of 128 entries here. It is the first candidate for multi-byte encodings.
- **Detecting the charset from letter frequencies:** wrong guesses are hard to notice.

## Consequences

- Works at any size without reading the file again.
- UTF-16 is not possible this way, because a line end has two bytes there. It stays in
  FR-ENC-3. Shift-JIS, GB18030 and other multi-byte encodings are FR-ENC-6.
- Converting a file to another encoding would be a separate command. There is none.
- Case is ignored in searches by comparing with both cases of a letter in the charset.

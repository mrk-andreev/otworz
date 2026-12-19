# ADR-0021: Colours for the ten most used documentation formats in the MVP

- Status: Accepted (requested by the user, 2026-12-15). Supersedes the language list of
  ADR-0017 for Markdown, YAML and XML, which move from v1 to the MVP. Logs and TOML stay
  in v1. The rest of ADR-0017 and ADR-0013 stays in force.
- Date: 2026-12-15
- Validation: the property tests of `otworz-syntax` (resuming anywhere gives the same
  tokens, states fit in 8 bytes) cover every new lexer.

## Context

Of the documentation formats, only HTML has colours. A README, a man page or a Sphinx
page opens as plain text. The user asked for the ten most used documentation formats.
There is no published ranking; this list is an estimate from GitHub Linguist's prose and
markup languages and from documentation tools, not a measurement.

## Decision

- **MVP:** Markdown, reStructuredText, LaTeX, AsciiDoc, XML (with DocBook and DITA), YAML
  (front matter and configuration of documentation sites), MDX, roff (man pages) and Org,
  next to HTML, which has colours already.
- Each is a hand-written, resumable lexer, as in ADR-0013, with a state of at most 8 bytes.
  XML runs the HTML lexer, which learns CDATA sections. MDX runs the Markdown lexer, with
  the JavaScript lexer for `import` and `export` lines and colours for `{expressions}`.
- Four classes are added for prose: **heading**, **strong**, **emphasis** and **link**.
  The text view draws headings and strong text bold and emphasis in italics, in the same
  monospaced font, whose bold and italic letters are as wide as the regular ones.
- Inline markup such as `*emphasis*` or `` `code` `` is coloured only when it ends on the
  same line. Lexers cannot look ahead, and an end on a later line would recolour text
  already shown.
- Files are recognized by extension. The extensions `.1` to `.9` are roff only when the
  file starts like a man page (`.TH`, `.Dd`, `.\"`, `'\"`), because rotated logs end in
  `.1` too.

## Alternatives considered

- **Only Markdown, as in ADR-0017's v1:** the user asked for the ten.
- **Map prose onto the classes of code (heading as a keyword, emphasis as a string):**
  works without changes to the view, but bold and italic text are the main signal in
  prose, and a reader would see emphasis as code.
- **Look ahead for the end of inline markup across lines:** exact, but the token of a
  line would depend on bytes after the lookahead limit (`LOOKAHEAD` in `otworz-editor`).

## Consequences

- Each lexer lists its limits at the top of its file. Examples: a Markdown setext heading
  (text underlined with `===`) colours only the underline; reStructuredText titles are
  known only by their underline; nested lists and tables are not told apart.
- Background scanning has nine more lexers to keep fast. Their plain text is skipped in
  blocks, as in the HTML lexer.
- Highlighted text can now change the weight and style of the font, not only its colour.

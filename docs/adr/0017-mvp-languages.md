# ADR-0017: Colours for the ten most used languages in the MVP

- Status: Accepted (confirmed by the user, 2026-12-14). Supersedes only the language
  list in ADR-0013 and decision D-5. The rest of ADR-0013 stays in force. Markdown, YAML
  and XML moved to the MVP with ADR-0021.
- Date: 2026-12-14

## Context

ADR-0013 put CSV, JSON and Python in the MVP, and shell, SQL and HTML in v1. Those three
were chosen to try the lexer model, not for what people open. Java, JavaScript,
TypeScript, C, C++ and C# were in neither list.

## Decision

- **MVP:** Python, JavaScript, TypeScript, Java, C, C++, C#, SQL, HTML with CSS, and
  Shell, next to the data formats CSV and JSON.
- **v1:** logs, Markdown, YAML, TOML and XML.
- C, C++, C#, Java, JavaScript and TypeScript share one lexer with a table of rules and a
  word list each, because their strings, comments and words work alike.
- HTML runs the JavaScript lexer in `<script>` and the CSS lexer in `<style>`.
- A state takes at most 8 bytes, as before. Where a state needs to remember a word of any
  length, such as the end of a shell here-document or the delimiter of a C++ raw string,
  it keeps a hash of 3 bytes.

## Alternatives considered

- **One lexer for each language:** six almost equal state machines to keep correct.
- **Larger states that hold the whole word:** exact, but the index budget then holds
  fewer checkpoints, for a case that a hash gets wrong about once in 16 million words.

## Consequences

- Colours are simpler than in an IDE. A lexer does not know what a name refers to, and
  some constructs are only approximated. Each lexer lists its limits at the top of its
  file. Examples: text between JSX tags is taken for code, and a C# string with
  expressions has one colour.
- A wrong word hash colours the rest of a string or here-document wrongly. It never
  changes the file.
- Background scanning of source code is slower than for plain text. The limit on scan
  time was already missed before this decision (roadmap.md, S4).

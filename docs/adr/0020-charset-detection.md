# ADR-0020: Detect one-byte charsets by language, or not at all

- Status: Accepted (requested by the user, 2026-12-14). Supersedes "Nothing guesses a
  charset" in ADR-0018. The rest of ADR-0018 stays in force.
- Date: 2026-12-14

## Context

The user wants all encodings of the menu to be detected. Every byte is a character in
these charsets, so a wrong one gives no error, only strange letters. What is typed then is
saved in the wrong charset.

## Decision

- The detector lives in `otworz-text` and counts pairs of bytes in the first 1 MiB, the same
  sample that decides the line ending. It runs after the first screen, so it never delays
  it. Its memory is fixed (256 KiB) and is only needed for text that is not ASCII.
- For each of 32 languages there is a table: how common each letter is that is not ASCII,
  how often it starts and ends a word, and which letters stand next to it. For every pair of
  language and charset this gives the likelihood of the text.
- The best charset is used only if it is at least e³ (about 20) times more likely than the
  next one that would show other characters, and if it also fits better than chance. If
  charsets show the text in the same way, the most usual one is used.
- There is no answer for data with zeros, many control characters or runs of 0xff, or if most bytes form
  valid UTF-8, because then it is UTF-8 with damaged places.
- Hebrew and Mac Cyrillic are recognized, only so that they are not mistaken for others.
- It decides once for each opening, and never after the document was edited or the user
  chose a charset. The status bar shows "(detected)" until the user chooses.

## Measurements

On texts that were not used for the tables (Wikipedia and macOS interface texts, pieces of
30 to 3,000 characters in each charset that fits the language, 2026-12-14):

| Text | Pieces | Right | No answer | Wrong |
|---|---|---|---|---|
| 30 characters | 3,112 | 80.5% | 19.2% | 0.22% |
| 100 characters | 4,350 | 89.7% | 10.2% | 0.07% |
| 400 characters | 4,886 | 95.3% | 4.6% | 0.06% |
| 3,000 characters | 5,193 | 95.4% | 4.6% | 0.04% |
| All | 17,541 | 91.3% | 8.6% | 0.09% |

Damaged UTF-8 was never mistaken (1,877 pieces). Of the encodings that are not offered,
Vietnamese (Windows-1258) is the weak one: about 14% are taken for Windows-1252 or 1257,
which show most of it correctly. Japanese, Korean, Thai and ISO-8859-5 gave no answer.

The tables and the method are in `spikes/charset-detection/`. These are measurements of
quality, not of speed.

## Alternatives considered

- **`chardetng`:** a good detector, but for the web, where there is always an answer. It is
  a dependency in a core crate, together with `encoding_rs`. As far as we know it does not
  cover DOS 437 and Mac Roman (assumption, not checked).
- **Only suggest a charset:** safer, but one more step in nearly every case, in which the
  answer is right.

## Consequences

- The first screen can show bytes for a moment before it changes to letters.
- Text with only one or two such characters often gets no answer, or the right letters for
  the wrong reason. A wrong answer is possible, so the menu stays one click away.
- If an invalid byte comes only after the first 1 MiB, the file counts as UTF-8.

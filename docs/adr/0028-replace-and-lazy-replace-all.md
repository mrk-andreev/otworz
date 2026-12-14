# ADR-0028: Replace, and Replace All as a lazy transform piece

- Status: Accepted (requested by the user, 2026-12-18, with the choices below)
- Date: 2026-12-18
- Supersedes:
  - in ADR-0004, the piece layout of spike S2 ("the source tag in the offset's top
    bit"): pieces now have a two-bit source, a transform number and a 52-bit offset
    (below);
  - in ADR-0025, the list of record kinds and part sources of the journal format,
    which gains a transform record and a transform source (format version 2). The rest
    of ADR-0025 stands.
- Validation:
  - `otworz-search`:
    - `replace` tests: groups by number and name, `$$`, missing groups, literal text,
      and a one-byte charset;
    - `the_output_is_what_replacing_in_the_whole_text_gives` (randomized): reads from
      any offset, newline counts and the n-th newline agree with replacing in a
      `Vec<u8>`. It covers texts of one to many checkpoints, CRLF, invalid UTF-8,
      Windows-1251, regex caps of 8 bytes and 1 MiB, and a work budget of one byte;
    - checkpoints stay apart and few, and a replacement over 4 MiB stops the pass.
  - `otworz-text` (`edits_match_the_reference`): random edits, undos, scans and
    transforms (a test transform) match the `Vec<u8>` model, and the parts of the
    result, transforms included, give the same bytes again.
  - `otworz-editor`:
    - Replace changes a match only if it is still there; one undo takes back a
      Replace All, and the caret keeps its place;
    - the journal test, with Replace All among random edits, undos and saves, gets
      the model back from every journal written, and from torn ones;
    - an in-place save after Replace All is refused before anything is written.
  - UI test `replace_steps_through_the_matches_and_replace_all_is_one_undo`: ⌘R opens
    the replace row, Tab moves between the fields, Enter and the Replace button
    replace and go on, a missing group is reported, Replace All and ⌘Enter replace
    with groups as one undo step, ⌘F hides the row, F5 reloads.
  - `otworz-text` `transforms_can_follow_one_another_without_end`: 3,000 Replace Alls
    in a row, with edits between, read back as the model.
  - Benchmark: `cargo xtask bench replace` (see Consequences).
  - Not tried by hand in the running app yet.

## Context

FR-FIND-4 asks for Replace and Replace All. Replace All on a large file must be one
undoable operation whose memory does not grow with the number of matches, and ADR-0004
planned a lazy *transform piece* for it. The user asked for it now, with regexes, on
Ctrl+R, and chose:

- Reload moves from Ctrl+R to F5;
- Replace All is the lazy transform, for any number of matches;
- groups are `$1`, `${1}` and `${name}`, `$0` is the whole match, and `$$` is a `$`;
- the replace field is a second row of the find bar;
- the crash journal records Replace All, and recovery does it again;
- an in-place save (a confirmed override, ADR-0011) after Replace All is refused.

## Decision

- **Replace** (one match) is an ordinary edit of the match that is marked: the editor
  checks that the needle still matches exactly there, expands the replacement and
  replaces the bytes. Then the next match is found. Without a marked match, Replace
  only finds the next one.
- **The replacement** is at most 1 KiB of text in the document's charset. For a
  literal search it is taken as it is. For a regex, `$n`, `${n}` and `${name}` insert a group (`$0` is the
  whole match), `$name` takes the longest name, `$$` is a `$`, and a `$` followed by
  nothing that names a group is itself. A group that the regex does not have is an
  error. A group that did not take part inserts nothing. Groups are copied as the
  file's bytes, so nothing is converted. A character that the charset lacks is refused.
  What replaces one match may be at most 4 MiB; a longer one stops Replace All.
- **Replace All builds a transform** in the background (the search thread): one pass
  over the document, as Find All makes, with the same matches (non-overlapping, each
  the first after the end of the one before, ADR-0010 and architecture.md §6.4). The
  pass computes the length and newline count of the result and keeps **checkpoints**:
  positions between matches, with where they are in the result and the newlines before
  them. Where a match starts decides which match it is, so the search can go on from
  any such position. A checkpoint is kept every 64 KiB of input or of output, but at
  most 65,536 of them: past that, every other one goes and the interval doubles. A
  1 TB file has one every 16 MiB, about 1.5 MiB in all.
  - It runs on a thread of its own. Meanwhile the document is read-only, the replace
    row shows the progress, and Escape cancels it. It runs on a snapshot, so a version
    that changed meanwhile is never replaced: then nothing happens and the user is
    told.
- **The transform is one piece.** When the pass ends, the document's tree becomes a
  single piece over the transform's output. That is one undo step, and its memory does
  not depend on the number of matches.
  - The transform keeps a snapshot of the version it was built from: that is its input.
    Reading any range of the output starts at the checkpoint before it and does the
    replacing again up to the next checkpoint. The last four such parts are kept, for
    reads near each other.
  - The caret goes to where its position is in the output.
  - Later edits split the piece like any other. Newline counts of a part come from the
    checkpoints and at most one checkpoint interval of work at each end.
  - A transform can be the input of a later one: Replace All twice reads through both.
- **Pieces.** A piece is still 24 bytes. The top two bits of its start say where it is
  stored (the file, the inserted bytes, or a transform), the next 10 which transform
  of its version, and 52 bits the offset (4 PiB). Each version has its own list of the
  transforms its pieces name. Replace All makes the whole document one piece of the new
  transform, so that list has one entry; earlier transforms are reached through its
  input. So there is **no limit to how many times Replace All can run** (the user's
  decision, 2026-12-18). A transform has a number among those of its document, which
  only grows. The text crate knows a transform only through a trait (length, read,
  newlines, its input), so it does not depend on the search crate; the search crate
  implements it.
- **Journal, format version 2.** A new record kind 5, *transform*: its number (u64),
  flags (regex, ignore case), the charset's name, the search text and the replacement
  text (each a u32 length and UTF-8), and the parts of its input in the same terms as a
  state. States gain a part source 3, *transform*, followed by the transform's number
  (u64). A transform record comes before the first record that uses it, once per
  journal file. Version 1 journals are still read.
  - Recovery does again the transforms that the last state needs, in order, by the same
    pass over their input, then applies the state. This happens before the tab shows
    the file, so recovering a Replace All over a large file reads all of it first. That
    is an exception to "nothing in proportion to the file before the first screen",
    accepted because it happens only after a crash.
  - After a save, a part of the file or of a transform made before the save is a part
    of the saved file, if the save wrote it, as for any other part. A part that the
    saved file does not hold (brought back by undo) is copied into the journal like
    other bytes that the save left out, with the same 64 MiB limit. Transforms made
    after the save are described by their record.
- **In-place save is refused after Replace All.** If the version to save has a
  transform piece and the file to write is the one the document reads from, an in-place
  save stops before writing anything and says to use Save As. The atomic save (temp
  file and rename) reads the transform like any piece.
- **Keys.** Ctrl+R (⌘R on macOS) opens the find bar with the replace row, and Replace
  is in the Edit menu. Ctrl+F shows the bar without it. F5 reloads. In the replace
  field, Enter replaces the marked match and goes to the next one; Ctrl+Enter
  (⌘Enter) in either field replaces all; Tab moves between the two fields.

## Alternatives considered

- **Replace All as one edit per match:** simple, but memory grows with the number of
  matches (S2: 1M scattered edits made 1.7M pieces, ~84 MiB), and FR-FIND-4 forbids it.
- **Not journaling Replace All, and warning until saved:** less work, but a crash
  would lose the changes. The user chose the journal.
- **Copying the result to a temporary file before an in-place save:** needs free space
  equal to the file, and a failure during the copy back leaves a damaged file. The user
  chose to refuse.
- **Materializing the whole result into the add log:** as large as the file.

- **Flattening the transforms into a temporary file** once there are many of them,
  with a progress bar: it bounds reading and memory, but needs free disk space equal to
  the file. The user chose no limit and no flattening.
- **A limit of 1,024 Replace Alls per open file**, the first version of this decision:
  refused by the user.

## Consequences

- Reading inside a transform does the replacing for one checkpoint interval, from at
  least 64 KiB of input (more for a regex, whose reach is 1 MiB) up to 16 MiB for a
  1 TB file. Measured by `cargo xtask bench replace` (artifact
  `target/bench/replace/1797588775-d3bd7f6bc3cd.json`, 2026-12-18): engine only,
  simulated storage, a 256 MiB log, 200 screens of 60 rows at random places, on an
  Apple Silicon Mac that is not a reference machine (docs/benchmarks.md §2), so this is
  no basis for claims:

  | What | Median | p99 |
  |---|---|---|
  | Screen of the file as opened | 0.17 ms | 0.66 ms |
  | Screen after replacing a literal | 0.11 ms | 0.15 ms |
  | Screen after replacing a regex (`id=(\d+)`) | 4.8 ms | 7.1 ms |
  | Screen after 2, 4 and 8 Replace Alls on top of each other | 0.21, 0.32, 0.71 ms | 0.30, 0.52, 1.27 ms |

  The pass itself took 0.18 s for the literal (1.5 GB/s) and 0.62 s for the regex
  (0.4 GB/s). A regex screen costs more because each part computed again reads a
  regex's whole reach, 1 MiB.
- Replace All on a huge file takes a full pass before anything changes, and recovery
  after a crash takes the same pass again.
- A transform keeps its input readable: the original file stays open, and inserted
  bytes stay in the add log, as for undo.
- Each Replace All is a layer that later reads go through. Reading slows down with
  the number of layers (above: about 0.09 ms more per literal layer), and each layer
  keeps its checkpoints and four computed parts (about 0.36 MiB per layer for the
  256 MiB file, up to about 1.5 MiB plus the parts for a 1 TB file). Neither is
  bounded. This is an exception to the rule that everything is bounded (CLAUDE.md),
  made by the user; flattening (above) is the way back if it matters.

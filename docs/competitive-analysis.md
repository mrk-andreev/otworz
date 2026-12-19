# Competitive analysis

Status: draft, 2026-12-13.

Each claim carries an evidence label:

- **[V-src]**: verified in source code on the date given.
- **[V-doc]**: verified in official vendor documentation on the date given. It is the
  vendor's claim and has not been tested independently.
- **[R]**: reported by users (forums, issues). Anecdotal.
- **[A]**: assumption from general knowledge. Must be verified before it is quoted
  publicly.

No measurements of competitors have been made yet. The protocol is in
[benchmarks.md §8](benchmarks.md#8-competitor-comparison-protocol).

## 1. Summary

| Editor | Platforms | License | Text storage | Large-file behaviour |
|---|---|---|---|---|
| **Zed** | macOS, Linux, Windows | GPL-3 (editor), Apache-2.0 (GPUI) | In-memory rope (SumTree) [A] | Refuses files ≥ 6 GiB [V-src 2026-12-13] |
| **VS Code** | macOS, Linux, Windows | MIT (Code-OSS) | In-memory piece tree [A, from the VS Code team's 2018 "Text Buffer Reimplementation" post] | Features reduced above 20 MB or 300k lines; extension sync off above 50 MB [V-src 2026-12-13] |
| **Sublime Text** | macOS, Linux, Windows | Proprietary | Whole file in memory [R] | Slow load and high memory on multi-GB files [R] |
| **EmEditor** | Windows [A: verify any macOS/Linux availability] | Proprietary | Temp-file spill above 300 MB by default [V-doc 2026-12-13] | Up to 16 TB (64-bit build); "Large File Controller" opens part of a file [V-doc 2026-12-13] |
| **klogg / glogg** | macOS, Linux, Windows | GPL-3 [A] | Index of line offsets over the file [A] | Read-only log viewer [A] |
| **Vim / Neovim** | All | Vim licence / Apache-2.0 | Loads into memory; swap file [A] | Usable on large files with plugins that disable features; memory ~ file size [A] |
| **less** | Unix | GPL/BSD-like | Streaming pager | Read-only, terminal; scales to huge files [A] |
| **Notepad++** | Windows | GPL-3 | Scintilla, in memory [A] | Historically 2 GB limit in 32-bit builds [A] |
| **BBEdit, UltraEdit, 010 Editor, HxD** | Mixed | Proprietary | Various | UltraEdit and 010 Editor market large-file support [A]. HxD is a hex editor. |

## 2. Verified details

### Zed

- `crates/worktree/src/worktree.rs` (main, 2026-12-13) defines
  `FILE_SIZE_MAX: u64 = 6 * 1024 * 1024 * 1024` and returns "File is too large to
  load". The comment beside it says Zed is "not efficient with our memory usage per
  file, and use[s] in excess of 64GB for a 10GB file". It also notes that "5GB seems
  to be more reasonable, peaking at ~16GB, while 6GB jumps up to >24GB". The limit
  was introduced in PR #27458. [V-src]
- **Consequence:** Zed's peak memory on large files is a *multiple* of the file size,
  by its own developers' account. Otworz's design target is memory independent of
  file size.

### VS Code

From `src/vs/editor/common/model/textModel.ts` (main, 2026-12-13) [V-src]:

- `LARGE_FILE_SIZE_THRESHOLD = 20 MB` and `LARGE_FILE_LINE_COUNT_THRESHOLD = 300k
  lines` switch on "large file" mode, which disables tokenization and other
  features (exact list [A]).
- `_MODEL_SYNC_LIMIT = 50 MB`: the model is not synced to extensions above this, so
  language features are unavailable.
- `LARGE_FILE_HEAP_OPERATION_THRESHOLD = 256M characters` ("usually ~> 512MB memory
  usage"): some operations on the whole buffer are refused above it.
- The absolute maximum file size is bounded by Electron/V8 and process memory, not
  verified [A]. The `files.maxMemoryForLargeFilesMB` setting appears to be
  deprecated [R].

### Sublime Text

- It is closed source, and no official documentation on large-file limits was found.
- Forum reports describe whole-file loading, and memory around or above the file size
  (for example about 1 GB RAM for a 1 GB file, and 10 GB for a 45-million-line file).
  They also describe very slow behaviour on long lines. [R]

### EmEditor

- Vendor documentation [V-doc 2026-12-13]:
  - up to 16 TB or about 1.1 trillion lines in the 64-bit build, "if enough memory is
    available";
  - up to 256 GB in the 32-bit build;
  - temporary files are used for files over 300 MB by default (configurable);
  - the Large File Controller opens a portion of a file.
- The "if enough memory is available" condition and the use of temporary files mean
  that opening may cost O(file size) disk I/O and time. This is [A] until measured.
- **EmEditor is the closest competitor on file size.** Otworz's differentiation from
  it is **not** maximum size. It is cross-platform support (macOS, Linux), open
  source, and the open cost being independent of file size (to be measured).

### JetBrains Fleet and IntelliJ: caret animation

The model for FR-UI-7.

- Fleet has smooth caret animation since 1.34, and by default since 1.44 [V-doc 2026-12-14].
- In JetBrains' recordings of Fleet, the caret flies straight to its target, also
  diagonally between lines, in about 0.1 s. The recordings have 10 frames per second, so
  the curve is not visible [V-doc 2026-12-14].
- In the 60 fps recording of IntelliJ's "Gliding" mode, a typed character is there at
  once, the caret follows within about 0.12 s, and the next key continues from where the
  caret is. Blinking takes 1 s, with fades of about 0.15 s [V-doc 2026-12-14].
- Fleet 1.48.261 has the setting `editor.pulseEditorCaretWhenBusy`, described as "Give
  the caret a pulsing animation when the frontend is waiting for response from the
  workspace". Edits in Fleet wait for the workspace, so the caret pulses as you type
  [V-doc 2026-12-15, setting text in the installed app]. In the pulse the caret grows
  for a moment, as a user of Fleet observed; its exact size and timing were not measured
  [R 2026-12-15].
- That Fleet animates typed characters was not found in its documentation or recordings
  [A]. The fade in Otworz is our own design.

## 3. Where Otworz can win, with measurable claims to prove

| Dimension | Hypothesis | Proof required | Competitors it would beat |
|---|---|---|---|
| Maximum file size | Edits and saves files ≥ 1 TB | 1 TB open/edit/save benchmark | Zed (6 GiB cap), VS Code (memory-bound), Sublime [R]. EmEditor claims parity. |
| Time to first viewport | Constant in file size (± device latency) | 1 MB versus 1 TB first-viewport ratio ≤ 1.1 | All in-memory editors, whose time is O(file). EmEditor is to be measured. |
| Memory | < 128 MiB heap regardless of file size | Memory suite (benchmarks.md §3) | Zed, VS Code, Sublime on any file over a few hundred MB |
| Slow and unreliable storage | UI never freezes; stalls shown within 2 s | §4.8 scenarios | Unknown. **No competitor has been tested.** This is a hypothesis, not a known gap. |
| Byte preservation | Byte-identical round-trip for any input | Differential and fuzz tests | To be tested per competitor. Some may normalize encodings or line endings [A]. |
| Openness | Open source, offline, cross-platform | — | EmEditor, Sublime, UltraEdit |

## 4. Where Otworz will probably not win

These are stated so that the claims stay honest.

- **Startup on small files.** Sublime Text and Zed are already fast. Parity is the
  goal.
- **Warm search on files that fit in RAM.** In-memory editors search memory directly,
  while Otworz goes through a page cache. The target is ≥ 50% of ripgrep.
- **Editing features and language support.** VS Code and Zed are IDEs, and Otworz is
  not trying to be one.
- **Structural highlighting.** Otworz highlights tokens only, using hand-written lexers
  (ADR-0013), and supports fewer languages. Zed's Tree-sitter highlighting understands
  code structure.

## 5. Follow-up research (before any public comparison)

1. Measure all §3 hypotheses using the benchmarks.md §8 protocol.
2. Verify EmEditor platform availability and test its open-time behaviour on 100 GB.
3. Verify Zed's buffer implementation (`crates/rope`, `crates/text`) and VS Code's
   current piece-tree implementation.
4. Evaluate klogg's indexing approach as prior art for the sparse line index.
5. Check the byte round-trip behaviour of each competitor with the `mixed` dataset.

## Sources (accessed 2026-12-13)

- Zed: [crates/worktree/src/worktree.rs](https://github.com/zed-industries/zed/blob/main/crates/worktree/src/worktree.rs), commit ["Don't open files >= 6GB in size (#27458)"](https://git.secluded.site/zed/commit/76192ea93cdad3e9276607de2f60bc3b0a82beea)
- VS Code: [src/vs/editor/common/model/textModel.ts](https://github.com/microsoft/vscode/blob/main/src/vs/editor/common/model/textModel.ts)
- EmEditor: [Large File Support](https://www.emeditor.com/text-editor-features/large-file-support/), [Large Files Up to 16 TB](https://emeditor.com/?p=354), [Large File Controller](https://help.emeditor.com/en/features/large_file_controller.html)
- Sublime Text forum: [Performance with very large files](https://forum.sublimetext.com/t/sublime-text-performance-with-very-large-files/9832), [Very large files loading](https://forum.sublimetext.com/t/very-large-files-loading/43673)
- JetBrains (accessed 2026-12-14): [Fleet 1.34](https://blog.jetbrains.com/fleet/2024/05/fleet-1-34-is-out-with-ai-code-completion-for-python-and-kotlin-smooth-caret-animation-em-force-step-into-em-and-many-more-improvements/), [Fleet 1.44](https://blog.jetbrains.com/fleet/2024/12/fleet-1-44-is-here-with-new-ui-zig-language-support-and-more-enhancements/), [Smooth caret animation in IntelliJ](https://blog.jetbrains.com/platform/2026/02/editor-improvements-smooth-caret-animation-and-new-selection-behavior/)
- GPUI: [zed-industries/gpui README](https://github.com/zed-industries/gpui), [crates.io/crates/gpui](https://crates.io/crates/gpui) (0.3.0, 2026-12-09)

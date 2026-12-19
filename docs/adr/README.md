# Architectural decision records

The format is lightweight MADR. Copy [0000-template.md](0000-template.md) to add a
record.

- **Statuses:** Proposed (depends on a spike or review), Accepted, Superseded by
  ADR-NNNN, Rejected.
- **Changing a decision:** never rewrite an Accepted ADR's decision. Write a new ADR
  that supersedes it.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-rust.md) | Rust as the implementation language | Accepted |
| [0003](0003-gpui-behind-app-boundary.md) | GPUI for the UI, confined to `otworz-app` | Proposed (S1) |
| [0004](0004-piece-tree-over-immutable-original.md) | Persistent piece tree over an immutable original | Accepted (parameters pending S2); its piece layout superseded by [0028](0028-replace-and-lazy-replace-all.md) |
| [0005](0005-pread-page-cache-not-mmap.md) | `pread` with a bounded page cache, not `mmap` | Accepted |
| [0006](0006-bytes-first-document-model.md) | Bytes-first document model | Accepted (inserted text and one-byte charsets superseded by 0018) |
| [0007](0007-sparse-line-index-byte-addressing.md) | Sparse line index and byte-offset addressing | Accepted |
| [0008](0008-runtime-free-core-and-io-threads.md) | Runtime-free core, budgeted jobs, disposable I/O threads | Accepted |
| [0009](0009-size-gated-tree-sitter.md) | Size-gated Tree-sitter highlighting | Superseded by 0013 |
| [0010](0010-search-memchr-regex-automata.md) | Search with `memchr` and `regex-automata`, no custom SIMD | Accepted |
| [0011](0011-save-strategies.md) | Save strategies: atomic by default, confirmed in-place override | Accepted (capability table pending S5) |
| [0012](0012-ui-testing-on-gpui.md) | UI testing as a thin facade over GPUI's test infrastructure | Proposed (S6) |
| [0013](0013-hand-written-resumable-lexers.md) | Hand-written resumable lexers for syntax highlighting | Accepted (language list superseded by 0017) |
| [0014](0014-single-instance-process-model.md) | Single-instance process model with one GUI executable | Accepted |
| [0015](0015-mpl-crates-for-text-rendering.md) | Accept two MPL-2.0 crates for text rendering | Accepted |
| [0016](0016-free-space-with-rustix.md) | Ask for free space with `rustix`, and treat it as a hint | Accepted |
| [0017](0017-mvp-languages.md) | Colours for the ten most used languages in the MVP | Accepted (Markdown, YAML and XML superseded by 0021) |
| [0018](0018-one-byte-charsets.md) | One-byte charsets are read in place, at any file size | Accepted ("nothing guesses a charset" superseded by 0020) |
| [0019](0019-path-menu.md) | Choosing another file from the path in the status bar | Accepted |
| [0020](0020-charset-detection.md) | Detect one-byte charsets by language, or not at all | Accepted |
| [0021](0021-documentation-formats.md) | Colours for the ten most used documentation formats in the MVP | Accepted |
| [0022](0022-settings-file-and-themes.md) | A settings menu, a settings file and two themes in the MVP | Accepted; its gear and panel superseded by [0024](0024-main-menu.md) |
| [0023](0023-application-icon.md) | The application icon, and how each system gets it | Accepted |
| [0024](0024-main-menu.md) | A main menu in the title bar, untitled documents, new windows and recent files | Accepted; closing after a font size item superseded by [0026](0026-font-size-keeps-the-menu-open.md), the keys of New File and New Window by [0027](0027-new-window-and-new-tab-keys.md) |
| [0025](0025-crash-journal.md) | A crash journal of pieces and inserted bytes | Accepted; format extended by [0028](0028-replace-and-lazy-replace-all.md) |
| [0026](0026-font-size-keeps-the-menu-open.md) | The font size items keep the main menu open | Accepted |
| [0027](0027-new-window-and-new-tab-keys.md) | ⌘N opens a new window and ⌘T a new tab | Accepted |
| [0028](0028-replace-and-lazy-replace-all.md) | Replace, and Replace All as a lazy transform piece | Accepted |
| [0029](0029-status-bar-keys.md) | F6 brings the keys to the status bar | Proposed |
| [0030](0030-text-input-and-dead-keys.md) | Characters are typed through the input handler of the system | Proposed |
| [0031](0031-windows-file-identity.md) | File identity and hard links on Windows: the 128-bit file ID, with fallbacks | Proposed |
| [0032](0032-lexer-time-budget.md) | A time budget for lexing, enforced by the editor | Proposed |
| [0033](0033-soft-wrap.md) | Soft wrap, local to the screen and on by default | Proposed |
| [0034](0034-editing-basics-in-the-mvp.md) | The editing basics of Notepad++ and Fleet in the MVP | Proposed |
| [0035](0035-lazy-line-ending-and-utf8-conversion.md) | Converting line endings and one-byte encodings as a lazy transform | Proposed |
| [0036](0036-session-file.md) | Session file for reopening the last session's tabs | Proposed |
| [0037](0037-follow-tail-mode.md) | Following a growing log file (tail mode) | Proposed |

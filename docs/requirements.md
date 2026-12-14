# Requirements

Status: draft, 2026-12-13. Product decisions D-1 to D-7 were made on 2026-12-13 (§10).
Requirements carry IDs so that tests, benchmarks and
milestones can refer to them.

**Priority** gives the earliest release a requirement must be met in:

- **MVP** is the end-to-end prototype that validates the architecture
  ([roadmap.md](roadmap.md#mvp)).
- **v1** is the first public release.
- **Later** means after v1, evaluated separately.

## 1. Product scope

Otworz is a desktop editor for **one file at a time** (many files across tabs and
windows). The user opens a path, sees its content almost immediately whatever its
size, edits it, and saves it without risking data loss.

### Non-goals

These are rejected on purpose. Proposals that reintroduce them need an ADR.

- Language servers, code intelligence, debugging, build or run integration.
- Project or workspace model, file tree, project-wide search. (The menu of the path in the
  status bar, FR-UI-6, is not a file tree.)
- Git or other VCS integration.
- Plugin or extension API (v1). Format adapters are evaluated under *Later*.
- Collaboration, accounts, cloud sync, telemetry, auto-update that phones home without
  consent.
- Embedded terminal, AI assistance.
- Rich text and WYSIWYG editing.

## 2. Definitions

| Term | Definition |
|---|---|
| **Document** | The editable byte sequence that a file is opened as. |
| **Original** | The file's bytes on disk at open time, referenced but not copied. |
| **Large file** | A file whose size exceeds the *large-file threshold*: by default 10 MB (decision D-4), configurable. Above it, size-dependent policies switch on (see [architecture.md §4.8](architecture.md#48-size-dependent-policies)). The editing engine is the same either way. |
| **Viewing mode** | A document with no unsaved edits. |
| **Application-managed memory** | Heap bytes allocated by the process through the Rust global allocator, measured by a counting allocator. It excludes OS page cache, memory-mapped file pages, GPU driver allocations and code pages. These are reported separately ([benchmarks.md §3](benchmarks.md#3-memory-accounting)). |
| **UI thread** | The GPUI foreground thread that handles input and builds frames. |
| **Blocking operation** | Any syscall that may wait on storage or network: `open`, `stat`, `read`, `write`, `fsync`, `close`, `rename`, directory listing, path canonicalization. |

## 3. Use cases

1. **UC-1 Inspect a huge log:** `otworz /var/log/app.log` (80 GB) shows the first
   screen at once. The user jumps to the end, searches for an error string and copies
   a few lines.
2. **UC-2 Patch a dump:** the user fixes one value in a 12 GB SQL dump on a laptop
   with 16 GB RAM, saves, and gets a byte-identical file apart from the edit.
3. **UC-3 Quick source edit:** the user double-clicks a `.rs` file, which opens with
   syntax highlighting in under 300 ms, edits it and saves.
4. **UC-4 Remote config:** the user edits a file on an SMB or NFS share. If the share
   stalls, the window stays responsive and explains what is happening.
5. **UC-5 Unknown bytes:** the user opens a file with mixed or invalid encodings,
   inspects it, edits one line, and every other byte is preserved.

## 4. Functional requirements

### 4.1 Opening

| ID | Requirement | Priority |
|---|---|---|
| FR-OPEN-1 | `otworz [PATH]...` opens each path. `PATH:LINE[:COL]` positions the cursor. Paths are OS strings, not necessarily UTF-8. | MVP |
| FR-OPEN-2 | Launching from the desktop and OS file association ("Open with") open files. Drag-and-drop moved to FR-OPEN-9 (ADR-0034). | v1 |
| FR-OPEN-3 | Opening never requires a project, workspace or configuration file. | MVP |
| FR-OPEN-4 | A missing path opens an empty document that creates the file on save. | v1 |
| FR-OPEN-5 | Directories, devices, FIFOs and sockets are refused with a clear message. Reading stdin (`otworz -`) spools to a temporary file. | v1 (refuse), Later (stdin) |
| FR-OPEN-6 | Opening a file that is already open focuses its existing tab. Identity is compared by (device, inode) or the Windows file ID, not by path. | MVP |
| FR-OPEN-7 | **Single instance (D-1).** When Otworz is running, `otworz PATH...` hands the paths to the running process over per-user local IPC and exits. The files open as tabs in the last-focused window. `--new-window` opens them in a new window of the same process. `--wait` blocks until those tabs close, for use as `$EDITOR`. When no instance is running, the invocation becomes the instance. | MVP |
| FR-OPEN-8 | Cmd+O (Ctrl+O) asks for files with the dialog of the system and opens them as tabs in the same window. | MVP |
| FR-OPEN-9 | Dropping files onto a window opens them as tabs in that window, as Cmd+O (Ctrl+O) would. Moved into the MVP by ADR-0034. | MVP |

### 4.2 Viewing

| ID | Requirement | Priority |
|---|---|---|
| FR-VIEW-1 | The first viewport appears without reading more than a bounded prefix of the file (default 1 MiB). | MVP |
| FR-VIEW-2 | The user can scroll to any byte position, including the end, without the file being fully indexed. The scrollbar maps to byte offsets until a full line index exists. | MVP |
| FR-VIEW-3 | Line numbers are exact where the index has them. Elsewhere they are marked approximate or replaced by byte offsets, and the UI never shows a guessed line number as exact. | MVP |
| FR-VIEW-4 | Bytes that are not valid UTF-8 are shown as visible escapes (for example `⟨FF⟩`). Control characters are shown visibly, and tabs and CR/LF are shown consistently. | MVP |
| FR-VIEW-5 | Very long lines (≥ 1 GiB on one line) display, scroll horizontally and accept edits. Only the visible slice is laid out. | MVP |
| FR-VIEW-6 | Soft wrap is available. On large files it wraps only near the viewport, and the vertical scrollbar stays byte-based. It is on by default and turned off and on in View › Soft Wrap. Moved into the MVP by ADR-0033, which wraps near the viewport on files of every size. | MVP |
| FR-VIEW-7 | Go to line, which waits for indexing up to that line with visible progress and can be cancelled. Go to byte offset is immediate. | MVP |
| FR-VIEW-8 | When a region has not been read yet, the UI draws a placeholder and fills it in when the data arrives, and does not block. | MVP |
| FR-VIEW-9 | The row of the caret is highlighted. The bracket that matches the one at the caret is highlighted, if it is within a bounded reach of the caret. With a word selected, or the caret in one, its other occurrences on the screen are highlighted. Nothing here scans beyond the screen and a bounded reach. Added to the MVP by ADR-0034. | MVP |
| FR-VIEW-10 | View › Show Whitespace shows spaces, tabs and line endings (LF, CRLF, CR) with visible marks, without changing a byte. Added to the MVP by ADR-0034. | MVP |

### 4.3 Encoding and line endings

| ID | Requirement | Priority |
|---|---|---|
| FR-ENC-1 | The document model is a byte sequence. Saving an unedited document produces a byte-identical file. Editing changes only the edited bytes. | MVP |
| FR-ENC-2 | UTF-8 is the default interpretation. ASCII-compatible single-byte data shows as UTF-8 with escapes. | MVP |
| FR-ENC-3 | A UTF-16 BOM is detected and shown as decoded text, and saving round-trips the encoding. Before v1 this is supported for files under the large-file threshold only. | v1 |
| FR-ENC-4 | The user can choose one of 13 one-byte, ASCII-compatible encodings (Windows-125x, ISO-8859, DOS, KOI8, Mac Roman) at any file size. This changes how the bytes are shown, typed and searched, and never converts the file. A character that the encoding lacks is refused, not replaced (ADR-0018). | MVP |
| FR-ENC-5 | Line endings (LF, CRLF, CR, mixed) are preserved byte-for-byte. New lines use the dominant ending, detected from the first 1 MiB. | MVP |
| FR-ENC-6 | Multi-byte legacy encodings (Shift-JIS, GB18030 and others) can be chosen manually. | Later |
| FR-ENC-7 | The encodings of FR-ENC-4 are detected from the first 1 MiB of a file that is not UTF-8, after the first screen. The status bar marks the result as detected. Without clear evidence the file stays "not UTF-8". A choice of the user always wins (ADR-0020). | MVP |
| FR-ENC-8 | Convert the line endings of a document to LF or CRLF, and convert a document in a one-byte encoding to UTF-8, only when the user asks, as one undoable edit that does not grow memory with the file size. Added to the MVP by ADR-0034; it needs its own ADR. | MVP |

### 4.4 Editing

| ID | Requirement | Priority |
|---|---|---|
| FR-EDIT-1 | Insert, delete, newline, cut/copy/paste and selection with keyboard and mouse. | MVP |
| FR-EDIT-2 | Undo and redo with grouping of typing runs. History is bounded by a memory budget and spills to disk when exceeded. | MVP (in-memory), v1 (spill) |
| FR-EDIT-3 | Multiple cursors: add above/below, add next occurrence, select all occurrences. Select-all stops at a configurable count (default 10,000) and tells the user. | v1 |
| FR-EDIT-4 | Clipboard operations above a size cap (default 64 MiB) are refused with a message, because OS clipboards cannot hold arbitrary sizes. | MVP |
| FR-EDIT-5 | Text input supports IME composition (CJK) on every platform. | v1 |
| FR-EDIT-6 | Edits stay possible while the file is being indexed, searched or highlighted. | MVP |
| FR-EDIT-7 | Enter keeps the indentation of the line: the new line starts with the same leading spaces and tabs. Added to the MVP by ADR-0034. | MVP |
| FR-EDIT-8 | With a selection over lines, Tab indents each line and Shift+Tab outdents it, as one undoable edit; Shift+Tab without a selection outdents the line of the caret. Tab types a tab or spaces, and tabs are shown this many columns wide, from two settings (`tab_width`, default 4, and `indent_with_spaces`, default false). Added to the MVP by ADR-0034. | MVP |
| FR-EDIT-9 | Line operations on the line of the caret or the selected lines: duplicate, delete, move up and down, and toggle a line comment in the comment syntax of the language. Each is one undoable edit. Added to the MVP by ADR-0034. | MVP |
| FR-EDIT-10 | Copy and Cut with nothing selected take the whole line of the caret with its line ending, and Paste of such a line inserts it above the line of the caret. Added to the MVP by ADR-0034. | MVP |
| FR-EDIT-11 | A triple click selects the row's line, and dragging after a double or triple click extends the selection by words or lines. Added to the MVP by ADR-0034. | MVP |

### 4.5 Search and replace

| ID | Requirement | Priority |
|---|---|---|
| FR-FIND-1 | Literal search forward and backward from the cursor, optionally case-insensitive (ASCII and Unicode simple case folding). | MVP |
| FR-FIND-2 | Regex search (Rust `regex` syntax) over bytes. Matches are bounded to a maximum length (default 1 MiB), and the limit is documented and shown. | MVP |
| FR-FIND-3 | Search runs in the background with progress, cancellation and streaming results. "Find all" reports the total count and keeps at most N result positions in memory (default 100,000). | MVP (literal) |
| FR-FIND-4 | Replace one and replace all. Replace-all on a large file is one undoable operation, and its memory cost does not grow linearly in the match count beyond the in-memory budget (see ADR-0004, ADR-0028). | MVP |
| FR-FIND-5 | Whole-word matching and multi-line patterns. | v1 |

### 4.6 Saving and file integrity

| ID | Requirement | Priority |
|---|---|---|
| FR-SAVE-1 | Save and Save As. Saving runs in the background with progress. The UI stays responsive, and the document becomes read-only until the save finishes. | MVP |
| FR-SAVE-2 | Default strategy is an atomic replace: write a temporary file next to the target, flush it, rename it over the target, then flush the directory. A failure at any step leaves the original intact. | MVP |
| FR-SAVE-3 | **Override (D-3).** If the file changed on disk since it was opened or last saved, or has more than one hard link, Otworz always notifies the user before writing and asks them to confirm an override. A confirmed override writes **in place** into the existing file, which keeps its identity, hard links and `tail -f` readers. No backup copy is made. The dialog states that a crash, power loss or full disk during an in-place write can corrupt the file (ADR-0011). | MVP |
| FR-SAVE-3a | Filesystems that support neither rename nor in-place writes (object-storage FUSE mounts) fall back to save-as, found by a capability probe. | v1 |
| FR-SAVE-4 | Permissions, ownership where permitted, extended attributes, ACLs and (on macOS) file flags are preserved. A save through a symlink writes the target. | v1 |
| FR-SAVE-5 | Free space is checked before saving. If the disk fills (ENOSPC), a short write or an I/O error occurs during a save, the original stays intact and the temporary file is removed. | MVP |
| FR-SAVE-6 | External modification of the original is detected on focus, on save, and by watching or polling. The user is **always notified**, with nothing reloaded silently, and is offered *Reload*, *Keep my version* or *Override* (FR-SAVE-3). If the file was modified in place while parts of it were not cached, the document may mix old and new bytes. Otworz says so explicitly and still allows the override once the user confirms (D-7). | MVP (focus + save), v1 (watch) |
| FR-SAVE-7 | A crash recovery journal makes unsaved edits recoverable after a process crash or power loss, provided the original is unchanged. Moved into the MVP by ADR-0025. | MVP |
| FR-SAVE-8 | Append-only growth (log files) is detected and can be followed in a tail mode: the view stays at the end while the file grows. Rotation and truncation are told apart from growth. Moved into the MVP by ADR-0034; it needs its own ADR. | MVP |

### 4.7 Syntax highlighting

| ID | Requirement | Priority |
|---|---|---|
| FR-SYN-1 | Syntax highlighting by **hand-written, resumable lexers** (no Tree-sitter, ADR-0013). MVP: CSV, JSON, Python, JavaScript, TypeScript, Java, C, C++, C#, SQL, HTML with CSS, and shell (ADR-0017); the documentation formats Markdown, reStructuredText, LaTeX, AsciiDoc, XML, YAML, MDX, roff (man pages) and Org (ADR-0021). v1 adds log files and TOML. | MVP / v1 |
| FR-SYN-2 | Highlighting is exact wherever the lexer state is known. That is any line for line-local formats (logs, JSON), and anywhere the background scan has already passed for formats with multi-line constructs (CSV quoted fields, Python triple-quoted strings, Markdown fences, SQL and XML comments). Elsewhere the lexer resynchronizes heuristically and marks the region approximate until the scan arrives. Highlighting never blocks display or editing. | MVP |
| FR-SYN-3 | Language detection uses the file extension, then the shebang line, then a manual override. Nothing in the file causes code to run, and modelines are ignored. | v1 |

### 4.8 Tabs, windows, settings

| ID | Requirement | Priority |
|---|---|---|
| FR-UI-1 | Multiple tabs per window and multiple windows, all in one process (FR-OPEN-7). | MVP |
| FR-UI-2 | A status bar shows the path, encoding, line ending, cursor position (exact or approximate), indexing progress and storage health. | MVP (minimal) |
| FR-UI-3 | Settings live in one human-readable file (TOML). Every setting has a default, and no first-run wizard runs. The MVP file has the theme and the font size, which View in the main menu writes without touching other lines (ADR-0022). | MVP |
| FR-UI-4 | Key bindings follow each platform's conventions. Custom bindings come later. | v1 |
| FR-UI-5 | Light and dark themes follow the OS appearance. Until then, the theme is chosen in View in the main menu (FR-UI-10). | v1 |
| FR-UI-6 | A click on a part of the path in the status bar lists the folder that contains it. Folders open in place, and files open in a tab. It is a menu, not a file tree (ADR-0019). | MVP |
| FR-UI-7 | The caret glides to its new place and blinks softly. While typing, it is at the new place within 60 ms. As in Fleet, it pulses (grows for a moment) after each edit, and keeps pulsing while the answer is awaited. Typed characters fade in. This never delays the text, asks for no frames once nothing moves, and is off when the user asked the system for less motion (macOS so far). | MVP |
| FR-UI-8 | A right click on the text opens a menu with Cut, Copy, Paste and Select All, each with its key as the platform writes it (⌘X on macOS, Ctrl+X elsewhere). A click outside the selection first moves the caret there; Cut and Copy are off without a selection. | MVP |
| FR-UI-9 | As in Fleet, the title bar and the status bar are black in the dark theme and light grey in the light one (the status bar is red while something fails), and the title bar shows the name of the file in its middle. On macOS the window draws its own title bar; elsewhere the system's stays, with a bar of the window's own below it for the settings. | MVP |
| FR-UI-10 | View in the main menu (FR-UI-12) has the settings: Theme, a submenu with Dark and Light and a check mark at the chosen one, then the font size of the text, shown and changed by Increase, Decrease and Reset Font Size (8 to 32 px, also ⌘= / ⌘− / ⌘0). There is no gear or panel of settings (ADR-0024). Changes apply at once to all windows and are kept between runs (FR-UI-3). Reading and writing the settings never blocks the window (ADR-0022). | MVP |
| FR-UI-11 | The application has its own icon: in the Dock and the app switcher on macOS, on the executable and its windows on Windows, and on windows on X11 (ADR-0023). | MVP |
| FR-UI-12 | A ☰ button on the left of the title bar opens the main menu, by mouse or by key. File has New File (an untitled tab with an empty document, which asks for a file when it is first saved), New Window (a window without tabs), Open, Open Recent (the last 15 files, kept between runs), Save File, Save As, Close Tab and Close Window. Edit has Undo, Redo, Cut, Copy, Paste, Find, Find Next and Find Previous. View has the settings (FR-UI-10). Help has Report an Issue, which opens the issue page in the browser, and the version. Each item shows its key as the platform writes it, and is off when it would do nothing: Undo and Redo without a step, Cut and Copy without a selection (ADR-0024). | MVP |
| FR-UI-13 | A right click on a tab opens a menu with Close, Close Others, Close to the Right and Copy Path. Tabs are reordered by dragging, and a middle click closes one. Added to the MVP by ADR-0034. | MVP |
| FR-UI-14 | With a selection, the status bar shows its size: characters, and lines when it spans more than one, exact or approximate as the line numbers are. Added to the MVP by ADR-0034. | MVP |
| FR-UI-15 | Starting Otworz without paths reopens the tabs of the last session, with their caret positions, from a file kept next to the settings. Files that are gone are skipped with a note. Added to the MVP by ADR-0034; it needs its own ADR. | MVP |

## 5. Non-functional requirements

### 5.1 Performance

The targets and their definitions are in [benchmarks.md](benchmarks.md). Summary:

| ID | Metric | Target |
|---|---|---|
| NFR-PERF-1 | Cold start to first frame, empty window | < 300 ms (reference hardware) |
| NFR-PERF-1a | CLI hand-off to a running instance, to the new tab's first content frame | < 150 ms |
| NFR-PERF-2 | Open to first viewport, 100 GB local file, offset 0 | < 500 ms, cold cache |
| NFR-PERF-3 | Engine edit latency (keystroke to snapshot updated), p99 | < 1 ms |
| NFR-PERF-4 | Input event to frame submitted, p99 | < 1 refresh interval (8.3 ms at 120 Hz) |
| NFR-PERF-5 | Frame CPU time while scrolling, p99 | < 8.3 ms |
| NFR-PERF-6 | Application-managed memory, viewing mode, any file size | < 128 MiB |
| NFR-PERF-7 | Largest file in the benchmark suite | ≥ 1 TB |
| NFR-PERF-8 | Literal search throughput, cold cache, rare needle | ≥ 80% of `fio` sequential read bandwidth on the same file and device |
| NFR-PERF-9 | Literal search throughput, warm cache | ≥ 50% of `ripgrep` on the same file (provisional) |

### 5.2 Responsiveness and resources

| ID | Requirement |
|---|---|
| NFR-RES-1 | The UI thread performs no blocking operations (§2). It is enforced by API design (ADR-0008) and verified by a debug-build checker. |
| NFR-RES-2 | Every cache, queue and history has an explicit budget in bytes or entries. Unbounded growth is a bug. |
| NFR-RES-3 | Background work can be cancelled. Cancellation is observed within 50 ms for CPU work. For blocking I/O it takes effect immediately from the UI's point of view, because the stuck thread is abandoned (architecture.md §5). |
| NFR-RES-4 | When storage stalls (hard-mounted NFS, an SMB disconnect), the window keeps rendering and accepting input for already-loaded content, and shows the storage as stalled after 2 s. |
| NFR-RES-5 | Memory use stays within budget when the OS is under memory pressure. The OS page cache is never pinned. |

### 5.3 Reliability and data integrity

| ID | Requirement |
|---|---|
| NFR-REL-1 | With the default atomic strategy, a save either completes or leaves the original unchanged. The only exception is the user-confirmed in-place override (FR-SAVE-3), which trades this guarantee for keeping the file's identity. Its dialog states the risk. |
| NFR-REL-2 | Bytes are never changed silently: no normalization of encoding, line endings, BOM or trailing whitespace unless the user asks. |
| NFR-REL-3 | If the original changes underneath an open document, the user is told before any operation that would mix old and new content (see the risk in architecture.md §7). |
| NFR-REL-4 | A crash (panic) in a background job does not lose unsaved edits. A panic on the UI thread leaves a recoverable journal (v1). |

### 5.4 Portability

| ID | Requirement |
|---|---|
| NFR-PORT-1 | macOS (Apple Silicon and x86-64), Windows 10/11 x86-64 (ARM64 later), and Linux x86-64 and ARM64 on Wayland and X11. All three OSes are MVP release targets. Minimum OS versions follow GPUI's requirements, which are to be pinned in spike S1. |
| NFR-PORT-2 | The core crates build and test on all three OSes without GPUI or a GPU. |
| NFR-PORT-3 | Filesystems to support: ext4, XFS, Btrfs, APFS, NTFS, exFAT, NFSv3/v4, SMB 2/3, FUSE. Object-storage FUSE mounts get *read and save-as* support, with best-effort in-place save (§9). |

### 5.5 Security and privacy

| ID | Requirement |
|---|---|
| NFR-SEC-1 | No network access at runtime. Any later update check is opt-in. |
| NFR-SEC-2 | Opening an untrusted file never executes code. Lexers and decoders are fuzzed. A lexer that exceeds its time budget on an input is disabled for that file. |
| NFR-SEC-3 | Temporary and recovery files are created with owner-only permissions in the user's data directory or next to the target. They are never world-readable. |

### 5.6 Accessibility

| ID | Requirement | Priority |
|---|---|---|
| NFR-A11Y-1 | Controls expose roles and names through GPUI's AccessKit integration. | v1 |
| NFR-A11Y-2 | The text view exposes the visible text and the cursor to screen readers. | v1 (scope to be confirmed in spike S6) |
| NFR-A11Y-3 | All functionality is reachable by keyboard. | MVP |

### 5.7 Engineering

| ID | Requirement |
|---|---|
| NFR-ENG-1 | The core editor engine has no dependency on GPUI, a windowing system or an async runtime (ADR-0003, ADR-0008). |
| NFR-ENG-2 | Each new third-party dependency is justified in its PR and checked by `cargo deny` for licence and advisories. |
| NFR-ENG-3 | Architectural decisions are recorded as ADRs in `docs/adr/`. |
| NFR-ENG-4 | Tests are deterministic. A failing randomized test prints a seed that reproduces it. |

## 6. Constraints

- Language: Rust (ADR-0002). The toolchain is pinned in `rust-toolchain.toml`. GPUI
  sets no MSRV and tracks the latest stable Rust, so the pin follows GPUI.
- License: MIT for Otworz. Dependencies must be compatible: MIT, Apache-2.0, BSD or
  Zlib. Copyleft is not allowed in the shipped binary.
- No mandatory network services in build, test or runtime, apart from fetching crates.

## 7. Acceptance of requirements

Each MVP requirement maps to at least one automated test or benchmark in the MVP
acceptance list ([roadmap.md](roadmap.md#mvp)). A requirement with no verification
method is not accepted.

## 8. Requirements traceability

Traceability lives in code. Each test names the requirement it covers
(`// covers: FR-SAVE-5`), and `xtask trace` lists MVP requirements that no
test covers.

## 9. Challenged requirements and contradictions

The original brief contained the following tensions. The resolutions here are
proposals. Some are recorded as ADRs, and the rest need a product decision (§10).

1. **"Files larger than memory" versus multi-cursor, regex replace-all and undo.**
   Each of these can produce state proportional to the file: millions of cursors,
   millions of replacements, a huge undo history. *Resolution:* explicit caps for
   cursors and in-memory results. Replace-all on large files is a lazy transform
   stored as a single edit (ADR-0004), and undo history has a budget with disk spill.
   Users get a message when they hit a cap. Results are never silently truncated.
2. **"Syntax highlighting" versus "1 TB files" versus the 128 MB budget.**
   Tree-sitter parses from the start of the document, and its tree takes memory
   proportional to the input. A 1 TB file cannot be parsed accurately within the
   budget. *Resolution (D-5, ADR-0013):* Tree-sitter is dropped. Hand-written
   resumable lexers use constant memory and store their state in the line-index
   checkpoints. Highlighting is token-level only (no structural understanding).
   Regions not yet scanned are approximate for formats with multi-line constructs.
3. **"Native UI" versus GPUI.** GPUI draws its own widgets on the GPU and does not use
   platform widgets. It is native *code*, not a native *look and feel*. Native menus,
   dialogs and IME are available through platform integration. *Resolution:* the
   requirement is read as "native performance and platform conventions".
4. **"Minimal dependency footprint" versus GPUI.** GPUI brings in a large dependency
   tree (platform crates, font stacks, wgpu on Linux). Dropping Tree-sitter removes the
   C grammar dependencies. *Resolution:* the GPUI footprint is
   accepted as the cost of the stack. Minimality is enforced in the core crates,
   which are expected to need about 5 direct dependencies, and spike S1 measures the
   whole dependency tree and the binary size.
5. **"Editing latency p99 < 1 ms".** No GUI can deliver keystroke-to-photon latency
   under 1 ms: display refresh alone costs 8–16 ms. *Resolution:* the target is split
   into engine latency (< 1 ms), input-to-frame-submitted (< 1 refresh) and an
   informational keystroke-to-photon measurement (benchmarks.md §4.4).
6. **"Frame latency p99 < 8.3 ms" on 60 Hz displays.** Presentation is vsync-bound.
   *Resolution:* measure frame CPU time, not presentation intervals.
7. **"< 128 MB" without a definition.** GPU buffers, font atlases and the OS page
   cache can each exceed this, and none of them grows with file size. *Resolution:*
   the target applies to application-managed heap (§2). Process RSS and footprint are
   reported next to it.
8. **"Search near sequential storage bandwidth" for regex.** Complex regexes are
   CPU-bound at well below NVMe bandwidth. *Resolution:* the bandwidth target applies
   to literal search only, and regex gets a separate, CPU-relative target.
9. **"First viewport for a 100 GB file < 500 ms" on network filesystems.** A network
   round-trip and server cold cache can exceed this on their own. *Resolution:* the
   target applies to local storage. For network storage the target is
   "first viewport ≤ 500 ms + 3 × measured RTT + server latency", and it is reported
   separately.
10. **"Save integrity" versus 1 TB files.** An atomic replace needs free space equal
    to the file size and rewrites everything: about 6 minutes at 3 GB/s, hours over a
    network. In-place rewriting avoids the space cost, but a crash midway corrupts
    the file. *Resolution (D-3, ADR-0011):* atomic replace stays the default for normal
    saves. Overrides (external change, hard links) and saves with too little free space
    write in place after an explicit confirmation, with no backup. No strategy is both
    safe and cheap for length-changing edits in huge files.
11. **Referencing the original file versus concurrent external modification.**
    Avoiding a copy of a 1 TB file means the document *depends on the original staying
    unchanged*. If another process rewrites it in place, regions not yet cached change
    under the editor. *Resolution:* detection with fingerprints and watchers, plus
    reflink snapshots on copy-on-write filesystems where cheap (research item R-6).
    *Decision D-7:* warn explicitly, but allow the user to override anyway. The
    limitation is documented to users.
12. **Object-storage FUSE filesystems** (for example mountpoint-s3) do not support
    renames or random writes in general. *Resolution:* save-as or whole-file rewrite
    only, with a capability probe at save time.
13. **Startup under 300 ms on Linux.** Vulkan or GL initialisation and font discovery
    can each take a large part of this on cold start. *Resolution:* the target applies
    to warm-disk starts on the reference hardware. Cold boot is reported, not gated,
    until spike S1 provides data.
14. **Single instance (D-1) versus crash isolation.** All windows share one process,
    so a crash in any document closes all of them. *Mitigation:* background jobs are
    isolated with `catch_unwind`. The crash journal (FR-SAVE-7) matters more under this
    model, so it moved from v1 into the MVP (ADR-0025).
15. **In-place override without backup (D-3) versus "save integrity".** This is a
    conscious user choice. *Mitigation:* a free-space preflight (an in-place write
    needs only the growth in size), write ordering that never overwrites bytes still to
    be read (architecture.md §6.6), and a clear dialog.
16. **One GUI executable on Windows (D-2).** A GUI-subsystem program that attaches to
    the parent console prints `--help` and errors unreliably: the prompt returns
    before output appears, and `--wait` cannot block the shell. *Accepted:* documented
    as a limitation. Use `start /wait otworz --wait FILE` for `$EDITOR` use.
17. **Unsigned builds (D-6) versus Homebrew, winget and OS security.** macOS
    Gatekeeper and Windows SmartScreen warn on unsigned binaries, and package
    managers may restrict unsigned apps. *To verify before v1:* current Homebrew cask
    and winget policies.

## 10. Product decisions

Decided in an interactive review on 2026-12-13. Changing one needs an ADR.

| # | Question | Decision | Consequences |
|---|---|---|---|
| D-1 | One process per invocation, or a single instance? | **Single instance from the MVP.** `otworz PATH` opens a tab in the last-focused window. `--new-window` and `--wait` are available. | IPC per OS (ADR-0014). One crash closes all windows (§9.14). Hand-off target NFR-PERF-1a. |
| D-2 | Windows packaging of the CLI | **One GUI-subsystem executable** that attaches to the parent console for output. | Unreliable console output (§9.16). There is no separate shim. |
| D-3 | Saving when the file changed on disk or has hard links | **Always notify. A confirmed override writes in place, with no backup.** | Keeps identity and links. Corruption is possible on crash or full disk (§9.15, ADR-0011). |
| D-4 | Large-file threshold | **10 MB**, configurable. | Size-dependent policies switch on early, so the large-file path gets daily use and testing. |
| D-5 | Highlighting technology and languages | **Hand-written resumable lexers only. Tree-sitter is dropped.** MVP: CSV, JSON, Python, JavaScript, TypeScript, Java, C, C++, C#, SQL, HTML with CSS, shell (list changed on 2026-12-14, ADR-0017), and Markdown, reStructuredText, LaTeX, AsciiDoc, XML, YAML, MDX, roff and Org (2026-12-15, ADR-0021). v1: + logs, TOML. | Token-level highlighting only (ADR-0013). Every language is written by hand. |
| D-6 | Distribution | **GitHub Releases archives, Homebrew, winget, and Linux packages (AppImage, .deb, .rpm). No code signing.** | OS security warnings. Package-manager policy needs checking (§9.17). |
| D-7 | Override when the original was modified in place (content may be mixed) | **Warn explicitly, then allow the override.** | Users may save mixed content knowingly (§9.11). |
| — | MVP platforms | **macOS, Linux and Windows are all release targets.** | Larger MVP. Windows I/O and rendering issues surface early. |

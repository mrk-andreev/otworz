# Architecture

Status: draft, 2026-12-13. Decisions referenced as ADR-NNNN are in [adr/](adr/).
Proposed ADRs depend on the spikes in [roadmap.md](roadmap.md#spikes) and may
change.

## 1. Principles that shape the architecture

1. **The cost of opening is proportional to the viewport, not the file.** No step
   between "open" and "first frame" may read, scan or allocate in proportion to file
   size.
2. **One engine, size-dependent policies.** Small and huge files go through the same
   data structures. Size changes only *policies* (highlighting mode, indexing
   eagerness, save confirmation), which avoids two code paths that drift apart.
3. **Bytes are the truth.** The document is a byte sequence. Text interpretation
   (UTF-8, columns, graphemes) is a view computed locally around the region in use.
4. **The UI thread never waits on storage.** Storage is reached only through
   asynchronous jobs. The UI reads cached data or draws placeholders.
5. **Everything is budgeted.** Every cache, index, queue and history has a byte or
   entry budget, and exceeding it triggers eviction, spill or refusal.
6. **The core is deterministic and GUI-free.** The core crates have no GPUI, no async
   runtime and no real clock or threads in tests, so they can be simulated, fuzzed and
   compared against a reference model.

## 2. System context

```mermaid
flowchart LR
  user([User]) -->|keys, mouse, IME| app
  cli[otworz CLI] -->|paths| app
  subgraph app[otworz process]
    ui[otworz-app<br/>GPUI views] --> ed[otworz-editor<br/>headless editor model]
    ed --> text[otworz-text<br/>piece tree, page cache, line index]
    ed --> search[otworz-search]
    ed --> syntax[otworz-syntax]
    search --> text
    syntax --> text
    text --> storage[otworz-storage<br/>Storage trait + OS impls]
  end
  storage -->|pread/pwrite/rename/fsync| fs[(Local / network /<br/>FUSE filesystems)]
  app -->|journal, settings.toml, recent-files| data[(User data dir)]
```

## 3. Workspace and component boundaries

### 3.1 Proposed Cargo workspace

```
otworz/
├── Cargo.toml                # [workspace], shared lints, [workspace.dependencies]
├── rust-toolchain.toml       # pinned stable, tracks GPUI's requirement
├── deny.toml                 # cargo-deny: licences, advisories, duplicate versions
├── crates/
│   ├── otworz-storage/       # Storage/FileHandle traits, OS impls, file identity,
│   │                         # fingerprints, atomic-save primitives
│   ├── otworz-text/          # page cache, piece tree, snapshots, add log,
│   │                         # line index, undo history, byte/UTF-8 cursors
│   ├── otworz-search/        # literal + regex search over snapshots, chunking
│   ├── otworz-syntax/        # hand-written resumable lexers, highlight spans
│   ├── otworz-editor/        # headless editor: selections, commands, viewport
│   │                         # model, jobs (index/search/highlight/save), policies
│   ├── otworz-app/           # GPUI views, platform glue, binary `otworz`
│   └── otworz-testkit/       # dev-only: reference model, generators, simulated
│                             # storage with fault injection, trace recorder
├── tests/ui/                 # GPUI UI tests (may become crate `otworz-uitest`)
├── fuzz/                     # cargo-fuzz targets (outside the workspace)
├── xtask/                    # fixtures, benchmarks, fs-matrix, dependency checks
└── docs/
```

### 3.2 Dependency rules

```mermaid
flowchart TD
  app[otworz-app] --> editor[otworz-editor]
  app --> gpui[(gpui)]
  editor --> text[otworz-text]
  editor --> storage
  app --> storage
  editor --> search[otworz-search]
  editor --> syntax[otworz-syntax]
  search --> text
  syntax --> text
  text --> storage[otworz-storage]
  testkit[otworz-testkit<br/>dev-dependency only] -.-> text
  testkit -.-> storage
```

| Rule | Enforcement |
|---|---|
| Only `otworz-app` depends on `gpui`. | `xtask check-deps` runs `cargo tree -i gpui` and fails if anything else depends on it. |
| No async runtime (tokio, async-std, smol) in any crate. GPUI's executors are used only in `otworz-app`. | `cargo deny` bans list. |
| `otworz-text` and `otworz-storage` depend on at most: `memchr`, `smallvec`, `thiserror`, and `libc` or `windows-sys` (storage only). | Review plus `xtask check-deps` allow-list. |
| `otworz-testkit` appears only in `[dev-dependencies]`. | `cargo tree -e normal` check. |
| Arrows point down only. There are no cycles, and Cargo enforces that. | Cargo. |

These are crates rather than modules because the boundaries need to be enforced by
the compiler. There are six crates in total, which is deliberate: no
`otworz-core-types` or `otworz-utils` grab-bags. A new crate needs a reason written in
an ADR.

## 4. Core data model

### 4.1 Storage layer (`otworz-storage`)

```rust
// Design sketch, not final API.
pub trait Storage: Send + Sync {
    fn open_read(&self, path: &OsPath) -> io::Result<Box<dyn FileHandle>>;
    fn metadata(&self, path: &OsPath) -> io::Result<FileMeta>;
    fn create_temp_beside(&self, target: &OsPath) -> io::Result<Box<dyn WriteHandle>>;
    fn replace(&self, temp: TempPath, target: &OsPath, opts: ReplaceOpts) -> io::Result<()>;
    fn capabilities(&self, path: &OsPath) -> io::Result<FsCapabilities>; // rename? reflink? fs type
}
pub trait FileHandle: Send + Sync {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>; // pread
    fn identity(&self) -> io::Result<FileIdentity>; // dev+ino / volume+file-id, size, mtime, ctime
}
```

- **All calls block.** They are made only from I/O threads (§5). Nothing here is
  `async`.
- **Reads use `pread`, not `mmap` (ADR-0005).** With mmap, truncation by another
  process raises SIGBUS on Unix. On Windows, a mapped section stops other processes
  from truncating the file. Both make error handling on network filesystems
  impossible, and neither lets Otworz bound or measure the memory it uses.
- **Windows opens files with `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`**
  so that Otworz never blocks log writers or rotation.
- **Implementations:**
  - `OsStorage` (std plus `libc`/`windows-sys` for the identity, clone and flush
    variants).
  - `SimStorage` (in `otworz-testkit`): an in-memory filesystem with an injectable
    latency model, errors (EIO, ENOSPC, ESTALE), short reads and writes, hangs, and
    crash points.

### 4.2 Page cache (`otworz-text::cache`)

- Fixed-size pages (default 64 KiB, to be tuned in spike S2) keyed by
  `(source_id, page_index)`.
- The budget is in bytes (default 64 MiB). Eviction is CLOCK or LRU. Pinned pages,
  those visible in a viewport, are exempt up to a separate small pin budget.
- **Two read paths** (ADR-0008):
  - `try_read(range) -> Ready(bytes) | Pending(ticket)`: never blocks. Used by the UI
    and layout. A `Pending` result queues the fetch and returns at once.
  - `read_blocking(range, &IoCtx)`: only callable with an `IoCtx` capability, which
    exists only inside background jobs. The type system therefore keeps blocking
    reads off the UI thread.
- **As built for viewing (2026-12-14):** the UI does not read pages at all. It sends a
  viewport request to the file's reader thread and gets finished rows back
  (`otworz-editor::Navigator`, `FileView`). Edits go the same way: the UI sends an
  `Action` (at most 1,000 waiting), and the reader thread, which owns the `Document`,
  applies it and answers with a new screen. There is no `try_read`. When the storage
  stalls, the window stays responsive, and after about 2 s the status bar says that the
  storage does not answer (NFR-RES-4). Keys are kept (up to the 1,000) and take effect
  when it does. Until then nothing new appears, not even from cached pages.
- **As built for search (2026-12-14):** jobs that read the whole file take a
  `otworz-text::Snapshot`. An edit starts the search again. One search thread per
  file (`otworz-editor::SearchTask`) runs both "find the next match" and "count all
  matches" in 1 MiB steps. The match the user waits for goes first, and the count
  answers it where it has already been. There is no parallel scan yet (spike S3).
- Sequential scans (indexing, search) bypass the cache, or use a small ring of
  readahead buffers, so they do not evict viewport pages. On Linux they also call
  `posix_fadvise(SEQUENTIAL)`, and `DONTNEED` optionally after the scan.

### 4.3 Piece tree and snapshots (`otworz-text::tree`)

The document is a **persistent B-tree of pieces**. Each piece refers to a byte range
in one of two sources:

| Source | Content | Backing |
|---|---|---|
| `Original` | The file as opened. Treated as immutable. | The file itself through the page cache. |
| `Added` | All inserted bytes, append-only. | Memory up to a budget, then spilled to a temp file (§4.4). |

Each internal node stores a **summary**:

- byte length;
- newline count, which may be `Unknown` for original ranges not yet scanned;
- an `invalid_utf8` flag, if spike S2 shows it is needed.

Summaries compose, so offset-to-piece lookup is O(log n), as is line-to-offset
lookup where line counts are known.

- **Persistent (copy-on-write, `Arc` nodes):** a `Snapshot` is an O(1) clone. Search,
  highlighting, saving and rendering each work on their own snapshot while the user
  keeps editing. Undo can also keep old roots cheaply.
- **Why a piece tree rather than a rope or gap buffer:** ropes (ropey, xi-rope, Zed's
  `rope`) and gap buffers own their text in memory. Loading a 100 GB file into a rope
  is the very thing this project exists to avoid. A piece tree over an immutable
  original is the standard structure for referencing text without loading it, and
  VS Code uses one.
- **Why the brief's "disk-backed piece tree" is reinterpreted:** the *tree* is
  small, about 1 KB per 16 pieces, and only edits create pieces. Putting the tree
  itself on disk would add complexity and gain nothing. What lives on disk is the
  *content*, that is the original file and the spilled add log (ADR-0004).
- **Unbounded piece growth:** each edit adds up to 2 pieces. Spike S2 measured 1M
  scattered edits at 1.7M pieces and ~84 MiB of heap (37 B of tree per piece). Typing
  coalesces into one piece. Editing mode therefore has its own budget (§9), enforced
  by *compaction*: a run of many small pieces is copied into one add-log piece, and
  the add log spills to disk. A
  replace-all over many matches is represented as **one lazy transform piece**: the
  range, the pattern and the replacement, materialized on read. It does not create
  millions of pieces. This is a v1 item, and its cost is to be validated (risk R-4).
  - As built (2026-12-18, ADR-0028): the transform is the output of Replace All over a
    snapshot. One pass keeps checkpoints between matches, and a read does the
    replacing again from the checkpoint before it. The whole document becomes one
    piece of it, which later edits split like any other.

### 4.4 Add log

- Inserted bytes are appended to a buffer. When the buffer reaches its budget
  (default 8 MiB), it is flushed to a temp file in the user's data directory (owner
  only, deleted on clean exit). After that it is read through the same page cache
  as the original.
- The add log doubles as the content store for the crash journal (§6.8).
- **As built (2026-12-14):** the log stays in memory and is limited to 256 MiB per
  document. Beyond that, edits are refused with a message. Spilling comes with the
  crash journal (v1).

### 4.5 Sparse line index

- **Checkpoints** are `(byte_offset, line_number)` pairs recorded by a background
  scan, which counts newlines with `memchr`.
- **Granularity adapts to keep the index within budget.** The index budget defaults
  to 16 MiB, or 1 M checkpoints at 16 bytes each. For a 1 TB file that means one
  checkpoint per ~1 MB. Resolving a line inside a block then means scanning at most
  that block, which is ~0.1 ms when cached.
- **The scan order is viewport-first.** The block around the viewport is scanned
  first, then the scan proceeds from the start toward the end. This makes go-to-line
  progress monotonic, and the status bar shows "indexed to X%".
- **Positions are addressed by byte offset.** All positions in the editor are byte
  offsets. Line and column are derived values. Before the index reaches a position,
  its line number is shown as `~N` (an estimate from average line length) or omitted
  (FR-VIEW-3).
- Edits update the summaries in the piece tree, so the index stays valid. Index
  blocks touched by edits are rescanned lazily.
- **Lexer state:** each checkpoint also stores the syntax lexer's state at that
  offset (≤ 16 bytes, §6.5), so highlighting can resume exactly from any scanned
  checkpoint.
- **Cost:** a full scan of 1 TB takes about 6 min at 3 GB/s and about 3 h at
  100 MB/s on a network. Indexing therefore runs as a low-priority background job
  that can be cancelled and resumed. It never blocks anything.

### 4.6 Undo and redo

- History is a list of transactions, each holding forward and inverse operations on
  byte ranges, plus selection state.
- **Budget:** default 32 MiB in memory. Beyond that, the oldest transactions spill
  to the journal file or are dropped, depending on a setting, and the user is told.
- Large deleted ranges reference their original pieces. Deleting 50 GB therefore
  costs a few pieces, not 50 GB of copied text.
- **As built (2026-12-14):** a step keeps the version of the piece tree before it, which
  shares all unchanged nodes, so undo restores that version. Up to 5,000 steps are
  kept and the oldest are dropped. Typing is grouped by word.

### 4.7 Text interpretation

- Decoding UTF-8 for display is **local**: each visible line, or each visible slice
  of a long line, is decoded on its own. Invalid sequences show as escapes, and the
  byte mapping is kept so that cursor movement and selections stay exact.
- Column and grapheme computations use `unicode-segmentation`, or an equivalent,
  only on the visible slice.
- Columns in "line:col" are byte-based internally. The UI shows character columns
  computed locally. On lines longer than a cap (default 1 MiB), it shows byte columns.
- One-byte charsets (FR-ENC-4) are another way to read the same bytes, at any size. The
  charset belongs to the view, not to the document (ADR-0018). It is detected together
  with the line ending (§6.5.1), once, and only while nothing is edited (ADR-0020).
- UTF-16 (v1, small files) is transcoded into an internal UTF-8 document with an
  encoding tag and transcoded back on save. This makes UTF-16 the one exception to
  "the original is referenced", and so it is limited to files under the large-file
  threshold.

### 4.8 Size-dependent policies

| Policy | Small file (< threshold) | Large file (≥ threshold) |
|---|---|---|
| Line index | Full scan at open in the background (usually done before the first frame) | Viewport-first, low priority |
| Highlighting | Lexer state for the whole file within the first background pass, exact | Lexer resumed from the nearest checkpoint. Unscanned regions are heuristically resynchronized and marked "approximate" (ADR-0013) |
| Soft wrap (on by default, ADR-0033) | Viewport-local | Viewport-local |
| Find all | Exact count and positions | Count plus the first N positions, streaming |
| Save | Atomic, silent | Atomic with free-space check and a progress dialog. Above the confirm threshold (default 4 GiB) the strategy is confirmed |
| Undo history | Normal | Same budget, spill enabled |

## 5. Concurrency and scheduling

```mermaid
flowchart LR
  subgraph UI[UI thread: GPUI foreground]
    input[input/events] --> model[editor model<br/>apply edit to tree]
    model --> render[layout + paint<br/>try_read only]
  end
  subgraph CPU[CPU workers: GPUI background executor]
    idx[line index job]
    srch[search job]
    hl[highlight job]
  end
  subgraph IO[I/O threads: dedicated, disposable]
    rd[pread / write / fsync / rename]
  end
  render -- Pending tickets --> IO
  CPU -- read_blocking --> IO
  IO -- page ready --> UI
  CPU -- versioned results --> UI
```

- **The UI thread** applies edits directly to the piece tree. An edit is an
  in-memory tree operation with no I/O, which is how the < 1 ms engine latency is
  met. Rendering uses `try_read` only.
- **CPU jobs** (indexing, search, highlighting, save serialization) are written as
  plain synchronous functions in the core crates:
  `fn step(&mut self, snapshot, budget: &Budget, cancel: &CancelToken) -> Progress`.
  The application layer runs them on GPUI's background executor. The core therefore
  stays runtime-free, and tests can drive jobs step by step without threads
  (ADR-0008).
- **Budgets:** each job step gets a byte and time budget, for example 4 MiB or 5 ms.
  This keeps cancellation latency and fairness bounded.
- **I/O threads** are a separate small pool (default 4) that performs blocking
  syscalls. A thread stuck in the kernel can never be cancelled, for example in
  uninterruptible sleep on a hard-mounted NFS export. Such a thread is
  **abandoned**: the request is marked cancelled, its result is discarded on
  arrival, and the pool spawns a replacement, up to a hard cap (default 16). Once the
  cap is reached, that storage is marked stalled and new requests to it fail fast
  until it recovers. `close()` also runs on I/O threads, because closing a file on
  NFS can block while it flushes.
- **Result versioning:** every job result carries the snapshot version it was
  computed for. The UI drops stale results or rebases them through the edit history.
  It never blocks to wait for one.
- **Determinism in tests:** blocking I/O on real threads is invisible to GPUI's
  deterministic test scheduler. In tests the I/O pool is therefore replaced by
  `SimStorage` with completions delivered as scheduler tasks, so `run_until_parked()`
  and seeded interleavings cover I/O ordering too.

## 6. Data flows

### 6.1 Open and first viewport

1. The CLI parses the paths and either hands them to a running instance (§6.9) or
   becomes the instance. The app opens a window or tab *before* touching the file and
   shows the path with a spinner. Startup work is therefore independent of the file.
2. An I/O job opens the file and stats it, records `FileIdentity` and fingerprints the
   first and last 64 KiB. Its result creates a document with one piece,
   `Original[0..size)`.
3. A read of the first viewport (default 256 KiB, or the tail for `+end`) goes
   straight to the I/O pool at high priority.
4. When the bytes arrive, the UI lays out the visible lines and presents them. Done:
   the cost so far is O(viewport).
5. Background jobs start: the line index (viewport-first), language detection, and
   highlighting according to policy.

Critical path: `exec → window → open+stat → 1 pread → layout → present`. Each step
is timed with trace spans (benchmarks.md §4.2).

### 6.2 Scroll into an unloaded region

The scrollbar maps to byte offsets. Dragging to 73% gives `offset = 0.73 × (len − bytes
on the screen)`, so the thumb is at the bottom exactly when the end is on the screen. The
view seeks backward from there to the previous newline, bounded by the long-line cap,
using a bounded read. Missing pages show as placeholders, and the frame never waits.
Fast scrolling coalesces requests, so only the latest target is fetched.

### 6.3 Edit

`keystroke → command → tree.insert(offset, bytes)` (append to the add log, split one
piece, update summaries on the path, O(log n)) `→ new snapshot version → invalidate
the layout of the affected lines → notify highlight and search jobs → frame`. Nothing
in this path touches storage.

**As built (2026-12-14):** the path runs on the reader thread (§4.2) and can read the
pages around the edit, for example to find a character boundary. After an edit, lexer
states behind it are used only once lexing from the edit has arrived at the same state.

### 6.4 Search

1. Search pins a snapshot and iterates pieces in order. It reads chunks (default
   4 MiB) through `read_blocking`, bypassing the page cache.
2. Literal search uses `memchr::memmem`, and regex uses `regex-automata` on bytes.
   Adjacent chunks overlap by `max_match_len - 1` bytes so that matches spanning a
   boundary are found. That is why regex matches have a length cap (FR-FIND-2).
   **As built (2026-12-17):** `^` and `$` are line ends (LF or CRLF), and `.` is no
   part of one. In a one-byte charset, each chunk is copied as UTF-8 for a regex, one
   character for each byte, so that classes, case and `\b` are those of Unicode, and
   matches are mapped back to the file's bytes. The copy and its map take up to 7 bytes
   for each byte of the chunk. The match at a position is what the
   regex matches first there among matches of at most 1 MiB, as if the file ended after
   them; look-around sees one character on each side. So a match depends only on the
   bytes near it, and chunks overlap by 1 MiB plus 4 bytes. A regex that can match
   more than 1 MiB may look at 2 MiB for each position, so a step stops after the
   regex has looked at 16 MiB and the next step goes on from there (NFR-RES-3). The
   screen marks matches that start at most 16 KiB before it.
3. Matches stream to the UI as byte offsets, with a count and up to N positions.
   Parallelism splits the file into K regions, one job per region, with each job
   reading sequentially. K is tuned by spike S3 because parallel reads on HDDs and
   network filesystems can be slower than sequential ones.

### 6.5 Highlighting

See ADR-0013. Highlighting uses hand-written lexers. A lexer is a byte-level state
machine whose state at a line start is a few bytes, for example "inside a
triple-quoted string opened with `"""`".

- **Checkpointed state:** the line-index scan (§4.5) also runs the lexer and stores
  its state in each checkpoint, which adds ≤ 16 bytes per checkpoint. Highlighting a
  viewport means resuming the lexer from the nearest checkpoint before it, which
  costs at most one checkpoint block.
- **Line-local formats** (logs, JSON, since JSON strings cannot contain raw newlines)
  are exact from any line start, with no checkpoint needed.
- **Formats with multi-line constructs** (CSV quoted fields, Python triple-quoted
  strings, Markdown fences, YAML block scalars, SQL and XML comments) are exact where
  the scan has passed. Before that, each lexer resynchronizes with a per-language
  heuristic, and the region is marked approximate until the scan arrives.
- **Edits** relex from the checkpoint before the edit until the lexer state matches
  the stored state again. That point is usually within a line.
- Lexers run on bytes, and invalid UTF-8 is its own token class. Each lexer step has a
  time budget, and a lexer that exceeds it is disabled for that document.

**As built (2026-12-14):**

- A lexer can stop after any byte, not only at a line start, so a file that is one long
  line works like any other. Its state takes at most 8 bytes.
- `otworz-text` does not know about lexers. The scan job in `otworz-editor` passes each
  block it reads to both the line index and the lexer. The states are stored there.
- The scan needs only states, so it takes shortcuts: for JSON it lexes only the last line
  of each block, and for CSV it jumps from quote to quote.
- States every 64 KiB around the screen are kept, so that scrolling up does not lex a
  whole checkpoint block for each frame.
- The lexers look at each byte a bounded number of times. As a safety net, the editor
  times them: lexing for one screen, or for one step of the scan, may take 500 ms plus
  250 ns a byte, on bytes already read. A lexer over budget is not run again for that
  file, which is then shown without colours (NFR-SEC-2, ADR-0032).
- Bytes that are not valid UTF-8 are coloured by the display code, in files of any
  language.
- C, C++, C#, Java, JavaScript and TypeScript share one lexer with a table of rules
  (`code.rs`). HTML runs the JavaScript and CSS lexers inside `<script>` and `<style>`
  (ADR-0017). XML runs the HTML lexer, and MDX the Markdown lexer with the JavaScript
  lexer for `import` and `export` lines. The lexers of prose formats share their inline
  spans, such as `*emphasis*`, in `markup.rs` (ADR-0021).
- If a lexer panics, the rows are shown again without colours and the file stays open.

### 6.5.1 Status bar details

The line and column of the caret, the encoding and the line ending (FR-UI-2) are not part
of a screen of rows, because they can need more of the file. The reader thread works them
out after each screen, when nothing else is to do, in steps of at most 64 KiB for the
format. So they can be a moment older than the rows, and never delay them.

- The line is an estimate, marked `~`, until the line index covers the caret.
- Columns count characters from the start of the line, as in go to line. More than 64 KiB
  into a line, the byte offset is shown instead.
- Encoding and line ending come from the first 1 MiB, and are looked at again when that
  part changes. New lines use the same result (FR-ENC-5).

In a narrow window, messages and the file name stay. The folders of the path go first, then
the size and number of lines, then the details from the right.

The menus of the bar are part of the pane. The one for the encoding sends an action to the
reader thread, like an edit that changes no bytes. The one for the path (ADR-0019) lists
folders through `otworz_storage::folder`, in short-lived threads of their own, because the
reader thread may be waiting for the storage of the document.

### 6.6 Save

```mermaid
sequenceDiagram
  participant UI
  participant Job as Save job
  participant FS
  UI->>Job: save(snapshot v42, strategy)
  Job->>FS: statvfs, capability probe (rename? reflink? fs type)
  Job->>FS: create temp beside target (O_EXCL, 0600)
  loop pieces in order
    Job->>FS: read original/add-log ranges, write temp
  end
  Job->>FS: fsync temp (F_FULLFSYNC on macOS)
  Job->>FS: copy metadata (perms, xattrs, ACLs)
  Job->>FS: verify identity of target unchanged since open (else abort → conflict)
  Job->>FS: rename temp → target (ReplaceFileW / MoveFileEx on Windows)
  Job->>FS: fsync parent directory (Unix)
  Job-->>UI: saved v42; new identity
```

- During the save the document is read-only (FR-SAVE-1). Concurrent edits during a
  save would need a rebase of the pieces onto the new file. That is possible, but it
  is postponed past v1.
- **After an atomic replace**, the old original is still readable through the open
  handle: unlinked files stay alive on Unix, and Windows allows it with
  `FILE_SHARE_DELETE`. On NFS the "silly rename" behaves the same way. The document
  is then re-rooted on the new file as a single piece `Original'[0..len)`, which
  frees all old pieces and add-log content.
- **Override in place (D-3):** if the target changed since open, or has more than
  one hard link, the user is always notified. After confirmation, the snapshot is
  written **into the existing file** with no temp file and no backup:
  1. Preflight free space. Only the growth in size is needed.
  2. Read the original bytes still needed from the *open handle*. After an external
     replace this is the old inode. After an in-place external change it may be mixed
     content (D-7, the user was warned).
  3. Write in an order that never overwrites bytes still to be read. When content
     shifts right, write back-to-front from the end. When it shifts left, write
     front-to-back. Overlapping regions go through a bounded buffer.
  4. Truncate or extend to the new length, then flush.
  A crash midway leaves the file corrupt. The confirmation dialog says so.
- Save-as only (object storage) and the capability probe are in ADR-0011.
- **As built (2026-12-14)**, `otworz-storage::save` and `otworz-editor::save`:
  - After an atomic replace the document is not re-rooted. It keeps reading from the old
    original, so undo goes back beyond the save. The cost is that the space of the old
    file is not freed until the tab closes. Later saves do not add further copies.
  - After an override the opened file itself has changed, so the document is opened
    again and its undo history is lost.
  - An override runs on the reader thread, so no screen shows a half-written file.
  - The temp file is called `.NAME.otworz-save-N` and is locked while it is written. A
    killed save leaves it behind, so the next save of the same file removes those that
    are not locked. Until then it takes up to the size of the document.
  - Free space is checked before an atomic save, not yet on Windows. Too little of it is
    a question, not a refusal, because the number can be wrong (ADR-0016).
  - Missing: keeping ownership, extended attributes and ACLs (v1).
- **As built (2026-12-17):** an in-place save writes through the `save::Target` trait,
  which `std::fs::File` implements and `otworz-testkit::SimDisk` simulates with faults.
  There is no full `Storage` trait yet (§4.1): opening, `stat` and `rename` are tested
  on real filesystems.

### 6.7 External change detection

- **Signals:**
  - OS watcher (`notify`-style: FSEvents, inotify, ReadDirectoryChangesW). It is
    unreliable on network filesystems.
  - Polling `FileIdentity` every 2 s while the window has focus, and on every focus
    gain.
  - Fingerprint comparison before saving.
- **Classification:**
  - *Unchanged*.
  - *Appended*: size grew and the fingerprint of the old tail still matches.
  - *Truncated*: size shrank.
  - *Replaced*: the inode or file ID changed, as in log rotation or an atomic save by
    another editor.
  - *Modified in place*: same identity, but mtime or fingerprint changed.
- **Response (D-3):** always notify, never reload silently. A banner offers *Reload*,
  *Keep my version* or *Override*, where override is an in-place write after
  confirmation (§6.6). For *modified in place* while the document has uncached
  regions, the banner warns that the document may already mix old and new bytes. The
  override is still allowed (D-7).
- **As built (2026-12-14):** the file is checked when its window or tab comes to the
  front, and before and after writing a save. The status bar reports a change, and
  saving then asks. There is no watcher or polling, and changes are not classified.

### 6.8 Crash recovery (v1)

A per-document journal in the user's data directory holds:

- the original's identity and fingerprint;
- the add log;
- an append-only operation log, fsynced in batches every 1 s or every 1 MiB.

On startup, leftover journals are offered for recovery. **Limitation:** recovery
replays edits on top of the original. If the original changed after the crash, only
the edited regions are recoverable, and the user is told. Single instance (§6.9)
makes the journal more important, since one crash closes every window.

> **As built (ADR-0025, 2026-12-17).** The journal holds the inserted bytes and, about
> once a second while there are unsaved changes, the list of pieces of the current
> version, instead of an operation log: undo puts back an older tree, which a log of
> edits would not describe. After a save, pieces are translated to the saved file,
> and bytes the save left out are copied in. Files of the journal are in
> `otworz_storage::journal`, the format in `otworz_editor::journal`, and the session
> writes it on the document's thread. A file that changed since is not recovered: the
> user is told, and the journal is kept. Recovering the edited regions alone is not
> done yet.

### 6.9 Process model: single instance (ADR-0014)

1. `otworz [--new-window] [--wait] PATH...` resolves the paths to absolute OS paths
   *without* touching the filesystem beyond `cwd`. It then tries to connect to the
   per-user endpoint: a Unix domain socket in `$XDG_RUNTIME_DIR` (Linux) or in the
   per-user temp dir (macOS) with mode 0600, or a named pipe whose ACL allows only
   the current user (Windows).
2. **If an instance answers**, the CLI sends `{paths, cwd, flags}` with a protocol
   version, receives an acknowledgement and exits. With `--wait` it stays until the
   tabs close. The running instance opens tabs in the last-focused window, or a new
   window with `--new-window`, and focuses an existing tab for a file already open
   (FR-OPEN-6).
3. **If nothing answers**, this process becomes the instance. It binds the endpoint
   atomically (lock file plus bind), and removes a stale socket left by a crashed
   instance after a failed connect.
4. On macOS, Finder "Open with" arrives as Apple Events to the running app, and is
   routed into the same "open paths" command.
5. **Races:** two simultaneous first launches are resolved by the bind lock. The
   loser forwards to the winner.

**As built (2026-12-14, macOS and Linux):**

- The socket and the lock file are in `otworz-<uid>/` under the directory named above.
  That directory must belong to the user and be closed to others, or Otworz runs
  without hand-off. This matters where the temp dir is a shared `/tmp`.
- The kernel releases the lock however the process ends, so whoever gets the lock may
  replace a socket that was left behind.
- The instance acknowledges a command only when its tabs exist. Until then the CLI tries
  again, so a command that meets a quitting instance is not lost.
- Finding out whether a file is open already needs a `stat`, which can hang on network
  storage. The tab therefore appears first, and is replaced by the existing one when the
  answer arrives.
- A tab opens its file when it is first shown, and gives its cached pages back when it
  is hidden. All files share one page cache budget (§9); each visible one may hold 8
  pages (512 KiB) beyond it.
- **`--wait` with no instance running (2026-12-17):** the invocation starts
  `otworz --instance-only` as a separate process, in its own process group, and hands its
  files to it like any later invocation. So the wait ends with its tabs, not with the
  application. That process quits after 30 s if no files arrive. If it cannot be started,
  the invocation becomes the instance as before, and the wait lasts until otworz quits.
- **Windows (2026-12-17, compiled and linted, not yet run on Windows):** the lock file
  and a file with the pipe's name are in `%LOCALAPPDATA%\Otworz`. The instance creates
  a pipe with a random name (`FILE_FLAG_FIRST_PIPE_INSTANCE`, so the name was nobody's),
  an access list for the current user only, and `PIPE_REJECT_REMOTE_CLIENTS`, then writes
  the name into that folder. Other users cannot read the name or take it first.
  Invocations connect with `SECURITY_IDENTIFICATION`, so the instance cannot act as
  them. Paths travel as UTF-16. Pipes have no read timeout, so an invocation waits for
  the first reply on a thread that it gives up after 5 s; the instance reads each
  message without a limit, since only processes of the same user can connect.

## 7. Failure modes and their handling

| Failure | Effect without mitigation | Mitigation |
|---|---|---|
| Original modified in place by another process while open | Regions not yet cached silently show new content. Saving mixes old and new. | §6.7 detection and an explicit warning; sampled page checksums for pages already read; reflink snapshot at open on APFS, Btrfs, XFS and ReFS (research R-6). The user may still override (D-7). The residual risk is documented. |
| Original truncated (log rotation by copy-and-truncate) | Reads past the new EOF return short reads | Treat a short read as an external change and show a banner. Never SIGBUS, thanks to ADR-0005. |
| Hard-mounted NFS hangs | Threads stuck in D state | Abandon the I/O thread (§5), mark the storage stalled, and keep the UI alive. |
| `ESTALE` (NFS) or a disconnect (SMB) | Reads fail | Retry policy with backoff. Unsaved edits are safe in the journal. Offer save-as to another location. |
| ENOSPC during save | Partial temp file | Delete the temp file and leave the original untouched (atomic strategy). |
| Power loss during save | Torn file | Write temp, fsync, rename, fsync dir. Verified with `dm-log-writes` replay (testing.md §7.4). |
| Lexer hang or panic on hostile input | UI hang or process crash (closes all windows: single instance) | Lexers are pure Rust without `unsafe`, fuzzed, and time-budgeted. A panic is caught at the job boundary and that document's highlighting is disabled. |
| Crash during in-place override | Corrupted target file | User-confirmed risk (D-3). Free-space preflight and safe write ordering reduce the window. |
| Process crash (single instance) | All windows close, unsaved edits are lost | Crash journal (§6.8), `catch_unwind` around jobs |
| Panic in a background job | Lost job | Jobs are isolated (`catch_unwind` at job boundaries), the error is reported and the document stays intact: it goes back to the version from before the job, with its undo history. |

## 8. Rendering and viewport

- `otworz-editor` owns a **viewport model**: the visible byte range, the visual rows,
  and the horizontal offset for long lines. It produces a `DisplaySnapshot`: the
  visible lines as styled runs plus cursor and selection geometry. Text measurement
  comes from the application layer through a trait, so it can be tested headlessly
  with a monospace measurer.
- `otworz-app` turns a `DisplaySnapshot` into GPUI elements: a custom element that
  shapes lines with GPUI's text system and caches shaped lines by
  `(content hash, style)`. The cache has a budget, as does everything else.
- **Long lines:** only the visible column window, plus a margin, is shaped. Shaping a
  1 GiB line is never attempted. Cursor movement across a long line uses byte
  arithmetic with local grapheme scanning.
- **Caret animation (FR-UI-7):** only the painting lags behind. When a screen arrives, its
  text is painted in the next frame, and the painted caret starts from where it is, also
  in the middle of an earlier move. Places are relative to the rows, so the caret stays
  with its text while scrolling, and appears without a glide in another part of the file.
  After an edit the caret pulses: it grows wider and taller and shrinks back, in beats
  of 0.3 s. A beat starts again while the screen
  for the edit is awaited, or while keys follow each other.
  Frames are asked for only while something moves. Blinking uses a timer, and only while
  the window is active. All times come from the executor's clock, so tests are exact.
- **Frame budget:** layout plus paint < 8.3 ms p99, measured by `xtask bench ui`.

## 9. Memory budget

Proposed defaults, which spike S2 and the MVP will validate:

| Component | Viewing mode | Editing mode (additional) |
|---|---|---|
| Page cache | 64 MiB | — |
| Line index | ≤ 16 MiB | — |
| Piece tree + in-memory add log | < 1 MiB | ≤ 8 MiB + 8 MiB, then spill |
| Undo history | — | ≤ 32 MiB, then spill or drop |
| Lexer state (in line-index checkpoints) and highlight span cache | ≤ 8 MiB | — |
| Search state and results | ≤ 8 MiB | — |
| Layout and shaped-line caches | ≤ 16 MiB | — |
| UI framework heap (GPUI entities, fonts metadata) | Unknown: S1's 2.6 MB excluded fonts and text (withdrawn). S12 off-screen: ≈ 11 MB including one file's page cache | — |
| **Total target, application-managed** | **< 128 MiB** | < 192 MiB (proposed) |

The budget is **global across tabs**, not per document. Ten open tabs of 1 TB files
share one page cache. GPU memory, font atlases and the OS page cache fall outside the
target and are reported separately.

**Withdrawn 2026-12-14 (S1 drew no text, re-measure).** S1 finding (macOS): GPUI's own Rust heap is small: 2.6 MB for a 1M-line viewer.
Process footprint is dominated by window drawables (IOSurface, 30–45 MB at 1,200 × 800
@2x), which scale with window size and are outside the application-managed budget.
Linux and Windows are still to be measured.

## 10. Platform layer notes

| Concern | macOS | Linux | Windows |
|---|---|---|---|
| Durable flush | `F_FULLFSYNC` (`fsync` does not reach stable storage on Apple hardware). Rust's `File::sync_all` uses it on Apple targets, to be verified for the pinned toolchain. | `fsync` file + parent dir | `FlushFileBuffers` |
| Atomic replace | `rename` (or `renamex_np`) | `rename` (+ `renameat2` RENAME_NOREPLACE for temp creation) | `ReplaceFileW` (keeps ACLs and ADS) or `MoveFileExW(MOVEFILE_REPLACE_EXISTING \| MOVEFILE_WRITE_THROUGH)` |
| Cheap snapshot | `clonefile` (APFS) | `FICLONE` (Btrfs, XFS with reflink) | ReFS block cloning (rare on client machines) |
| File identity | dev + ino | dev + ino | volume serial + 128-bit file ID |
| Watcher | FSEvents | inotify (fanotify not needed) | ReadDirectoryChangesW |
| Non-UTF-8 paths | bytes | bytes | WTF-16 (`OsString`) |
| Long paths | — | — | `\\?\` prefix handling |
| CLI launching | `.app` bundle + CLI symlink; Apple Events for "open with" | `.desktop` file | One GUI-subsystem exe; `AttachConsole(ATTACH_PARENT_PROCESS)` for `--help` and errors (D-2) |
| Single-instance endpoint | Unix socket, 0600, per-user temp dir | Unix socket in `$XDG_RUNTIME_DIR` | Named pipe with a current-user ACL |

## 11. Evaluation of the proposed stack

| Proposal | Verdict | Alternatives considered | Rationale and conditions |
|---|---|---|---|
| **Rust** | Accept (ADR-0002) | C++, Zig, Go | Memory safety around unsafe-heavy I/O; mature ecosystem: `memchr`, `regex`, `proptest`, `cargo-fuzz`. GPUI is Rust-only. |
| **GPUI** | Accept provisionally, behind the `otworz-app` boundary, with exit criteria (ADR-0003) | egui, Iced, Slint, Floem, Xilem/Masonry, native per platform, Qt (cxx-qt), Tauri/web | **For:** proven at text-editor scale in Zed; GPU text rendering; macOS, Windows and Linux support (verified in the README, 2026-12-13); deterministic test scheduler; headless rendering for screenshots; AccessKit integration. **Against:** pre-1.0 with breaking changes; no MSRV policy (tracks latest stable); a heavy dependency tree; documentation still young; the crates.io release (0.3.0, 2026-12-09) lags `main`. **Exit criteria:** spike S1 shows startup, memory, Linux and Windows stability, and IME working. Otherwise fall back to egui or Iced with a custom text view (cost: 2–4 weeks; only `otworz-app` is affected). |
| **Tree-sitter** | **Rejected** (decision D-5; ADR-0013 supersedes ADR-0009) | syntect, hand-written lexers | Tree-sitter parses from the start of the file and its memory grows with input, so it cannot be exact on huge files within budget. It also adds C grammar dependencies. Hand-written resumable lexers are exact once scanned, use constant memory and add no dependencies, at the cost of token-level-only highlighting and per-language effort. |
| **Disk-backed piece tree** | Accept, reinterpreted: an in-memory persistent piece tree over disk-backed *content* (ADR-0004) | Rope (ropey), gap buffer, block or paged temp-file model (EmEditor-style), whole-file temp copy | Only a piece tree over the unmodified original keeps open cost O(1) in file size. A copy-based model costs O(file) disk I/O at open. |
| **Sparse line index** | Accept (ADR-0007) | Full line index (8 bytes per line: 1 TB of 100-byte lines = 80 GB of index, impossible), no index (go-to-line always scans) | Adaptive checkpoints keep the index within budget. Byte-offset addressing makes the UI correct before the index finishes. |
| **Bounded page cache** | Accept, with `pread` instead of `mmap` (ADR-0005) | mmap with OS paging; `O_DIRECT` with own cache only | mmap gives up error handling (SIGBUS), memory accounting and Windows share semantics. `O_DIRECT` loses the OS readahead and the shared cache and is not portable. Data cached by both the OS and Otworz is an accepted cost: about 64 MiB. |
| **SIMD-accelerated search** | Accept the goal; reject hand-written SIMD (ADR-0010) | Custom SIMD kernels, GPU search | `memchr` (memmem) and `regex-automata` already use SIMD (Teddy, AVX2, NEON). Cold search is I/O-bound. Custom SIMD would add unsafe code for no measured gain, and is reconsidered only with profiling evidence. |
| **Background scheduling with cancellation and budgets** | Accept, and keep it runtime-free in the core (ADR-0008) | tokio everywhere; rayon; io_uring / IOCP | The core exposes synchronous resumable steps and the app runs them on GPUI executors. Blocking I/O goes on disposable threads. io_uring and IOCP add platform-specific complexity, and are reconsidered only if spike S3 shows thread-pool I/O cannot reach the bandwidth targets. |

## 12. Open architectural questions

They are tracked as spikes and risks in [roadmap.md](roadmap.md#risk-register).

1. GPUI's baseline memory and startup on each OS (S1).
2. Page size, cache policy and tree fan-out (S2).
3. I/O parallelism per storage class; behaviour of abandoned threads on NFS, SMB and
   FUSE (S3).
4. Lexer state model, resync heuristics and throughput for CSV, JSON and Python (S4).
9. Single-instance IPC: protocol versioning between CLI and instance after upgrades, and endpoint security (ADR-0014).
5. Save semantics across the filesystem matrix (S5).
6. Whether GPUI test contexts can expose the AccessKit tree for semantic locators
   (S6).
7. Rendering and editing of 1 GiB single-line files (S7).
8. Whether reflink snapshots at open are practical: permissions, placement and
   cleanup (R-6).

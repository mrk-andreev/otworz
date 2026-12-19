//! Produces the rows on screen from a file of any size, reading only what they need.

use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use otworz_search::Needle;
use otworz_storage::{FileHandle, IoCtx};
use otworz_syntax::{Class, Language};
use otworz_text::cache::CacheBudget;
use otworz_text::charset::Charset;
use otworz_text::display::{DEFAULT_TAB_WIDTH, RowText, wrap_starts_with_tab_width};
use otworz_text::document::{Document, Version};
use otworz_text::line_index::{Count, LineIndex, count_newlines};
use otworz_text::rows::{
    MAX_ROW_LEN, WRAP_BREAK, WRAP_MAX_ROW_LEN, row_starts, row_starts_every, window, window_every,
};
use otworz_text::snapshot::Snapshot;

use crate::Position;
use crate::details::Details;
use crate::edit::{DEFAULT_MAX_CURSORS, History, SelectMode, Selection};
use crate::syntax::{FileScan, LOOKAHEAD, LexerBudget, Syntax};

pub(crate) const PAGE_SIZE: u64 = 64 << 10;
/// Most rows moved by one request, so that one request reads a bounded range.
const MAX_STEP: u64 = 10_000;
/// Newlines are counted up to this far from a known line number before the index
/// covers the position. Keeps the first lines exact while the scan is running.
const EXACT_REACH: u64 = 1 << 20;
/// Bytes around the screen read to mark matches. A regex can reach 1 MiB, which would
/// be read again for every screen.
const HIGHLIGHT_REACH: usize = 16 << 10;

/// How much of the start of the file decides the language.
const HEAD: u64 = 4 << 10;
/// Newlines are counted from the last screen if it is this near, instead of asking the
/// index, which can read a whole block.
const NEAR: u64 = 64 << 10;
/// Columns are counted in at most this much of a line; further ones are clamped.
const COLUMN_REACH: u64 = 1 << 20;
/// Maximum distance scanned to find a matching bracket (FR-VIEW-9).
const BRACKET_REACH: u64 = 16 << 10;
/// Maximum byte length of a word whose occurrences on screen are highlighted (FR-VIEW-9).
const MAX_HIGHLIGHT_WORD: usize = 128;

/// Asks for a screen of rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Identifies the request, so that replies to older ones can be dropped.
    pub generation: u64,
    pub target: Target,
    /// Rows that fit completely on the screen.
    pub visible: usize,
    /// Columns that rows wrap at, or `None` to not wrap (FR-VIEW-6, ADR-0033).
    pub wrap: Option<usize>,
    /// Columns per tab stop (FR-EDIT-8).
    pub tab_width: u8,
    /// Show spaces, tabs and line endings as visible marks (FR-VIEW-10).
    pub show_whitespace: bool,
    /// Highlight everything that matches this.
    pub needle: Option<Arc<Needle>>,
    /// The bytes to point out: a position the user went to, or the current match.
    pub mark: Option<Range<u64>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The screen that starts `delta` rows from the row containing `anchor`.
    Rows { anchor: u64, delta: i64 },
    /// The screen with this position in its upper part. The position is marked.
    ///
    /// Ask for a line only once the index has reached it, or is complete; a line after
    /// the last one shows the end of the file.
    Position(Position),
    /// The screen that starts at `anchor`, moved just enough to show the caret.
    Caret { anchor: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Offset of the row's first byte.
    pub offset: u64,
    /// Visible text, see [`RowText`].
    pub text: String,
    /// 1-based line number, or `None` if the row continues a long line.
    pub line: Option<u64>,
    /// Parts of `text` that have a colour, in order.
    pub tokens: Vec<(Range<usize>, Class)>,
    /// Parts of `text` that stand for bytes that have no meaning in the charset.
    pub invalid: Vec<Range<usize>>,
    /// Parts of `text` that are visible whitespace marks (FR-VIEW-10).
    pub whitespace: Vec<Range<usize>>,
    /// Parts of `text` that match the needle.
    pub matches: Vec<Range<usize>>,
    /// Matching bracket pair at the caret, if on this row (FR-VIEW-9).
    pub brackets: Vec<Range<usize>>,
    /// Other occurrences on the screen of the selected word or word at the caret (FR-VIEW-9).
    pub word_occurrences: Vec<Range<usize>>,
    /// The selected part of `text`, and whether the line end after it is selected too.
    pub selected: Range<usize>,
    pub newline_selected: bool,
    /// Where in `text` the caret is, if it is in this row.
    pub caret: Option<usize>,
    /// Additional selected ranges on this row from extra cursors (FR-EDIT-3).
    pub extra_selections: Vec<Range<usize>>,
    /// Additional caret positions on this row from extra cursors (FR-EDIT-3).
    pub extra_carets: Vec<usize>,
    /// The marked part of `text`. Empty if only the row is marked.
    pub mark: Option<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub request: Request,
    /// Offset of the first row.
    pub start: u64,
    /// Offset after the last row that is completely visible.
    pub end: u64,
    /// Up to `visible + 1` rows: the last one may be cut off by the window edge.
    pub rows: Vec<Row>,
    /// Whether the line numbers are exact or extrapolated (FR-VIEW-3).
    pub lines_exact: bool,
    /// Decides the tokens, if it is a known one.
    pub language: Option<Language>,
    /// Whether the tokens are certain, or a guess that is right for most files
    /// (FR-SYN-2).
    pub tokens_exact: bool,
    /// The lexer of this language took longer than its budget, so the file has no
    /// colours for as long as it is open (NFR-SEC-2).
    pub lexer_too_slow: Option<Language>,
    /// Size of the document.
    pub size: u64,
    /// Lines in the document.
    pub lines: Count,
    /// Whether there are changes that are not saved.
    pub modified: bool,
    /// Whether Undo and Redo would do something, for menus.
    pub can_undo: bool,
    pub can_redo: bool,
    pub selection: Selection,
    /// Total number of active cursors (1 for single cursor, >1 for multi-cursor, FR-EDIT-3).
    pub cursor_count: usize,
    /// Set when Select All Occurrences stopped at the cursor cap (FR-EDIT-3).
    pub cursor_cap_hit: Option<usize>,
    /// Active charset of the document view.
    pub charset: Charset,
    /// The bytes marked in `rows`.
    pub mark: Option<Range<u64>>,
}

/// A token and where it is in the file.
type FileToken = (Range<u64>, Class);

/// One open file. Lives on a background thread.
#[derive(Debug)]
pub struct FileView {
    pub(crate) doc: Document,
    pub(crate) history: History,
    pub(crate) selection: Selection,
    /// Additional cursors/selections, sorted and disjoint from `selection` (FR-EDIT-3).
    pub(crate) extra_selections: Vec<Selection>,
    /// Maximum total cursors allowed (configurable, default 10,000, FR-EDIT-3).
    pub(crate) max_cursors: usize,
    /// Set when `SelectAllOccurrences` hit `max_cursors` so the UI can tell the user.
    pub(crate) cursor_cap_hit: Option<usize>,
    /// The column that moving up and down tries to keep.
    pub(crate) goal: Option<usize>,
    /// How the bytes are read.
    pub(crate) charset: Charset,
    pub(crate) charset_is_detected: bool,
    /// Until the start of the file is looked at or the user decides.
    pub(crate) detects_charset: bool,
    pub(crate) details: Details,
    /// The mark the caret was put on.
    last_mark: Option<Range<u64>>,
    /// A position whose line is known exactly: `(offset, newlines before it)`.
    known: (u64, u64),
    syntax: Option<Syntax>,
    lexer_budget: LexerBudget,
    /// Colours are off for good: this lexer took longer than its budget.
    lexer_too_slow: Option<Language>,
    /// Columns that rows wrap at, from the last screen asked for. Moving the caret up and
    /// down goes by the same rows as that screen shows.
    pub(crate) wrap: Option<usize>,
    /// Columns per tab stop, from the last screen asked for (FR-EDIT-8).
    pub(crate) tab_width: u8,
    /// The initial word or line selected by a double or triple click, kept while dragging
    /// so extending backward past it keeps it selected (FR-EDIT-11).
    pub(crate) select_origin: Option<(Range<u64>, SelectMode)>,
}

impl FileView {
    #[must_use]
    pub fn new(file: Arc<dyn FileHandle>, budget: Arc<CacheBudget>) -> Self {
        let doc = Document::new(file, budget);
        Self {
            history: History::new(&doc),
            doc,
            selection: Selection::default(),
            extra_selections: Vec::new(),
            max_cursors: DEFAULT_MAX_CURSORS,
            cursor_cap_hit: None,
            goal: None,
            charset: Charset::default(),
            charset_is_detected: false,
            detects_charset: true,
            details: Details::default(),
            last_mark: None,
            known: (0, 0),
            syntax: None,
            lexer_budget: LexerBudget::default(),
            lexer_too_slow: None,
            wrap: None,
            tab_width: DEFAULT_TAB_WIDTH as u8,
            select_origin: None,
        }
    }

    /// How long lexing may take before colours are turned off (ADR-0032). A scan that
    /// is running already keeps the budget it had.
    pub fn set_lexer_budget(&mut self, budget: LexerBudget) {
        if let Some(syntax) = &mut self.syntax {
            syntax.set_budget(budget.clone());
        }
        self.lexer_budget = budget;
    }

    /// Sets the maximum number of simultaneous cursors (FR-EDIT-3, default 10,000).
    pub fn set_max_cursors(&mut self, max: usize) {
        self.max_cursors = max.max(1);
    }

    #[must_use]
    pub fn cursor_count(&self) -> usize {
        1 + self.extra_selections.len()
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.doc.size()
    }

    #[must_use]
    pub fn index(&self) -> Arc<LineIndex> {
        self.doc.index().clone()
    }

    /// Gives cached memory back while the file is not on the screen.
    pub fn release_memory(&mut self) {
        self.doc.release_memory();
    }

    /// For jobs that read the whole document.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.doc.snapshot()
    }

    /// Transforms made from now on are numbered from this on (ADR-0028).
    #[must_use]
    pub fn next_transform_id(&self) -> u64 {
        self.doc.next_transform_id()
    }

    #[must_use]
    pub fn version(&self) -> Version {
        self.doc.version()
    }

    /// This version is on the disk now. Undo still works, because the file as it was
    /// opened stays open.
    pub fn saved(&mut self, version: Version) {
        self.history.saved(version);
    }

    /// Call after a method has panicked, with the version and the selection from before.
    /// The document and the undo history survive. What can be worked out again is dropped,
    /// because it may be half done, and colours are switched off, because they are the
    /// most likely cause.
    pub fn recover(&mut self, version: &Version, selection: Selection) {
        self.doc.restore(version);
        self.doc.release_memory();
        self.history.recover();
        self.selection = selection;
        self.goal = None;
        self.known = (0, 0);
        self.details = Details::default();
        self.syntax = None;
    }

    #[must_use]
    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub(crate) fn after_change(&mut self, at: u64, old: u64, new: u64) {
        if at < self.known.0 {
            self.known = (0, 0);
        }
        self.details.changed(at);
        if let Some(syntax) = &mut self.syntax {
            syntax.changed(at, old, new);
        }
    }

    /// Finds out the language, which gives the rows colours. Call it before
    /// [`scan`](Self::scan). Does nothing once a lexer was too slow for this file.
    pub fn detect_language(&mut self, io: &IoCtx, path: &Path) -> io::Result<()> {
        if self.lexer_too_slow.is_some() {
            return Ok(());
        }
        let head = self.doc.read(io, 0..HEAD.min(self.size()))?;
        let language = Language::detect(path, &head);
        let interval = self.doc.index().interval();
        let budget = &self.lexer_budget;
        self.syntax = language.map(|l| Syntax::new(l, interval, budget.clone()));
        Ok(())
    }

    /// Manually overrides the language used for highlighting (FR-SYN-3).
    pub fn set_language(&mut self, language: Option<Language>) {
        self.lexer_too_slow = None;
        let interval = self.doc.index().interval();
        let budget = &self.lexer_budget;
        self.syntax = language.map(|l| Syntax::new(l, interval, budget.clone()));
    }

    /// The job that counts all lines and prepares exact colours. Run it only after the
    /// first viewport is shown.
    #[must_use]
    pub fn scan(&self) -> FileScan {
        let syntax = self.syntax.as_ref();
        FileScan::new(self.doc.original().clone(), self.index(), syntax)
    }

    pub(crate) fn language(&self) -> Option<Language> {
        self.syntax
            .as_ref()
            .map(Syntax::language)
            .or(self.lexer_too_slow)
    }

    pub fn viewport(&mut self, io: &IoCtx, request: &Request) -> io::Result<Viewport> {
        self.wrap = request.wrap;
        self.tab_width = request.tab_width.max(1);
        let size = self.size();
        let screen = request.visible.max(1) as u64;
        let (row, delta, mark) = match &request.target {
            Target::Rows { anchor, delta } => {
                (self.row_at(io, *anchor)?, *delta, request.mark.clone())
            }
            Target::Position(position) => {
                let mark = self.locate(io, position)?;
                let row = self.row_at(io, mark.start)?;
                (row, -(screen as i64 / 3), Some(mark))
            }
            Target::Caret { anchor } => {
                let top = self.row_at(io, *anchor)?;
                let caret = self.row_at(io, self.selection.head)?;
                let highest = self.step(io, caret, 1 - screen as i64)?;
                (top.clamp(highest, caret), 0, None)
            }
        };
        if mark != self.last_mark {
            if let Some(mark) = &mark {
                // Going somewhere moves the caret there, and a found text is selected.
                self.select(mark.start, false);
                if request.needle.is_some() {
                    self.select(mark.end, true);
                }
            }
            self.last_mark.clone_from(&mark);
        }
        let mut start = self.step(io, row, delta)?;
        // Do not move past the screen on which the last row is at the bottom.
        let moves_freely = matches!(request.target, Target::Rows { .. }) && delta <= 0;
        if !moves_freely && size - start <= screen * self.max_row_len() {
            let last = self.row_at(io, size)?;
            let last_screen = self.step(io, last, -(screen as i64 - 1))?;
            start = start.min(if delta > 0 {
                last_screen.max(row)
            } else {
                last_screen
            });
        }

        let wanted = screen as usize + 1;
        // Enough bytes for `wanted` rows. Wrapped rows can be long, but seldom are, so
        // more is read only when it is needed.
        let most = start
            .saturating_add(wanted as u64 * self.max_row_len())
            .min(size);
        let mut end = start.saturating_add(wanted as u64 * MAX_ROW_LEN).min(size);
        let (buf, base, mut bounds) = loop {
            let found = self.row_starts(io, start, end)?;
            if found.2.len() > wanted || end >= most {
                break found;
            }
            end = start.saturating_add(4 * (end - start)).min(most);
        };
        let reaches_end = end == size && bounds.len() <= wanted;
        bounds.push(end);
        bounds.truncate(wanted + 1);
        let shown = bounds.len() - 1;
        let matches = match &request.needle {
            Some(needle) => self.matches(io, needle, start, bounds[shown])?,
            None => Vec::new(),
        };
        let (tokens, tokens_exact) = self.tokens(io, start, bounds[shown])?;
        let (first_line, lines_exact) = match self.newlines_before(io, start)? {
            Count::Exact(n) => (n + 1, true),
            Count::Estimate(n) => (n + 1, false),
        };
        let selection = self.selection;
        let selected = selection.range();
        let brackets = self.matching_brackets(io, selection.head)?;
        let word_occurrences = self.word_occurrences(io, &buf, base, start..bounds[shown])?;
        let lines = match self.doc.newlines_before(io, size) {
            Count::Exact(n) => Count::Exact(n + 1),
            Count::Estimate(n) => Count::Estimate(n + 1),
        };
        let mut line = first_line;
        let rows = (0..shown)
            .map(|i| {
                let row = bounds[i]..bounds[i + 1];
                let (from, to) = ((row.start - base) as usize, (row.end - base) as usize);
                let starts_line = from == 0 || buf[from - 1] == b'\n';
                // The first row's line is counted already, whether or not it starts it.
                if starts_line && i > 0 {
                    line += 1;
                }
                let shown_as = RowText::format(
                    &buf[from..to],
                    self.charset,
                    usize::from(self.tab_width),
                    request.show_whitespace,
                );
                let text_range = |bytes: &Range<u64>| {
                    let clip = |at: u64| (at.clamp(row.start, row.end) - row.start) as usize;
                    shown_as.range(&(clip(bytes.start)..clip(bytes.end)))
                };
                let after = matches.partition_point(|m| m.end <= row.start);
                let in_row = matches[after..].iter().take_while(|m| m.start < row.end);
                let matches = in_row.map(text_range).filter(|m| !m.is_empty()).collect();
                let row_brackets = brackets
                    .iter()
                    .filter(|b| b.start < row.end && b.end > row.start)
                    .map(text_range)
                    .filter(|r| !r.is_empty())
                    .collect();
                let after = word_occurrences.partition_point(|w| w.end <= row.start);
                let in_row = word_occurrences[after..]
                    .iter()
                    .take_while(|w| w.start < row.end);
                let word_occurrences = in_row.map(text_range).filter(|w| !w.is_empty()).collect();
                let after = tokens.partition_point(|t| t.0.end <= row.start);
                let in_row = tokens[after..].iter().take_while(|t| t.0.start < row.end);
                let tokens = in_row.map(|(bytes, class)| (text_range(bytes), *class));
                let tokens = tokens.filter(|t| !t.0.is_empty()).collect();
                let last = reaches_end && i + 1 == shown;
                let mark = mark.as_ref().filter(|m| {
                    row.contains(&m.start)
                        || (m.start < row.start && m.end > row.start)
                        || (last && m.start >= row.end)
                });
                let here = row.contains(&selection.head) || (last && selection.head >= row.end);
                let newline = row.end.saturating_sub(1);
                let mut extra_selections = Vec::new();
                let mut extra_carets = Vec::new();
                for extra in &self.extra_selections {
                    let r = extra.range();
                    if !r.is_empty() && r.start < row.end && r.end > row.start {
                        let mapped = text_range(&r);
                        if !mapped.is_empty() {
                            extra_selections.push(mapped);
                        }
                    }
                    if row.contains(&extra.head) || (last && extra.head >= row.end) {
                        extra_carets.push(text_range(&(extra.head..extra.head)).start);
                    }
                }
                Row {
                    offset: row.start,
                    selected: text_range(&selected),
                    newline_selected: buf[from..to].ends_with(b"\n") && selected.contains(&newline),
                    caret: here.then(|| text_range(&(selection.head..selection.head)).start),
                    extra_selections,
                    extra_carets,
                    tokens,
                    matches,
                    brackets: row_brackets,
                    word_occurrences,
                    mark: mark.map(text_range),
                    invalid: shown_as.invalid,
                    whitespace: shown_as.whitespace,
                    text: shown_as.text,
                    line: starts_line.then_some(line),
                }
            })
            .collect();
        Ok(Viewport {
            request: request.clone(),
            start,
            // A position at the very end is visible when the last row is.
            end: if shown < wanted {
                size + 1
            } else {
                bounds[wanted - 1]
            },
            rows,
            lines_exact,
            language: self.syntax.as_ref().map(Syntax::language),
            tokens_exact,
            lexer_too_slow: self.lexer_too_slow,
            size,
            lines,
            modified: self.history.is_modified(&self.doc),
            can_undo: self.history.can_undo_redo().0,
            can_redo: self.history.can_undo_redo().1,
            selection,
            cursor_count: 1 + self.extra_selections.len(),
            cursor_cap_hit: self.cursor_cap_hit.take(),
            charset: self.charset,
            mark,
        })
    }

    /// The tokens in `from..to`, and whether they are certain. There are none from the
    /// screen on which the lexer is found to take longer than its budget, here or in the
    /// scan.
    fn tokens(&mut self, io: &IoCtx, from: u64, to: u64) -> io::Result<(Vec<FileToken>, bool)> {
        let Some(syntax) = &mut self.syntax else {
            return Ok((Vec::new(), true));
        };
        syntax.start_screen();
        let lexed = if syntax.is_too_slow() {
            None
        } else {
            let (state, exact) = syntax.state_at(io, &mut self.doc, from)?;
            let end = to.saturating_add(LOOKAHEAD).min(self.doc.size());
            let bytes = self.doc.read(io, from..end)?;
            // Finding the state may have used up the budget already.
            (!syntax.is_too_slow()).then(|| (syntax.tokens(state, &bytes), exact))
        };
        let Some((tokens, exact)) = lexed.filter(|_| !syntax.is_too_slow()) else {
            self.lexer_too_slow = Some(syntax.language());
            self.syntax = None;
            return Ok((Vec::new(), true));
        };
        let tokens = tokens.into_iter();
        let in_file = |t: &Range<usize>| from + t.start as u64..from + t.end as u64;
        Ok((
            tokens.map(|t| (in_file(&t.range), t.class)).collect(),
            exact,
        ))
    }

    /// Parts of `from..to` that match, including matches that are cut off at its ends.
    /// A match of a regex that starts more than [`HIGHLIGHT_REACH`] bytes before is not
    /// marked, and one near the end may be decided as if the file ended there: the
    /// match that the search finds is marked anyway.
    fn matches(
        &mut self,
        io: &IoCtx,
        needle: &Needle,
        from: u64,
        to: u64,
    ) -> io::Result<Vec<Range<u64>>> {
        let around = needle.reach().min(HIGHLIGHT_REACH) as u64 - 1;
        let base = from.saturating_sub(around);
        let hay = self.doc.read(io, base..to.saturating_add(around))?;
        let covered = needle.covered(&hay).into_iter();
        Ok(covered
            .map(|m| base + m.start as u64..base + m.end as u64)
            .collect())
    }

    /// The bytes to mark for a position. A line without a column is an empty range.
    fn locate(&mut self, io: &IoCtx, position: &Position) -> io::Result<Range<u64>> {
        let size = self.size();
        let (line, column) = match position {
            Position::Match(range) => return Ok(range.start.min(size)..range.end.min(size)),
            Position::Byte(at) => return Ok((*at).min(size)..at.saturating_add(1).min(size)),
            Position::Line { line, column } => (*line, *column),
        };
        let Some(start) = self.doc.line_start(io, line)? else {
            return Ok(size..size);
        };
        let Some(column) = column else {
            return Ok(start..start);
        };
        // A character is at most 4 bytes.
        let reach = column.saturating_mul(4).min(COLUMN_REACH);
        let buf = self.doc.read(io, start..start.saturating_add(reach))?;
        let line = &buf[..memchr::memchr(b'\n', &buf).unwrap_or(buf.len())];
        let mut lengths = self.charset.chars(line).map(|(_, len)| len);
        let mut at = 0;
        for len in lengths.by_ref().take(column as usize - 1) {
            at += len;
        }
        let len = lengths.next().unwrap_or(0);
        Ok(start + at as u64..start + (at + len) as u64)
    }

    /// Row starts in `from..=to`, with the bytes they were found in and the offset of
    /// the first of those bytes.
    ///
    /// With soft wrap, long lines are broken [`WRAP_BREAK`] apart instead, and a row
    /// also starts where the text between two breaks is wrapped (ADR-0033). Wrapping
    /// needs all of that text, which is at most `WRAP_MAX_ROW_LEN` long, so this reads
    /// that much more on each side: wrapping stays local to the screen however large the
    /// file is.
    fn row_starts(
        &mut self,
        io: &IoCtx,
        from: u64,
        to: u64,
    ) -> io::Result<(Vec<u8>, u64, Vec<u64>)> {
        let size = self.size();
        let Some(width) = self.wrap else {
            let win = window(size, from, to);
            let buf = self.doc.read(io, win.clone())?;
            let starts = row_starts(&buf, size, from, to);
            return Ok((buf, win.start, starts));
        };
        let to = to.min(size);
        let (near, far) = (
            from.saturating_sub(WRAP_MAX_ROW_LEN),
            to.saturating_add(WRAP_MAX_ROW_LEN).min(size),
        );
        let win = window_every(WRAP_BREAK, size, near, far);
        let buf = self.doc.read(io, win.clone())?;
        let rows = row_starts_every(WRAP_BREAK, &buf, size, near, far);
        let mut starts = Vec::new();
        for (i, &row) in rows.iter().enumerate() {
            if row > to {
                break;
            }
            let end = rows.get(i + 1).copied().unwrap_or(far);
            if row >= from {
                starts.push(row);
            }
            if end <= from {
                continue;
            }
            let bytes = &buf[(row - win.start) as usize..(end - win.start) as usize];
            let wrapped =
                wrap_starts_with_tab_width(bytes, self.charset, width, usize::from(self.tab_width))
                    .into_iter();
            starts.extend(
                wrapped
                    .map(|at| row + at as u64)
                    .filter(|at| (from..=to).contains(at)),
            );
        }
        Ok((buf, win.start, starts))
    }

    /// The longest a row can be.
    fn max_row_len(&self) -> u64 {
        if self.wrap.is_some() {
            WRAP_MAX_ROW_LEN
        } else {
            MAX_ROW_LEN
        }
    }

    /// Finds the bracket at or before `head` and its matching partner within
    /// `BRACKET_REACH` bytes (FR-VIEW-9).
    fn matching_brackets(&mut self, io: &IoCtx, head: u64) -> io::Result<Vec<Range<u64>>> {
        let size = self.size();
        if size == 0 {
            return Ok(Vec::new());
        }
        let probe_start = head.saturating_sub(1);
        let probe_end = head.saturating_add(1).min(size);
        let probe = self.doc.read(io, probe_start..probe_end)?;
        let at_head = (head < size)
            .then(|| probe[(head - probe_start) as usize])
            .and_then(bracket_info)
            .map(|info| (head, info));
        let before_head = (head > 0)
            .then(|| probe[0])
            .and_then(bracket_info)
            .map(|info| (head - 1, info));
        let Some((at, (open, close, forward))) = at_head.or(before_head) else {
            return Ok(Vec::new());
        };
        let partner = if forward {
            let end = at.saturating_add(1 + BRACKET_REACH).min(size);
            let slice = self.doc.read(io, at + 1..end)?;
            let mut depth = 1u32;
            slice
                .iter()
                .position(|&b| {
                    if b == open {
                        depth += 1;
                    } else if b == close {
                        depth -= 1;
                        if depth == 0 {
                            return true;
                        }
                    }
                    false
                })
                .map(|i| at + 1 + i as u64)
        } else {
            let start = at.saturating_sub(BRACKET_REACH);
            let slice = self.doc.read(io, start..at)?;
            let mut depth = 1u32;
            slice
                .iter()
                .rposition(|&b| {
                    if b == close {
                        depth += 1;
                    } else if b == open {
                        depth -= 1;
                        if depth == 0 {
                            return true;
                        }
                    }
                    false
                })
                .map(|i| start + i as u64)
        };
        let Some(other) = partner else {
            return Ok(Vec::new());
        };
        let (a, b) = (at.min(other), at.max(other));
        Ok(vec![a..a + 1, b..b + 1])
    }

    /// Finds other whole-word occurrences on the screen (`screen`, inside `buf` starting
    /// at `base`) of the selected word or the word at the caret (FR-VIEW-9).
    fn word_occurrences(
        &mut self,
        io: &IoCtx,
        buf: &[u8],
        base: u64,
        screen: Range<u64>,
    ) -> io::Result<Vec<Range<u64>>> {
        let size = self.size();
        let selected = self.selection.range();
        let active: Option<(Range<u64>, Vec<u8>)> = if !selected.is_empty() {
            let len = selected.end - selected.start;
            if len == 0 || len > MAX_HIGHLIGHT_WORD as u64 {
                None
            } else {
                let probe_start = selected.start.saturating_sub(1);
                let probe_end = selected.end.saturating_add(1).min(size);
                let slice = self.doc.read(io, probe_start..probe_end)?;
                let left_ok = selected.start == 0 || !is_word_byte(slice[0]);
                let right_ok =
                    selected.end == size || slice.last().is_none_or(|&b| !is_word_byte(b));
                let from = (selected.start - probe_start) as usize;
                let to = (selected.end - probe_start) as usize;
                let word = &slice[from..to];
                (left_ok && right_ok && word.iter().all(|&b| is_word_byte(b)))
                    .then(|| (selected, word.to_vec()))
            }
        } else {
            let head = self.selection.head;
            let reach = MAX_HIGHLIGHT_WORD as u64 + 1;
            let from = head.saturating_sub(reach);
            let to = head.saturating_add(reach).min(size);
            let slice = self.doc.read(io, from..to)?;
            let mid = (head - from) as usize;
            let on_word = slice.get(mid).is_some_and(|&b| is_word_byte(b))
                || (mid > 0 && is_word_byte(slice[mid - 1]));
            if !on_word {
                None
            } else {
                let left = slice[..mid]
                    .iter()
                    .rev()
                    .take_while(|&&b| is_word_byte(b))
                    .count();
                let right = slice[mid..]
                    .iter()
                    .take_while(|&&b| is_word_byte(b))
                    .count();
                let start = mid - left;
                let end = mid + right;
                let len = end - start;
                // Only if it didn't hit the reach cap without a boundary.
                let left_bounded = start > 0 || from == 0;
                let right_bounded = end < slice.len() || to == size;
                (len > 0 && len <= MAX_HIGHLIGHT_WORD && left_bounded && right_bounded).then(|| {
                    (
                        from + start as u64..from + end as u64,
                        slice[start..end].to_vec(),
                    )
                })
            }
        };
        let Some((active_range, word)) = active else {
            return Ok(Vec::new());
        };
        let s_from = (screen.start - base) as usize;
        let s_to = (screen.end - base) as usize;
        let hay = &buf[s_from..s_to];
        if hay.len() < word.len() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut pos = 0;
        while pos + word.len() <= hay.len() {
            let Some(found) = memchr::memchr(word[0], &hay[pos..]) else {
                break;
            };
            let i = pos + found;
            if i + word.len() > hay.len() {
                break;
            }
            if &hay[i..i + word.len()] == word.as_slice() {
                let abs_start = screen.start + i as u64;
                let abs_end = abs_start + word.len() as u64;
                let left_ok = if i > 0 {
                    !is_word_byte(hay[i - 1])
                } else if s_from > 0 {
                    !is_word_byte(buf[s_from - 1])
                } else {
                    abs_start == 0
                };
                let right_ok = if i + word.len() < hay.len() {
                    !is_word_byte(hay[i + word.len()])
                } else if s_to < buf.len() {
                    !is_word_byte(buf[s_to])
                } else {
                    abs_end == size
                };
                if left_ok && right_ok && (abs_start..abs_end) != active_range {
                    out.push(abs_start..abs_end);
                }
                pos = i + word.len();
            } else {
                pos = i + 1;
            }
        }
        Ok(out)
    }

    /// The start of the row containing `offset`.
    pub(crate) fn row_at(&mut self, io: &IoCtx, offset: u64) -> io::Result<u64> {
        let offset = offset.min(self.size());
        let from = offset.saturating_sub(self.max_row_len());
        let (_, _, starts) = self.row_starts(io, from, offset)?;
        // No row is longer, so one starts in that range.
        Ok(starts.last().copied().unwrap_or(0))
    }

    /// Moves `delta` rows from the row start `start`, stopping at either end.
    ///
    /// Looks as far as rows without wrapping can reach first, and further only if it
    /// has to: wrapped rows can be longer, but are usually shorter.
    pub(crate) fn step(&mut self, io: &IoCtx, start: u64, delta: i64) -> io::Result<u64> {
        let n = delta.unsigned_abs().min(MAX_STEP);
        let most = n * self.max_row_len();
        let mut reach = n * MAX_ROW_LEN;
        loop {
            if delta > 0 && start < self.size() {
                let to = start.saturating_add(reach).min(self.size());
                let (_, _, starts) = self.row_starts(io, start + 1, to)?;
                if let Some(target) = starts.get(n as usize - 1) {
                    return Ok(*target);
                }
                if to == self.size() || reach >= most {
                    return Ok(starts.last().copied().unwrap_or(start));
                }
            } else if delta < 0 && start > 0 {
                let from = start.saturating_sub(reach);
                let (_, _, starts) = self.row_starts(io, from, start - 1)?;
                if starts.len() >= n as usize || from == 0 || reach >= most {
                    let target = starts.len().saturating_sub(n as usize);
                    return Ok(starts.get(target).copied().unwrap_or(0));
                }
            } else {
                return Ok(start);
            }
            reach = (reach * 4).min(most);
        }
    }

    /// Newlines before `offset`. Exact if the index covers it, or if a known position is
    /// near enough to count from.
    fn newlines_before(&mut self, io: &IoCtx, offset: u64) -> io::Result<Count> {
        let (at, newlines) = self.known;
        let distance = at.abs_diff(offset);
        let count = if distance > NEAR {
            self.doc.newlines_before(io, offset)
        } else {
            Count::Estimate(0)
        };
        let newlines = match count {
            Count::Exact(n) => n,
            Count::Estimate(_) if distance <= EXACT_REACH => {
                let between = self.count_newlines(io, at.min(offset), at.max(offset))?;
                if at <= offset {
                    newlines + between
                } else {
                    newlines - between
                }
            }
            estimate @ Count::Estimate(_) => return Ok(estimate),
        };
        self.known = (offset, newlines);
        Ok(Count::Exact(newlines))
    }

    /// The same for a place that can be far from the screen. The next screen still counts
    /// from the last one.
    pub(crate) fn count_lines_to(&mut self, io: &IoCtx, offset: u64) -> io::Result<Count> {
        let known = self.known;
        let count = self.newlines_before(io, offset);
        self.known = known;
        count
    }

    fn count_newlines(&mut self, io: &IoCtx, from: u64, to: u64) -> io::Result<u64> {
        let mut newlines = 0;
        let mut at = from;
        while at < to {
            let end = to.min(at + PAGE_SIZE);
            newlines += count_newlines(&self.doc.read(io, at..end)?);
            at = end;
        }
        Ok(newlines)
    }
}

/// `(open, close, scan_forward)` for ASCII brackets (FR-VIEW-9).
fn bracket_info(b: u8) -> Option<(u8, u8, bool)> {
    Some(match b {
        b'(' => (b'(', b')', true),
        b')' => (b'(', b')', false),
        b'[' => (b'[', b']', true),
        b']' => (b'[', b']', false),
        b'{' => (b'{', b'}', true),
        b'}' => (b'{', b'}', false),
        _ => return None,
    })
}

fn is_word_byte(b: u8) -> bool {
    b == b'_' || b >= 0x80 || b.is_ascii_alphanumeric()
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // ranges are what is compared
mod tests {
    use super::*;
    use crate::{Action, Motion};
    use otworz_testkit::SimFile;
    use proptest::prelude::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Duration;

    fn request(anchor: u64, delta: i64, visible: usize) -> Request {
        Request {
            generation: 1,
            target: Target::Rows { anchor, delta },
            visible,
            wrap: None,
            tab_width: DEFAULT_TAB_WIDTH as u8,
            show_whitespace: false,
            needle: None,
            mark: None,
        }
    }

    fn go_to(position: Position, visible: usize) -> Request {
        Request {
            target: Target::Position(position),
            ..request(0, 0, visible)
        }
    }

    /// Every row of the file, computed the simple way.
    fn reference(bytes: &[u8]) -> Vec<Row> {
        reference_wrapped(bytes, None)
    }

    /// Every row of the file, the text between breaks wrapped at `wrap` columns.
    fn reference_wrapped(bytes: &[u8], wrap: Option<usize>) -> Vec<Row> {
        let size = bytes.len() as u64;
        let rows = match wrap {
            Some(_) => row_starts_every(WRAP_BREAK, bytes, size, 0, size),
            None => row_starts(bytes, size, 0, size),
        };
        let mut bounds = Vec::new();
        for (i, &row) in rows.iter().enumerate() {
            bounds.push(row);
            if let Some(width) = wrap {
                let end = rows.get(i + 1).map_or(bytes.len(), |e| *e as usize);
                let wrapped = wrap_starts_with_tab_width(
                    &bytes[row as usize..end],
                    Charset::Utf8,
                    width,
                    DEFAULT_TAB_WIDTH,
                );
                bounds.extend(wrapped.into_iter().map(|at| row + at as u64));
            }
        }
        bounds.push(size);
        bounds
            .windows(2)
            .map(|w| {
                let before = &bytes[..w[0] as usize];
                let text = RowText::new(&bytes[w[0] as usize..w[1] as usize], Charset::Utf8);
                Row {
                    offset: w[0],
                    text: text.text,
                    tokens: Vec::new(),
                    invalid: text.invalid,
                    whitespace: Vec::new(),
                    selected: 0..0,
                    newline_selected: false,
                    caret: None,
                    extra_selections: Vec::new(),
                    extra_carets: Vec::new(),
                    matches: Vec::new(),
                    brackets: Vec::new(),
                    word_occurrences: Vec::new(),
                    mark: None,
                    line: (before.is_empty() || before.ends_with(b"\n"))
                        .then(|| count_newlines(before) + 1),
                }
            })
            .collect()
    }

    fn file() -> impl Strategy<Value = Vec<u8>> {
        let line = prop_oneof![
            4 => prop::collection::vec(any::<u8>(), 0..60),
            1 => (0..4usize, 100..700usize)
                .prop_map(|(shift, n)| ["x".repeat(shift), "я世🎉".repeat(n / 3)].concat().into_bytes()),
        ];
        prop::collection::vec(line, 0..40).prop_map(|l| l.join(&b'\n'))
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(256))]
        // covers: FR-VIEW-2, FR-VIEW-3
        #[test]
        fn every_viewport_matches_the_reference(
            bytes in file(),
            moves in prop::collection::vec((0.0..=1.0f64, -60..60i64, 1..30usize), 1..20),
            scan_first in any::<bool>(),
        ) {
            let io = IoCtx::for_background_thread();
            let all = reference(&bytes);
            let mut view = file_view(Arc::new(SimFile::new(&bytes).with_short_reads(97)));
            if scan_first {
                while view.scan().step(&io).unwrap() {}
            }
            for (at, delta, visible) in moves {
                let anchor = (at * bytes.len() as f64) as u64;
                let mut v = view.viewport(&io, &request(anchor, delta, visible)).unwrap();
                for row in &mut v.rows {
                    let here = row.offset == 0;
                    prop_assert_eq!(row.caret.take(), here.then_some(0));
                    row.brackets.clear();
                    row.word_occurrences.clear();
                }
                let row = all.iter().rposition(|r| r.offset <= anchor).unwrap();
                let mut first = (row as i64 + delta).max(0) as usize;
                if delta > 0 {
                    first = first.min(all.len().saturating_sub(visible).max(row));
                }
                let last = (first + visible + 1).min(all.len());
                prop_assert!(v.lines_exact);
                prop_assert_eq!(&v.rows, &all[first..last]);
            }
        }
    }

    fn words() -> impl Strategy<Value = Vec<u8>> {
        let word = prop_oneof![
            Just("a"),
            Just("word"),
            Just("longer_words"),
            Just("世界"),
            Just("\t"),
            Just("  "),
            Just("\u{fffd}"),
            Just("é")
        ];
        let line = prop::collection::vec(word, 0..400).prop_map(|w| w.join(" ").into_bytes());
        // Longer than WRAP_BREAK, so cut where text is wrapped.
        let long = (1500..4000usize, any::<bool>()).prop_map(|(n, spaces)| {
            if spaces {
                "word ".repeat(n)
            } else {
                "é世x".repeat(n)
            }
        });
        // Rows of marks without width are longer than rows that do not wrap can be.
        let marks = (0..3usize, 300..3000usize)
            .prop_map(|(before, n)| ["a".repeat(before), "\u{301}".repeat(n)].concat());
        let line = prop_oneof![
            6 => line,
            2 => prop::collection::vec(any::<u8>(), 0..60),
            1 => long.prop_map(String::into_bytes),
            1 => marks.prop_map(String::into_bytes),
        ];
        prop::collection::vec(line, 0..30).prop_map(|l| l.join(&b'\n'))
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(256))]
        /// With soft wrap, every screen is the rows of the whole file, wrapped, from any
        /// place and after any move: wrapping depends only on the bytes near the screen.
        // covers: FR-VIEW-6, FR-VIEW-2
        #[test]
        fn every_wrapped_viewport_matches_the_reference(
            bytes in prop_oneof![words(), file()],
            width in 1..60usize,
            moves in prop::collection::vec((0.0..=1.0f64, -60..60i64, 1..30usize), 1..20),
        ) {
            let io = IoCtx::for_background_thread();
            let all = reference_wrapped(&bytes, Some(width));
            let mut view = file_view(Arc::new(SimFile::new(&bytes).with_short_reads(97)));
            for (at, delta, visible) in moves {
                let anchor = (at * bytes.len() as f64) as u64;
                let request = Request { wrap: Some(width), ..request(anchor, delta, visible) };
                let mut v = view.viewport(&io, &request).unwrap();
                for row in &mut v.rows {
                    row.caret = None;
                    row.brackets.clear();
                    row.word_occurrences.clear();
                }
                let row = all.iter().rposition(|r| r.offset <= anchor).unwrap();
                let mut first = (row as i64 + delta).max(0) as usize;
                if delta > 0 {
                    first = first.min(all.len().saturating_sub(visible).max(row));
                }
                let last = (first + visible + 1).min(all.len());
                prop_assert_eq!(&v.rows, &all[first..last]);
            }
        }
    }

    /// Up and down go by the rows on the screen, and Home and End by their ends.
    // covers: FR-VIEW-6, FR-EDIT-1
    #[test]
    fn the_caret_moves_through_wrapped_rows() {
        let io = IoCtx::for_background_thread();
        let text = b"one two three four five six\nseven";
        let mut view = file_view(Arc::new(SimFile::new(text)));
        let request = Request {
            wrap: Some(10),
            ..request(0, 0, 10)
        };
        let shown = view.viewport(&io, &request).unwrap();
        let rows: Vec<_> = shown.rows.iter().map(|r| r.text.as_str()).collect();
        // "three four" fills the row, and the space after it hangs.
        assert_eq!(rows, ["one two ", "three four ", "five six", "seven"]);
        let lines: Vec<_> = shown.rows.iter().map(|r| r.line).collect();
        assert_eq!(lines, [Some(1), None, None, Some(2)]);
        let go = |motion| Action::Move {
            motion,
            extend: false,
        };
        view.act(&io, go(Motion::Right)).unwrap();
        view.act(&io, go(Motion::Rows(1))).unwrap();
        assert_eq!(view.selection.head, 9, "t|hree");
        view.act(&io, go(Motion::Rows(1))).unwrap();
        assert_eq!(view.selection.head, 20, "f|ive");
        view.act(&io, go(Motion::Rows(1))).unwrap();
        assert_eq!(view.selection.head, 29, "s|even");
        view.act(&io, go(Motion::Rows(-2))).unwrap();
        view.act(&io, go(Motion::RowStart)).unwrap();
        assert_eq!(view.selection.head, 8, "|three");
        view.act(&io, go(Motion::RowEnd)).unwrap();
        assert_eq!(
            view.selection.head, 18,
            "before the space, where the next row starts"
        );

        // Without wrapping, the same moves go by lines.
        let request = Request {
            wrap: None,
            ..request
        };
        assert_eq!(view.viewport(&io, &request).unwrap().rows.len(), 2);
        view.act(&io, go(Motion::Rows(1))).unwrap();
        assert_eq!(view.selection.head, 33);
    }

    fn file_view(file: Arc<SimFile>) -> FileView {
        FileView::new(file, CacheBudget::new(64 << 20))
    }

    fn scanned(bytes: &[u8]) -> FileView {
        let io = IoCtx::for_background_thread();
        let view = file_view(Arc::new(SimFile::new(bytes).with_short_reads(100_003)));
        while view.scan().step(&io).unwrap() {}
        view
    }

    /// Joins neighbours of the same class, because rows cut tokens.
    fn joined(tokens: impl Iterator<Item = (Class, String)>) -> Vec<(Class, String)> {
        let mut joined: Vec<(Class, String)> = Vec::new();
        for (class, text) in tokens {
            match joined.last_mut() {
                Some(last) if last.0 == class => last.1 += &text,
                _ => joined.push((class, text)),
            }
        }
        joined
    }

    /// `bytes` as a file called `name`, and the tokens of all of it.
    fn source(name: &str, bytes: &[u8]) -> (FileView, Vec<(Range<usize>, Class)>) {
        let io = IoCtx::for_background_thread();
        let mut view = file_view(Arc::new(SimFile::new(bytes).with_short_reads(100_003)));
        view.detect_language(&io, Path::new(name)).unwrap();
        let language = view.syntax.as_ref().unwrap().language();
        let tokens = language.tokens(language.start(), bytes);
        (
            view,
            tokens.into_iter().map(|t| (t.range, t.class)).collect(),
        )
    }

    /// Two and a half checkpoint blocks in which few lines start outside a token.
    fn sources() -> [(&'static str, Vec<u8>); 4] {
        let python = "x = '''one\n# two \"\nthree''' + f(1) # it's\ndef f(): pass\n";
        let csv = "1,\"a, b\n c, \"\"d\"\"\n\",2\n";
        let json = "{\"key\": \"a, b: \\\" c\", \"n\": [1, true]}";
        let repeat = |text: &str| text.repeat((5 << 19) / text.len()).into_bytes();
        [
            ("a.py", repeat(python)),
            ("a.csv", repeat(csv)),
            ("a.jsonl", repeat(&format!("{json}\n"))),
            ("one-line.json", repeat(json)),
        ]
    }

    /// Where to look: both ends, around checkpoints, and back again.
    const PLACES: [u64; 9] = [
        0,
        70_000,
        (1 << 20) - 900,
        1 << 20,
        (1 << 20) + 5_000,
        (1 << 20) - 100_000,
        (5 << 19) - 3_000,
        2 << 20,
        300_000,
    ];

    // covers: FR-SYN-1, FR-SYN-2
    #[test]
    fn colours_are_those_of_lexing_from_the_start() {
        let io = IoCtx::for_background_thread();
        for (name, bytes) in sources() {
            let (mut view, all) = source(name, &bytes);
            while view.scan().step(&io).unwrap() {}
            let size = bytes.len() as u64;
            let starts = row_starts(&bytes, size, 0, size);
            for at in PLACES {
                let v = view.viewport(&io, &request(at, 0, 40)).unwrap();
                assert!(v.tokens_exact && v.language.is_some());
                let end = v.rows.last().map_or(0, |r| r.offset);
                let next = starts.partition_point(|s| *s <= end);
                let end = starts.get(next).map_or(bytes.len(), |n| *n as usize);
                let start = v.start as usize;
                let cut = |t: &Range<usize>| t.start.max(start)..t.end.min(end);
                let text = |t| String::from_utf8_lossy(&bytes[t]).replace('\n', "");
                let expected = all.iter().map(|(t, class)| (cut(t), *class));
                let expected = expected.filter(|(t, _)| t.start < t.end);
                let expected = joined(expected.map(|(t, class)| (class, text(t))));
                let shown = v.rows.iter().flat_map(|row| {
                    let text = |t: &Range<usize>| row.text[t.clone()].to_owned();
                    row.tokens.iter().map(move |(t, class)| (*class, text(t)))
                });
                let shown = joined(shown);
                let same = shown.iter().zip(&expected).take_while(|(a, b)| a == b);
                let same = same.count();
                assert!(
                    same == shown.len() && same == expected.len() && same > 0,
                    "{name} at {at}: {:?} instead of {:?}",
                    shown.get(same),
                    expected.get(same)
                );
            }
        }
    }

    // covers: FR-SYN-2
    #[test]
    fn colours_are_a_guess_until_the_scan_arrives() {
        let io = IoCtx::for_background_thread();
        for (name, bytes) in sources() {
            let (mut view, _) = source(name, &bytes);
            let far = 2_500_000;
            let request = request(far, 0, 40);
            let before = view.viewport(&io, &request).unwrap();
            // Every line of JSON starts anew.
            assert_eq!(before.tokens_exact, name == "a.jsonl", "{name}");
            assert!(
                view.viewport(&io, &super::tests::request(500_000, 0, 9))
                    .unwrap()
                    .tokens_exact
            );
            let mut scan = view.scan();
            while view.index().scanned() < far {
                scan.step(&io).unwrap();
            }
            assert!(view.viewport(&io, &request).unwrap().tokens_exact, "{name}");
        }
    }

    // covers: FR-SYN-2, FR-VIEW-2
    #[test]
    fn colours_cost_bounded_reads_and_memory() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::repeating(b"1,\"a\",2\n", 1 << 40));
        let mut view = file_view(file.clone());
        view.detect_language(&io, Path::new("a.csv")).unwrap();
        for at in [1 << 39, 1 << 38, 0] {
            view.viewport(&io, &request(at, 0, 60)).unwrap();
        }
        assert!(file.bytes_read() < 4 << 20, "{}", file.bytes_read());
    }

    // covers: FR-VIEW-7, FR-OPEN-1
    #[test]
    fn goes_to_lines_columns_and_bytes() {
        let io = IoCtx::for_background_thread();
        let mut bytes = Vec::new();
        let mut starts = vec![0];
        while bytes.len() < 5 << 19 {
            bytes.extend("x".repeat(starts.len() % 90).into_bytes());
            bytes.extend([0xd1, 0x8f, 0xff, b'e', b'n', b'd', b'\n']); // я, invalid, end
            starts.push(bytes.len() as u64);
        }
        let mut view = scanned(&bytes);
        let lines = starts.len() as u64;
        for line in [1, 2, 89, lines / 2, lines - 1, lines] {
            let column = None;
            let request = go_to(Position::Line { line, column }, 30);
            let v = view.viewport(&io, &request).unwrap();
            let start = starts[line as usize - 1];
            assert_eq!(v.mark, Some(start..start), "line {line}");
            let marked: Vec<_> = v.rows.iter().filter(|r| r.mark.is_some()).collect();
            assert_eq!(marked.len(), 1, "line {line}");
            assert_eq!((marked[0].offset, marked[0].line), (start, Some(line)));
            assert!(v.start <= start && start < v.end);
        }
        // Line 4 is "xxxxя..."; the mark covers the whole character.
        let marked = |view: &mut FileView, position| {
            let v = view.viewport(&io, &go_to(position, 30)).unwrap();
            let row = v.rows.iter().find(|r| r.mark.is_some()).unwrap();
            (row.line, row.text[row.mark.clone().unwrap()].to_owned())
        };
        let at = |line, column| Position::Line {
            line,
            column: Some(column),
        };
        assert_eq!(marked(&mut view, at(4, 5)), (Some(4), "я".to_owned()));
        assert_eq!(marked(&mut view, at(4, 4)), (Some(4), "x".to_owned()));
        assert_eq!(marked(&mut view, at(4, 999)), (Some(4), String::new()));
        let byte = Position::Byte(starts[3] + 5);
        assert_eq!(marked(&mut view, byte), (Some(4), "я".to_owned()));
        // After the end: the last, empty line.
        let last = (Some(lines), String::new());
        assert_eq!(marked(&mut view, Position::Byte(u64::MAX)), last);
        let after = Position::Line {
            line: lines + 1,
            column: None,
        };
        assert_eq!(marked(&mut view, after), last);
    }

    // covers: FR-FIND-1
    #[test]
    fn highlights_matches_also_across_row_breaks() {
        let io = IoCtx::for_background_thread();
        // The row breaks at 512, in the middle of a match.
        let bytes = [vec![b'.'; 509], b"NEEDLE".to_vec(), vec![b'.'; 300]].concat();
        let mut view = scanned(&bytes);
        let needle = Arc::new(Needle::new("needle", true, Charset::Utf8).unwrap());
        for first in [0, 512] {
            let mut request = request(first, 0, 10);
            request.needle = Some(needle.clone());
            request.mark = Some(509..515);
            let v = view.viewport(&io, &request).unwrap();
            let tail = v.rows.iter().find(|r| r.offset == 512).unwrap();
            assert_eq!(tail.matches, [0..3]);
            assert_eq!(tail.mark, Some(0..3));
            if first == 0 {
                assert_eq!(v.rows[0].matches, [509..512]);
                assert_eq!(v.rows[0].mark, Some(509..512));
            }
        }
    }

    const TB: u64 = 1 << 40;

    // covers: FR-VIEW-1
    #[test]
    fn any_screen_of_a_1_tb_file_reads_little() {
        let io = IoCtx::for_background_thread();
        for anchor in [0, TB / 2, TB] {
            let file = Arc::new(SimFile::repeating(b"2026-01-01 INFO request served\n", TB));
            let mut view = file_view(file.clone());
            let v = view.viewport(&io, &request(anchor, 0, 50)).unwrap();
            assert!(!v.rows.is_empty());
            assert_eq!(v.lines_exact, anchor == 0, "at {anchor}");
            assert!(file.bytes_read() <= 1 << 20, "read {}", file.bytes_read());
        }
    }

    #[test]
    fn line_numbers_become_exact_when_the_scan_arrives() {
        let io = IoCtx::for_background_thread();
        let size = 64 << 20;
        let mut view = file_view(Arc::new(SimFile::repeating(b"abc\n", size)));
        let middle = request(size / 2, 0, 10);
        assert!(!view.viewport(&io, &middle).unwrap().lines_exact);
        let mut scan = view.scan();
        while scan.step(&io).unwrap() {}
        let v = view.viewport(&io, &middle).unwrap();
        assert!(v.lines_exact);
        assert_eq!(v.rows[0].line, Some(size / 2 / 4 + 1));
        assert_eq!(view.index().line_count(), Count::Exact(size / 4 + 1));
    }

    #[test]
    fn a_truncated_file_is_an_error_not_a_panic() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::repeating(b"abc\n", 1 << 20));
        let mut view = file_view(file.clone());
        file.truncate(100);
        let err = view.viewport(&io, &request(1 << 19, 0, 10)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    /// Moves on by `tick` each time it is read, so that each run of a lexer seems to take
    /// `tick`, however many bytes it lexes. No wall-clock time is involved.
    #[derive(Debug)]
    struct Ticking {
        now: AtomicU64,
        tick: Duration,
    }

    impl Ticking {
        fn budget(tick: Duration) -> (Arc<Self>, LexerBudget) {
            let now = AtomicU64::new(0);
            let clock = Arc::new(Self { now, tick });
            let budget = LexerBudget {
                clock: clock.clone(),
                ..LexerBudget::default()
            };
            (clock, budget)
        }

        /// How often it was read, which is twice for each run of a lexer.
        fn reads(&self) -> u64 {
            let now = self.now.load(Relaxed);
            now / self.tick.as_nanos() as u64
        }
    }

    impl crate::Clock for Ticking {
        fn now(&self) -> Duration {
            let tick = self.tick.as_nanos() as u64;
            Duration::from_nanos(self.now.fetch_add(tick, Relaxed))
        }
    }

    /// A `.py` file whose lexer seems to take `tick` for each run.
    fn timed_python(bytes: &[u8], tick: Duration) -> (FileView, Arc<Ticking>) {
        let io = IoCtx::for_background_thread();
        let mut view = file_view(Arc::new(SimFile::new(bytes).with_short_reads(100_003)));
        let (clock, budget) = Ticking::budget(tick);
        view.set_lexer_budget(budget);
        view.detect_language(&io, Path::new("slow.py")).unwrap();
        (view, clock)
    }

    fn texts(v: &Viewport) -> Vec<(u64, String)> {
        v.rows.iter().map(|r| (r.offset, r.text.clone())).collect()
    }

    // covers: NFR-SEC-2, FR-SYN-1, FR-EDIT-1, FR-FIND-1
    #[test]
    fn a_lexer_over_its_budget_is_off_for_the_rest_of_the_file() {
        let io = IoCtx::for_background_thread();
        let bytes = "x = 'one'  # two\n".repeat(50_000).into_bytes();
        let plain = reference(&bytes);
        let (mut view, clock) = timed_python(&bytes, Duration::from_secs(1));
        let v = view.viewport(&io, &request(0, 0, 20)).unwrap();
        // The first run of the lexer takes longer than the budget of a screen.
        assert_eq!(clock.reads(), 2);
        assert_eq!(v.lexer_too_slow, Some(Language::Python));
        assert_eq!(v.language, None);
        assert!(v.rows.iter().all(|r| r.tokens.is_empty()));
        let mut rows = v.rows.clone();
        rows[0].caret = None;
        for row in &mut rows {
            row.brackets.clear();
            row.word_occurrences.clear();
        }
        assert_eq!(rows, plain[..21]);

        // Nothing runs the lexer again: not scrolling, editing, finding, a new name
        // (Save As) or the scan.
        let mut needle = request(400_000, 3, 20);
        needle.needle = Some(Arc::new(Needle::new("one", true, Charset::Utf8).unwrap()));
        let v = view.viewport(&io, &needle).unwrap();
        assert_eq!(
            texts(&v),
            texts(&view.viewport(&io, &request(400_000, 3, 20)).unwrap())
        );
        assert!(
            v.rows.iter().all(|r| r.matches == [5..8]),
            "{:?}",
            v.rows[0]
        );
        // The start of a line.
        view.viewport(&io, &go_to(Position::Byte(299_999), 20))
            .unwrap();
        view.act(&io, Action::Type("'''".to_owned())).unwrap();
        view.detect_language(&io, Path::new("other.py")).unwrap();
        while view.scan().step(&io).unwrap() {}
        let v = view.viewport(&io, &request(300_000, 0, 20)).unwrap();
        assert_eq!(clock.reads(), 2);
        assert_eq!(
            (v.lexer_too_slow, v.language),
            (Some(Language::Python), None)
        );
        assert!(v.tokens_exact && v.rows.iter().all(|r| r.tokens.is_empty()));
        assert!(v.rows.iter().any(|r| r.text.contains("'''x = 'one'")));
        assert!(v.modified && v.can_undo);
    }

    // covers: NFR-SEC-2
    #[test]
    fn a_lexer_over_its_budget_in_the_scan_is_off_too() {
        let io = IoCtx::for_background_thread();
        let bytes = "def f(x): return '''x'''\n".repeat(200_000).into_bytes();
        let (mut view, slow) = timed_python(&bytes, Duration::from_secs(1));
        let mut scan = view.scan();
        // The screens are fast, and the scan is not.
        let (fast, budget) = Ticking::budget(Duration::from_nanos(1));
        view.set_lexer_budget(budget);
        let v = view.viewport(&io, &request(0, 0, 20)).unwrap();
        assert!(v.rows.iter().any(|r| !r.tokens.is_empty()));
        assert_eq!(v.lexer_too_slow, None);

        assert!(scan.step(&io).unwrap());
        let lexed = slow.reads();
        assert!(lexed > 0);
        // The scan goes on counting lines, without the lexer.
        while scan.step(&io).unwrap() {}
        assert_eq!(slow.reads(), lexed);
        assert_eq!(view.index().line_count(), Count::Exact(200_001));
        let screens = fast.reads();
        let v = view.viewport(&io, &request(1 << 20, 0, 20)).unwrap();
        assert_eq!(fast.reads(), screens, "the screen did not lex");
        assert_eq!(
            (v.lexer_too_slow, v.language),
            (Some(Language::Python), None)
        );
        assert!(v.rows.iter().all(|r| r.tokens.is_empty()));
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(64))]
        /// Even if each run of the lexer took as long as the slowest lexer takes on the
        /// largest piece that a screen lexes at once (64 KiB at 35 ns a byte, a debug
        /// build), a screen stays within the budget: it runs the lexer few enough times.
        // covers: NFR-SEC-2, FR-SYN-2
        #[test]
        fn a_linear_lexer_keeps_to_its_budget(
            source in 0..4usize,
            moves in prop::collection::vec((0.0..=1.0f64, any::<bool>(), 0..4usize), 1..12),
            scanned in 0..4u64,
        ) {
            let io = IoCtx::for_background_thread();
            let (name, bytes) = sources()[source].clone();
            let mut view = file_view(Arc::new(SimFile::new(&bytes).with_short_reads(100_003)));
            let (clock, budget) = Ticking::budget(Duration::from_micros(2_300));
            view.set_lexer_budget(budget);
            view.detect_language(&io, Path::new(name)).unwrap();
            let mut scan = view.scan();
            while view.index().scanned() < scanned << 20 && scan.step(&io).unwrap() {}
            for (at, edit, typed) in moves {
                let at = (at * view.size() as f64) as u64;
                if edit {
                    view.viewport(&io, &go_to(Position::Byte(at), 40)).unwrap();
                    let text = ["'''", "\"", "\n", "# x"][typed];
                    view.act(&io, Action::Type(text.to_owned())).unwrap();
                }
                let v = view.viewport(&io, &request(at, 0, 40)).unwrap();
                prop_assert_eq!(v.lexer_too_slow, None);
                prop_assert!(v.language.is_some());
            }
            prop_assert!(clock.reads() > 0);
        }
    }

    // covers: FR-VIEW-9
    #[test]
    fn highlights_matching_brackets_and_word_occurrences_near_screen() {
        let io = IoCtx::for_background_thread();
        let src = b"foo(bar, [foo])\nbar + foo_2 + foo\n";
        let mut view = file_view(Arc::new(SimFile::new(src)));
        // Caret at '(' (offset 3): matches ')' at offset 14.
        view.select(3, false);
        let vp = view.viewport(&io, &request(0, 0, 10)).unwrap();
        assert_eq!(vp.rows[0].brackets, vec![3..4, 14..15]);

        // Caret inside "foo" (offset 1): highlights other whole-word "foo" occurrences
        // (offset 10 on row 0, and offset 30 -> col 14 on row 1), not "foo_2".
        view.select(1, false);
        let vp = view.viewport(&io, &request(0, 0, 10)).unwrap();
        assert_eq!(vp.rows[0].word_occurrences, vec![10..13]);
        assert_eq!(vp.rows[1].word_occurrences, vec![14..17]);
    }

    // covers: FR-VIEW-10
    #[test]
    fn show_whitespace_marks_spaces_tabs_and_line_endings() {
        let io = IoCtx::for_background_thread();
        let src = b"a b\tc\r\nd\ne\rf";
        let mut view = file_view(Arc::new(SimFile::new(src)));
        let req = Request {
            show_whitespace: true,
            ..request(0, 0, 10)
        };
        let vp = view.viewport(&io, &req).unwrap();
        assert_eq!(vp.rows[0].text, "a·b→c\u{240d}\u{240a}");
        assert!(!vp.rows[0].whitespace.is_empty());
        assert_eq!(vp.rows[1].text, "d\u{240a}");
        assert_eq!(vp.rows[2].text, "e\u{240d}f");
        // Document bytes are untouched.
        assert_eq!(view.doc.read(&io, 0..view.size()).unwrap(), src);
    }
}

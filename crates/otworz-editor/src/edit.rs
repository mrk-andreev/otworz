//! What the user can do to a document: move the caret, select, change text, undo.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io;
use std::ops::Range;

use std::sync::Arc;

use otworz_search::{MAX_EXPANSION, MAX_NEEDLE, Replaced, Replacement, Scratch};
use otworz_storage::IoCtx;
use otworz_syntax::CommentSyntax;
use otworz_text::charset::Charset;
use otworz_text::display::RowText;
use otworz_text::document::{Document, Version};
use unicode_segmentation::UnicodeSegmentation;

use crate::convert::{Conversion, Converted};
use crate::undo_spill::SpillLog;
use crate::view::FileView;

/// Larger selections are not copied (FR-EDIT-4).
pub const MAX_COPY: u64 = 64 << 20;
/// Each step keeps a few tree nodes, some kilobytes, so this is tens of megabytes.
const MAX_HISTORY: usize = 5000;
/// Bytes to look at for the character next to the caret. Longer ones are cut.
const CHAR_REACH: u64 = 256;
/// Bytes that one move by a word can cross.
const WORD_REACH: u64 = 4096;
/// Bounded reach for finding the start or end of a single line (FR-EDIT-7, FR-EDIT-11).
const LINE_REACH: u64 = 64 << 10;
/// Maximum leading indentation bytes copied by Enter (FR-EDIT-7).
const MAX_INDENT: usize = 1024;
/// Maximum bytes modified by one line operation (FR-EDIT-8, FR-EDIT-9, ADR-0034).
const MAX_LINE_OP: u64 = 4 << 20;
/// Default cap on simultaneous cursors (FR-EDIT-3).
pub const DEFAULT_MAX_CURSORS: usize = 10_000;
/// Maximum bytes scanned for occurrence-based multi-cursor selection (FR-EDIT-3).
const OCCURRENCE_SCAN_LIMIT: u64 = 16 << 20;

/// What a mouse drag extends the selection by (FR-EDIT-11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    Char,
    Word,
    Line,
}

/// Text returned by Copy, Cut or ReadSelection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copied {
    pub text: String,
    /// True when Copy or Cut ran with nothing selected and took the whole line (FR-EDIT-10).
    pub whole_line: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    /// By this many rows, down if positive.
    Rows(i64),
    RowStart,
    RowEnd,
    DocumentStart,
    DocumentEnd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Move {
        motion: Motion,
        extend: bool,
    },
    /// Puts the caret where the user clicked: in the row that starts at `row`, at this
    /// position of its visible text.
    Click {
        row: u64,
        text: usize,
        extend: bool,
    },
    /// Extends the selection while dragging, by character, word or line (FR-EDIT-11).
    Drag {
        row: u64,
        text: usize,
        mode: SelectMode,
    },
    /// Selects the word around the caret.
    SelectWord,
    /// Selects the line around the caret (FR-EDIT-11).
    SelectLine,
    SelectAll,
    /// Adds a cursor one row above the topmost cursor (FR-EDIT-3).
    AddCursorAbove,
    /// Adds a cursor one row below the bottommost cursor (FR-EDIT-3).
    AddCursorBelow,
    /// Selects the word at the caret, or adds the next occurrence as a new cursor (FR-EDIT-3).
    AddNextOccurrence,
    /// Selects all occurrences of the current selection or word up to `max_cursors` (FR-EDIT-3).
    SelectAllOccurrences,
    /// Collapses back to a single primary cursor (FR-EDIT-3).
    ClearExtraCursors,
    /// Configures the cursor cap (FR-EDIT-3).
    SetMaxCursors(usize),
    /// Typed text. Runs of it are undone together.
    Type(String),
    Newline,
    /// Tab: types a tab or spaces, or indents each selected line (FR-EDIT-8).
    Indent {
        tab_width: u8,
        spaces: bool,
    },
    /// Shift+Tab: outdents the caret's line or each selected line (FR-EDIT-8).
    Outdent {
        tab_width: u8,
    },
    /// Duplicates the caret's line or the selected lines (FR-EDIT-9).
    DuplicateLines,
    /// Deletes the caret's line or the selected lines (FR-EDIT-9).
    DeleteLines,
    /// Moves the caret's line or the selected lines up one line (FR-EDIT-9).
    MoveLinesUp,
    /// Moves the caret's line or the selected lines down one line (FR-EDIT-9).
    MoveLinesDown,
    /// Toggles a line comment on the caret's line or the selected lines (FR-EDIT-9).
    ToggleComment,
    Paste(String),
    /// Pastes a whole line copied with nothing selected above the caret's line (FR-EDIT-10).
    PasteLine(String),
    /// Deletes the selection, or else what the motion crosses.
    Delete(Motion),
    Copy,
    /// The selection as the text to find: nothing if it is empty, longer than a search
    /// text can be, or more than one line, which the find bar cannot hold.
    ReadSelection,
    Cut,
    /// Replaces the match at `found`, if it is still there (FR-FIND-4). The caret goes
    /// after what replaces it.
    Replace {
        replacement: Arc<Replacement>,
        found: Range<u64>,
    },
    Undo,
    Redo,
    /// Reads the same bytes in another way. What is typed from now on is written so.
    SetCharset(Charset),
    /// Overrides the detected syntax language, or `None` for plain text (FR-SYN-3).
    SetLanguage(Option<otworz_syntax::Language>),
}

impl Action {
    /// Whether it can change the document.
    #[must_use]
    pub fn edits(&self) -> bool {
        !matches!(
            self,
            Self::Move { .. }
                | Self::Click { .. }
                | Self::Drag { .. }
                | Self::SelectWord
                | Self::SelectLine
                | Self::SelectAll
                | Self::AddCursorAbove
                | Self::AddCursorBelow
                | Self::AddNextOccurrence
                | Self::SelectAllOccurrences
                | Self::ClearExtraCursors
                | Self::SetMaxCursors(_)
                | Self::Copy
                | Self::ReadSelection
                | Self::SetCharset(_)
                | Self::SetLanguage(_)
        )
    }
}

/// The text between two positions. They are equal if there is only a caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: u64,
    /// Where the caret is.
    pub head: u64,
}

impl Selection {
    fn caret(at: u64) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    #[must_use]
    pub fn range(&self) -> Range<u64> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Typing { after_space: bool },
    Deleting,
    Other,
}

/// `old` bytes at `at` were replaced by `new` bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Change {
    pub(crate) at: u64,
    pub(crate) old: u64,
    pub(crate) new: u64,
}

#[derive(Debug)]
pub(crate) struct Step {
    pub(crate) kind: Kind,
    pub(crate) changes: Vec<Change>,
    pub(crate) before: (Version, Selection),
    pub(crate) after: (Version, Selection),
    pub(crate) before_extra: Vec<Selection>,
    pub(crate) after_extra: Vec<Selection>,
    /// Charset change paired with a `ToUtf8` conversion, restored on Undo/Redo (FR-ENC-8).
    pub(crate) charset: Option<(Charset, Charset)>,
}

#[derive(Debug)]
pub struct History {
    steps: VecDeque<Step>,
    /// Steps before this index are done, the others are undone.
    done: usize,
    /// The next change starts a new step, because the caret has moved.
    closed: bool,
    saved: Version,
    /// In-memory step limit; older steps spill to disk (FR-EDIT-2).
    max_in_memory: usize,
    spill: SpillLog,
}

impl History {
    pub fn new(doc: &Document) -> Self {
        Self {
            steps: VecDeque::new(),
            done: 0,
            closed: true,
            saved: doc.version(),
            max_in_memory: MAX_HISTORY,
            spill: SpillLog::default(),
        }
    }

    pub fn is_modified(&self, doc: &Document) -> bool {
        !self.saved.is_same(&doc.version())
    }

    /// There is a step to undo, and one to redo.
    pub fn can_undo_redo(&self) -> (bool, bool) {
        (
            self.done > 0 || !self.spill.is_empty(),
            self.done < self.steps.len(),
        )
    }

    /// Also if all of them are undone.
    pub fn has_edits(&self) -> bool {
        !self.steps.is_empty() || !self.spill.is_empty()
    }

    pub fn saved(&mut self, version: Version) {
        self.saved = version;
        self.closed = true;
    }

    /// Adding or undoing a step was interrupted.
    pub fn recover(&mut self) {
        self.done = self.done.min(self.steps.len());
        self.closed = true;
    }

    fn push(&mut self, io: &IoCtx, step: Step) {
        self.steps.truncate(self.done);
        let last = self.steps.back_mut().filter(|_| !self.closed);
        match last {
            Some(last) if joins(last, &step) => {
                last.kind = step.kind;
                last.changes.extend(step.changes);
                last.after = step.after;
                last.after_extra = step.after_extra;
            }
            _ => {
                if self.steps.len() >= self.max_in_memory
                    && let Some(oldest) = self.steps.pop_front()
                {
                    let _ = self.spill.push(io, &oldest);
                }
                self.steps.push_back(step);
            }
        }
        self.done = self.steps.len();
        self.closed = false;
    }

    /// Loads one spilled step back into memory when undoing past the oldest in-memory step.
    fn load_spilled_for_undo(&mut self, io: &IoCtx, doc: &Document) {
        if self.done == 0
            && let Ok(Some(step)) = self.spill.pop(io, doc)
        {
            self.steps.push_front(step);
            self.done = 1;
        }
    }
}

/// Typing is undone word by word, deleting character by character all at once.
fn joins(last: &Step, next: &Step) -> bool {
    /// Keeps a step, and its undo, bounded.
    const MAX_CHANGES: usize = 1000;
    last.changes.len() < MAX_CHANGES
        && match (last.kind, next.kind) {
            (Kind::Typing { after_space: last }, Kind::Typing { after_space: next }) => {
                !last || next
            }
            (Kind::Deleting, Kind::Deleting) => true,
            _ => false,
        }
}

impl FileView {
    /// Does what the user asks for. Returns the text to put on the clipboard, if any.
    /// On an error nothing has changed.
    pub fn act(&mut self, io: &IoCtx, action: Action) -> io::Result<Option<Copied>> {
        let Selection { head, .. } = self.selection;
        if !matches!(
            action,
            Action::Move {
                motion: Motion::Rows(_),
                ..
            }
        ) {
            self.goal = None;
        }
        if !matches!(action, Action::Drag { .. }) {
            self.select_origin = None;
        }
        match action {
            Action::Move { motion, extend } => {
                if self.extra_selections.is_empty() {
                    let selected = self.selection.range();
                    let to = match motion {
                        // Without Shift, the arrows first collapse the selection.
                        Motion::Left if !extend && !selected.is_empty() => selected.start,
                        Motion::Right if !extend && !selected.is_empty() => selected.end,
                        _ => self.target(io, head, motion)?,
                    };
                    self.select(to, extend);
                } else {
                    self.move_all(io, motion, extend)?;
                }
            }
            Action::Click { row, text, extend } => {
                self.extra_selections.clear();
                let at = self.position_in_row(io, row, text)?;
                self.select(at, extend);
            }
            Action::Drag { row, text, mode } => {
                self.extra_selections.clear();
                let at = self.position_in_row(io, row, text)?;
                match mode {
                    SelectMode::Char => self.select(at, true),
                    SelectMode::Word | SelectMode::Line => {
                        let unit = if mode == SelectMode::Word {
                            self.word_around(io, at)?
                        } else {
                            self.line_around(io, at)?
                        };
                        let origin = match &self.select_origin {
                            Some((origin, m)) if *m == mode => origin.clone(),
                            _ => self.selection.range(),
                        };
                        if unit.start < origin.start {
                            self.selection = Selection {
                                anchor: origin.end,
                                head: unit.start,
                            };
                        } else {
                            self.selection = Selection {
                                anchor: origin.start,
                                head: unit.end,
                            };
                        }
                        self.history.closed = true;
                    }
                }
            }
            Action::SelectWord => {
                self.extra_selections.clear();
                let word = self.word_around(io, head)?;
                self.select(word.start, false);
                self.select(word.end, true);
                self.select_origin = Some((word, SelectMode::Word));
            }
            Action::SelectLine => {
                self.extra_selections.clear();
                let line = self.line_around(io, head)?;
                self.select(line.start, false);
                self.select(line.end, true);
                self.select_origin = Some((line, SelectMode::Line));
            }
            Action::SelectAll => {
                self.extra_selections.clear();
                self.select(0, false);
                self.select(self.size(), true);
            }
            Action::AddCursorAbove => self.add_cursor_vertical(io, -1)?,
            Action::AddCursorBelow => self.add_cursor_vertical(io, 1)?,
            Action::AddNextOccurrence => self.add_next_occurrence(io)?,
            Action::SelectAllOccurrences => self.select_all_occurrences(io)?,
            Action::ClearExtraCursors => {
                self.extra_selections.clear();
                self.history.closed = true;
            }
            Action::SetMaxCursors(max) => {
                self.max_cursors = max.max(1);
                if self.extra_selections.len() >= self.max_cursors {
                    self.extra_selections.truncate(self.max_cursors - 1);
                }
            }
            Action::Type(text) => {
                let kind = Kind::Typing {
                    after_space: text.ends_with(char::is_whitespace),
                };
                let encoded = self.encode(&text)?.into_owned();
                if self.extra_selections.is_empty() {
                    self.change(io, self.selection.range(), &encoded, kind)?;
                } else {
                    self.multi_edit(io, kind, |_view, _io, sel, _, _| {
                        Ok((sel.range(), encoded.clone()))
                    })?;
                }
            }
            Action::Newline => {
                let ending = self.line_ending(io)?;
                if self.extra_selections.is_empty() {
                    let range = self.selection.range();
                    let indent = self.line_indent_up_to(io, range.start)?;
                    let mut bytes = Vec::with_capacity(ending.len() + indent.len());
                    bytes.extend_from_slice(ending);
                    bytes.extend_from_slice(&indent);
                    self.change(io, range, &bytes, Kind::Other)?;
                } else {
                    let ending = ending.to_vec();
                    self.multi_edit(io, Kind::Other, |view, io, sel, _, _| {
                        let range = sel.range();
                        let indent = view.line_indent_up_to(io, range.start)?;
                        let mut bytes = Vec::with_capacity(ending.len() + indent.len());
                        bytes.extend_from_slice(&ending);
                        bytes.extend_from_slice(&indent);
                        Ok((range, bytes))
                    })?;
                }
            }
            Action::Indent { tab_width, spaces } => {
                self.extra_selections.clear();
                self.indent(io, tab_width.max(1), spaces)?;
            }
            Action::Outdent { tab_width } => {
                self.extra_selections.clear();
                self.outdent(io, tab_width.max(1))?;
            }
            Action::DuplicateLines => {
                self.extra_selections.clear();
                self.duplicate_lines(io)?;
            }
            Action::DeleteLines => {
                self.extra_selections.clear();
                self.delete_lines(io)?;
            }
            Action::MoveLinesUp => {
                self.extra_selections.clear();
                self.move_lines_up(io)?;
            }
            Action::MoveLinesDown => {
                self.extra_selections.clear();
                self.move_lines_down(io)?;
            }
            Action::ToggleComment => {
                self.extra_selections.clear();
                self.toggle_comment(io)?;
            }
            Action::Paste(text) => {
                if self.extra_selections.is_empty() {
                    self.change(
                        io,
                        self.selection.range(),
                        &self.encode(&text)?,
                        Kind::Other,
                    )?;
                } else {
                    let lines: Vec<&str> = text.split('\n').collect();
                    let count = 1 + self.extra_selections.len();
                    let per_cursor = lines.len() == count;
                    let full = self.encode(&text)?.into_owned();
                    let encoded_lines: Vec<Vec<u8>> = if per_cursor {
                        let mut out = Vec::with_capacity(lines.len());
                        for l in lines {
                            out.push(self.encode(l.strip_suffix('\r').unwrap_or(l))?.into_owned());
                        }
                        out
                    } else {
                        Vec::new()
                    };
                    self.multi_edit(io, Kind::Other, |_view, _io, sel, idx, _| {
                        let bytes = if per_cursor {
                            encoded_lines[idx].clone()
                        } else {
                            full.clone()
                        };
                        Ok((sel.range(), bytes))
                    })?;
                }
            }
            Action::PasteLine(text) => {
                self.extra_selections.clear();
                let range = self.selection.range();
                let bytes = self.encode(&text)?.into_owned();
                if !range.is_empty() {
                    self.change(io, range, &bytes, Kind::Other)?;
                } else {
                    let line_start = self.line_start_bounded(io, head, LINE_REACH)?;
                    let new_head = head + bytes.len() as u64;
                    self.change_keeping_selection(
                        io,
                        line_start..line_start,
                        &bytes,
                        Selection::caret(new_head),
                        Kind::Other,
                    )?;
                }
            }
            Action::Delete(motion) => {
                if self.extra_selections.is_empty() {
                    let mut range = self.selection.range();
                    let mut kind = Kind::Other;
                    if range.is_empty() {
                        let to = self.target(io, head, motion)?;
                        range = head.min(to)..head.max(to);
                        kind = Kind::Deleting;
                    }
                    self.change(io, range, b"", kind)?;
                } else {
                    let kind = if self.all_selections().iter().all(Selection::is_empty) {
                        Kind::Deleting
                    } else {
                        Kind::Other
                    };
                    self.multi_edit(io, kind, |view, io, sel, _, _| {
                        let mut range = sel.range();
                        if range.is_empty() {
                            let to = view.target(io, sel.head, motion)?;
                            range = sel.head.min(to)..sel.head.max(to);
                        }
                        Ok((range, Vec::new()))
                    })?;
                }
            }
            Action::Replace { replacement, found } => {
                self.extra_selections.clear();
                self.replace(io, &replacement, found)?;
            }
            Action::Copy => return self.copy(io),
            Action::ReadSelection => return self.read_selection(io),
            Action::Cut => {
                let copied = self.copy(io)?;
                if !self.extra_selections.is_empty() {
                    self.multi_edit(io, Kind::Other, |_view, _io, sel, _, _| {
                        Ok((sel.range(), Vec::new()))
                    })?;
                } else if !self.selection.is_empty() {
                    self.change(io, self.selection.range(), b"", Kind::Other)?;
                } else if copied.is_some() {
                    self.delete_lines(io)?;
                }
                return Ok(copied);
            }
            Action::Undo => {
                self.history.load_spilled_for_undo(io, &self.doc);
                if let Some(i) = self.history.done.checked_sub(1) {
                    let step = &self.history.steps[i];
                    let (version, selection) = step.before.clone();
                    let extra = step.before_extra.clone();
                    let charset = step.charset.map(|(before, _)| before);
                    let undone = step.changes.iter().rev().map(|c| Change {
                        at: c.at,
                        old: c.new,
                        new: c.old,
                    });
                    let changes: Vec<_> = undone.collect();
                    self.history.done = i;
                    if let Some(charset) = charset {
                        self.charset = charset;
                        self.details.charset_changed();
                    }
                    self.extra_selections = extra;
                    self.go_to_version(&version, selection, &changes);
                }
            }
            Action::Redo => {
                if let Some(step) = self.history.steps.get(self.history.done) {
                    let (version, selection) = step.after.clone();
                    let extra = step.after_extra.clone();
                    let charset = step.charset.map(|(_, after)| after);
                    let changes = step.changes.clone();
                    self.history.done += 1;
                    if let Some(charset) = charset {
                        self.charset = charset;
                        self.details.charset_changed();
                    }
                    self.extra_selections = extra;
                    self.go_to_version(&version, selection, &changes);
                }
            }
            Action::SetCharset(charset) => {
                self.charset = charset;
                self.charset_is_detected = false;
                self.detects_charset = false;
                self.history.closed = true;
                self.details.charset_changed();
            }
            Action::SetLanguage(language) => {
                self.set_language(language);
            }
        }
        Ok(None)
    }

    /// The bytes of typed text. Nothing is replaced silently if a character is missing.
    fn encode<'a>(&self, text: &'a str) -> io::Result<Cow<'a, [u8]>> {
        self.charset.encode(text).map_err(|c| {
            let message = format!("{} has no “{c}”", self.charset.name());
            io::Error::new(io::ErrorKind::InvalidInput, message)
        })
    }

    pub(crate) fn select(&mut self, head: u64, extend: bool) {
        let anchor = if extend { self.selection.anchor } else { head };
        self.selection = Selection { anchor, head };
        self.history.closed = true;
    }

    fn change(
        &mut self,
        io: &IoCtx,
        range: Range<u64>,
        bytes: &[u8],
        kind: Kind,
    ) -> io::Result<()> {
        self.change_keeping_selection(
            io,
            range.clone(),
            bytes,
            Selection::caret(range.start + bytes.len() as u64),
            kind,
        )
    }

    fn change_keeping_selection(
        &mut self,
        io: &IoCtx,
        range: Range<u64>,
        bytes: &[u8],
        selection: Selection,
        kind: Kind,
    ) -> io::Result<()> {
        if range.is_empty() && bytes.is_empty() {
            return Ok(());
        }
        let before = (self.doc.version(), self.selection);
        self.doc.replace(io, range.clone(), bytes)?;
        let change = Change {
            at: range.start,
            old: range.end - range.start,
            new: bytes.len() as u64,
        };
        self.selection = selection;
        self.history.push(
            io,
            Step {
                kind,
                changes: vec![change],
                before,
                after: (self.doc.version(), self.selection),
                before_extra: Vec::new(),
                after_extra: Vec::new(),
                charset: None,
            },
        );
        if kind == Kind::Other {
            self.history.closed = true;
        }
        self.after_change(change.at, change.old, change.new);
        Ok(())
    }

    fn replace(
        &mut self,
        io: &IoCtx,
        replacement: &Replacement,
        found: Range<u64>,
    ) -> io::Result<()> {
        let needle = replacement.needle();
        let base = found.start.saturating_sub(needle.look_around() as u64);
        let end = found.start.saturating_add(needle.reach() as u64);
        let bytes = self.doc.read(io, base..end)?;
        let mut scratch = Scratch::default();
        let hay = needle.hay(&bytes, &mut scratch);
        let from = (found.start - base) as usize;
        let at = |m: &Range<usize>| base + m.start as u64..base + m.end as u64;
        let mut work = u64::MAX;
        let Ok(Some(m)) = needle.find_within(&hay, from, &mut work) else {
            return Ok(());
        };
        if at(&m) != found {
            return Ok(());
        }
        let mut with = Vec::new();
        replacement.expand(&mut replacement.groups(), &hay, m, &mut with);
        if with.len() > MAX_EXPANSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "what replaces the match would be longer than 4 MiB",
            ));
        }
        self.change(io, found, &with, Kind::Other)?;
        self.history.closed = true;
        Ok(())
    }

    /// Makes the document into the result of Replace All, as one step to undo, if it is
    /// still the version that was replaced in. Returns whether it did.
    pub fn replace_all(
        &mut self,
        io: &IoCtx,
        from: &Version,
        replaced: Arc<Replaced>,
    ) -> io::Result<bool> {
        let before = (self.doc.version(), self.selection);
        if !before.0.is_same(from) {
            return Ok(false);
        }
        let caret = replaced.output_of(io, self.selection.head)?;
        let old = self.doc.size();
        if !self.doc.apply_transform(io, from, replaced)? {
            return Ok(false);
        }
        let change = Change {
            at: 0,
            old,
            new: self.doc.size(),
        };
        self.selection = Selection::caret(caret);
        self.goal = None;
        self.history.push(
            io,
            Step {
                kind: Kind::Other,
                changes: vec![change],
                before,
                after: (self.doc.version(), self.selection),
                before_extra: Vec::new(),
                after_extra: Vec::new(),
                charset: None,
            },
        );
        self.history.closed = true;
        self.after_change(change.at, change.old, change.new);
        Ok(true)
    }

    /// Applies a finished whole-file conversion as one undoable edit if the document is
    /// still at `from` (FR-ENC-8, ADR-0035). Returns whether it was applied.
    pub fn apply_conversion(
        &mut self,
        io: &IoCtx,
        from: &Version,
        converted: Arc<Converted>,
    ) -> io::Result<bool> {
        let before = (self.doc.version(), self.selection);
        if !before.0.is_same(from) {
            return Ok(false);
        }
        let conversion = converted.conversion();
        let old = self.doc.size();
        if !self.doc.apply_transform(io, from, converted)? {
            return Ok(false);
        }
        let new = self.doc.size();
        let change = Change { at: 0, old, new };
        let charset_change = match conversion {
            Conversion::ToUtf8(_) => {
                let prev = self.charset;
                self.charset = Charset::Utf8;
                self.charset_is_detected = false;
                self.detects_charset = false;
                self.details.charset_changed();
                Some((prev, Charset::Utf8))
            }
            Conversion::ToLf | Conversion::ToCrLf => None,
        };
        let head = self.selection.head.min(new);
        self.selection = Selection::caret(head);
        self.goal = None;
        self.history.push(
            io,
            Step {
                kind: Kind::Other,
                changes: vec![change],
                before,
                after: (self.doc.version(), self.selection),
                before_extra: Vec::new(),
                after_extra: Vec::new(),
                charset: charset_change,
            },
        );
        self.history.closed = true;
        self.after_change(change.at, change.old, change.new);
        Ok(true)
    }

    fn go_to_version(&mut self, version: &Version, selection: Selection, changes: &[Change]) {
        self.doc.restore(version);
        self.selection = selection;
        self.history.closed = true;
        for c in changes {
            self.after_change(c.at, c.old, c.new);
        }
    }

    fn copy(&mut self, io: &IoCtx) -> io::Result<Option<Copied>> {
        if !self.extra_selections.is_empty() {
            let all = self.all_selections();
            let mut total = 0u64;
            let mut parts = Vec::with_capacity(all.len());
            for sel in all {
                let r = sel.range();
                total += r.end - r.start;
                if total > MAX_COPY {
                    return Err(io::Error::new(
                        io::ErrorKind::QuotaExceeded,
                        "the selection is too large for the clipboard (64 MiB at most)",
                    ));
                }
                let bytes = self.doc.read(io, r)?;
                parts.push(self.charset.decode(&bytes));
            }
            if parts.iter().all(String::is_empty) {
                return Ok(None);
            }
            return Ok(Some(Copied {
                text: parts.join("\n"),
                whole_line: false,
            }));
        }
        let range = self.selection.range();
        if range.is_empty() {
            if self.size() == 0 {
                return Ok(None);
            }
            let line = self.line_around(io, range.start)?;
            if line.end - line.start > MAX_COPY {
                return Err(io::Error::new(
                    io::ErrorKind::QuotaExceeded,
                    "the line is too large for the clipboard (64 MiB at most)",
                ));
            }
            let mut bytes = self.doc.read(io, line)?;
            if !bytes.ends_with(b"\n") {
                bytes.extend_from_slice(self.line_ending(io)?);
            }
            return Ok(Some(Copied {
                text: self.charset.decode(&bytes),
                whole_line: true,
            }));
        }
        if range.end - range.start > MAX_COPY {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "the selection is too large for the clipboard (64 MiB at most)",
            ));
        }
        let bytes = self.doc.read(io, range)?;
        Ok(Some(Copied {
            text: self.charset.decode(&bytes),
            whole_line: false,
        }))
    }

    fn read_selection(&mut self, io: &IoCtx) -> io::Result<Option<Copied>> {
        let range = self.selection.range();
        // Decoded text is never shorter than its bytes: each byte of a single-byte
        // charset is a character, and invalid UTF-8 becomes three bytes of U+FFFD.
        if range.is_empty() || range.end - range.start > MAX_NEEDLE as u64 {
            return Ok(None);
        }
        let text = self.charset.decode(&self.doc.read(io, range)?);
        let one_line = !text.contains(['\n', '\r']);
        Ok((one_line && text.len() <= MAX_NEEDLE).then_some(Copied {
            text,
            whole_line: false,
        }))
    }

    /// Where a motion from `from` ends.
    fn target(&mut self, io: &IoCtx, from: u64, motion: Motion) -> io::Result<u64> {
        Ok(match motion {
            Motion::Left => {
                let bytes = self.doc.read(io, from.saturating_sub(CHAR_REACH)..from)?;
                from - last_char_len(&bytes, self.charset) as u64
            }
            Motion::Right => {
                let bytes = self.doc.read(io, from..from.saturating_add(CHAR_REACH))?;
                from + first_char_len(&bytes, self.charset) as u64
            }
            Motion::WordLeft => {
                let bytes = self.doc.read(io, from.saturating_sub(WORD_REACH)..from)?;
                let mut rest = bytes.iter().rev().copied().peekable();
                from - word_len(&mut rest)
            }
            Motion::WordRight => {
                let bytes = self.doc.read(io, from..from.saturating_add(WORD_REACH))?;
                let mut rest = bytes.iter().copied().peekable();
                from + word_len(&mut rest)
            }
            Motion::RowStart => self.row_at(io, from)?,
            Motion::RowEnd => {
                let row = self.row_at(io, from)?;
                self.position_in_row(io, row, usize::MAX)?
            }
            Motion::DocumentStart => 0,
            Motion::DocumentEnd => self.size(),
            Motion::Rows(rows) => {
                let row = self.row_at(io, from)?;
                let goal = match self.goal {
                    Some(goal) => goal,
                    None => {
                        let shown = RowText::with_tab_width(
                            &self.row_bytes(io, row)?,
                            self.charset,
                            usize::from(self.tab_width),
                        );
                        let at = (from - row) as usize;
                        shown.text[..shown.range(&(at..at)).start].chars().count()
                    }
                };
                self.goal = Some(goal);
                let target = self.step(io, row, rows)?;
                if target == row {
                    // There is no row to go to.
                    return Ok(if rows < 0 { 0 } else { self.size() });
                }
                let text = RowText::with_tab_width(
                    &self.row_bytes(io, target)?,
                    self.charset,
                    usize::from(self.tab_width),
                )
                .text;
                let column = text.char_indices().nth(goal).map_or(text.len(), |(i, _)| i);
                self.position_in_row(io, target, column)?
            }
        })
    }

    fn row_bytes(&mut self, io: &IoCtx, row: u64) -> io::Result<Vec<u8>> {
        let next = self.step(io, row, 1)?;
        let end = if next > row { next } else { self.size() };
        self.doc.read(io, row..end)
    }

    /// The position shown at `text` in the row that starts at `row`, but not after the
    /// row: its end can be the start of the next one.
    fn position_in_row(&mut self, io: &IoCtx, row: u64, text: usize) -> io::Result<u64> {
        let row = self.row_at(io, row)?;
        let bytes = self.row_bytes(io, row)?;
        let at = RowText::with_tab_width(&bytes, self.charset, usize::from(self.tab_width))
            .byte_at(text);
        let continues = !bytes.ends_with(b"\n") && row + (bytes.len() as u64) < self.size();
        let at = if continues && at == bytes.len() {
            at - last_char_len(&bytes, self.charset)
        } else {
            at
        };
        Ok(row + at as u64)
    }

    fn word_around(&mut self, io: &IoCtx, at: u64) -> io::Result<Range<u64>> {
        let before = self.doc.read(io, at.saturating_sub(WORD_REACH)..at)?;
        let after = self.doc.read(io, at..at.saturating_add(WORD_REACH))?;
        let kind = after
            .first()
            .or(before.last())
            .map_or(CharKind::Space, |b| kind_of(*b));
        let left = before
            .iter()
            .rev()
            .take_while(|b| kind_of(**b) == kind)
            .count();
        let right = after.iter().take_while(|b| kind_of(**b) == kind).count();
        Ok(at - left as u64..at + right as u64)
    }

    /// Start of the logical line containing `at`, scanning back at most `reach` bytes.
    fn line_start_bounded(&mut self, io: &IoCtx, at: u64, reach: u64) -> io::Result<u64> {
        let base = at.saturating_sub(reach);
        let before = self.doc.read(io, base..at)?;
        Ok(match before.iter().rposition(|&b| b == b'\n') {
            Some(i) => base + i as u64 + 1,
            None => base,
        })
    }

    /// Start of the logical line containing `at`, or an error if the line is longer than
    /// `MAX_LINE_OP`.
    fn line_start_exact(&mut self, io: &IoCtx, at: u64) -> io::Result<u64> {
        let base = at.saturating_sub(MAX_LINE_OP);
        let before = self.doc.read(io, base..at)?;
        match before.iter().rposition(|&b| b == b'\n') {
            Some(i) => Ok(base + i as u64 + 1),
            None if base == 0 => Ok(0),
            None => Err(line_op_too_large()),
        }
    }

    /// End of the logical line containing `at` (after its `\n` if any), or an error if
    /// the line is longer than `MAX_LINE_OP`.
    fn line_end_exact(&mut self, io: &IoCtx, at: u64) -> io::Result<u64> {
        let size = self.size();
        let limit = at.saturating_add(MAX_LINE_OP).min(size);
        let after = self.doc.read(io, at..limit)?;
        match after.iter().position(|&b| b == b'\n') {
            Some(i) => Ok(at + i as u64 + 1),
            None if limit == size => Ok(size),
            None => Err(line_op_too_large()),
        }
    }

    /// The logical line containing `at`, including its trailing `\n` if any, bounded by
    /// `LINE_REACH` on each side (FR-EDIT-11, FR-EDIT-10).
    fn line_around(&mut self, io: &IoCtx, at: u64) -> io::Result<Range<u64>> {
        let start = self.line_start_bounded(io, at, LINE_REACH)?;
        let size = self.size();
        let limit = at.saturating_add(LINE_REACH).min(size);
        let after = self.doc.read(io, at..limit)?;
        let end = match after.iter().position(|&b| b == b'\n') {
            Some(i) => at + i as u64 + 1,
            None => limit,
        };
        Ok(start..end)
    }

    /// Leading spaces and tabs of the line containing `at`, stopped at `at` (FR-EDIT-7).
    fn line_indent_up_to(&mut self, io: &IoCtx, at: u64) -> io::Result<Vec<u8>> {
        let base = at.saturating_sub(LINE_REACH);
        let before = self.doc.read(io, base..at)?;
        let line_start = match before.iter().rposition(|&b| b == b'\n') {
            Some(i) => i + 1,
            None if base == 0 => 0,
            // Far into a very long line: do not scan further.
            None => return Ok(Vec::new()),
        };
        let indent = before[line_start..]
            .iter()
            .copied()
            .take(MAX_INDENT)
            .take_while(|&b| b == b' ' || b == b'\t')
            .collect();
        Ok(indent)
    }

    /// The whole logical lines touched by the selection (or caret), bounded by
    /// `MAX_LINE_OP`. If a non-empty selection ends right after `\n`, that trailing empty
    /// line is not included.
    fn selected_lines_range(&mut self, io: &IoCtx) -> io::Result<Range<u64>> {
        let range = self.selection.range();
        if range.end - range.start > MAX_LINE_OP {
            return Err(line_op_too_large());
        }
        let start = self.line_start_exact(io, range.start)?;
        let end = if !range.is_empty()
            && self
                .doc
                .read(io, range.end - 1..range.end)?
                .first()
                .copied()
                == Some(b'\n')
        {
            range.end
        } else {
            self.line_end_exact(io, range.end)?
        };
        if end - start > MAX_LINE_OP {
            return Err(line_op_too_large());
        }
        Ok(start..end)
    }

    /// Tab: inserts a tab or spaces, or indents each line of a multi-line selection
    /// (FR-EDIT-8).
    fn indent(&mut self, io: &IoCtx, tab_width: u8, spaces: bool) -> io::Result<()> {
        let range = self.selection.range();
        let multi_line = !range.is_empty() && {
            let probe_end = range.end.min(range.start.saturating_add(MAX_LINE_OP));
            let sample = self.doc.read(io, range.start..probe_end)?;
            sample.contains(&b'\n') || range.end > probe_end
        };
        if !multi_line {
            let bytes = if spaces {
                let col = self.column_in_line(io, range.start, tab_width)?;
                let tab = usize::from(tab_width);
                vec![b' '; tab - (col % tab)]
            } else {
                vec![b'\t']
            };
            return self.change(io, range, &bytes, Kind::Other);
        }

        let block = self.selected_lines_range(io)?;
        let bytes = self.doc.read(io, block.clone())?;
        let pad: Vec<u8> = if spaces {
            vec![b' '; usize::from(tab_width)]
        } else {
            vec![b'\t']
        };
        let lines = split_lines(&bytes);
        let single_line = lines.len() == 1;
        let mut out = Vec::with_capacity(bytes.len() + lines.len() * pad.len());
        let mut edits = Vec::with_capacity(lines.len());
        let mut pos = block.start;
        for line in lines {
            let (body, eol) = split_eol(line);
            if !body.is_empty() || single_line {
                out.extend_from_slice(&pad);
                edits.push((pos, pad.len() as i64));
            }
            out.extend_from_slice(body);
            out.extend_from_slice(eol);
            pos += line.len() as u64;
        }
        if edits.is_empty() {
            return Ok(());
        }
        let sel = adjust_selection(self.selection, &edits);
        self.change_keeping_selection(io, block, &out, sel, Kind::Other)
    }

    /// Visual column of `at` in its logical line (bounded by `LINE_REACH`).
    fn column_in_line(&mut self, io: &IoCtx, at: u64, tab_width: u8) -> io::Result<usize> {
        let start = self.line_start_bounded(io, at, LINE_REACH)?;
        let bytes = self.doc.read(io, start..at)?;
        let shown = RowText::with_tab_width(&bytes, self.charset, usize::from(tab_width));
        Ok(shown.text.chars().count())
    }

    /// Shift+Tab: outdents the caret's line or each selected line (FR-EDIT-8).
    fn outdent(&mut self, io: &IoCtx, tab_width: u8) -> io::Result<()> {
        let block = self.selected_lines_range(io)?;
        let bytes = self.doc.read(io, block.clone())?;
        let lines = split_lines(&bytes);
        let mut out = Vec::with_capacity(bytes.len());
        let mut edits = Vec::with_capacity(lines.len());
        let mut pos = block.start;
        let max_spaces = usize::from(tab_width);
        for line in lines {
            let remove = if line.starts_with(b"\t") {
                1
            } else {
                line.iter()
                    .take(max_spaces)
                    .take_while(|&&b| b == b' ')
                    .count()
            };
            if remove > 0 {
                edits.push((pos, -(remove as i64)));
            }
            out.extend_from_slice(&line[remove..]);
            pos += line.len() as u64;
        }
        if edits.is_empty() {
            return Ok(());
        }
        let sel = adjust_selection(self.selection, &edits);
        self.change_keeping_selection(io, block, &out, sel, Kind::Other)
    }

    /// Duplicates the caret's line or the selected lines as one undoable edit (FR-EDIT-9).
    fn duplicate_lines(&mut self, io: &IoCtx) -> io::Result<()> {
        let block = self.selected_lines_range(io)?;
        let bytes = self.doc.read(io, block.clone())?;
        let (insert, shift) = if bytes.ends_with(b"\n") {
            let shift = bytes.len() as u64;
            (bytes, shift)
        } else {
            let ending = self.line_ending(io)?;
            let mut buf = Vec::with_capacity(ending.len() + bytes.len());
            buf.extend_from_slice(ending);
            buf.extend_from_slice(&bytes);
            let shift = buf.len() as u64;
            (buf, shift)
        };
        let sel = Selection {
            anchor: self.selection.anchor + shift,
            head: self.selection.head + shift,
        };
        self.change_keeping_selection(io, block.end..block.end, &insert, sel, Kind::Other)
    }

    /// Deletes the caret's line or the selected lines as one undoable edit (FR-EDIT-9).
    fn delete_lines(&mut self, io: &IoCtx) -> io::Result<()> {
        let block = self.selected_lines_range(io)?;
        if block.is_empty() {
            return Ok(());
        }
        let ends_nl = self
            .doc
            .read(io, block.end - 1..block.end)?
            .first()
            .copied()
            == Some(b'\n');
        let (delete, caret) = if ends_nl || block.start == 0 {
            (block.clone(), block.start)
        } else {
            // Last line without trailing newline: also remove the preceding line ending.
            let prev = self
                .doc
                .read(io, block.start.saturating_sub(2)..block.start)?;
            let eol_len = if prev.ends_with(b"\r\n") { 2 } else { 1 };
            let from = block.start - eol_len;
            let caret = self.line_start_bounded(io, from, LINE_REACH)?;
            (from..block.end, caret)
        };
        self.change_keeping_selection(io, delete, b"", Selection::caret(caret), Kind::Other)
    }

    /// Moves the caret's line or the selected lines up one line (FR-EDIT-9).
    fn move_lines_up(&mut self, io: &IoCtx) -> io::Result<()> {
        let block = self.selected_lines_range(io)?;
        if block.start == 0 {
            return Ok(());
        }
        let prev_start = self.line_start_exact(io, block.start - 1)?;
        let prev = self.doc.read(io, prev_start..block.start)?;
        let cur = self.doc.read(io, block.clone())?;
        let mut out = Vec::with_capacity(prev.len() + cur.len());
        if cur.ends_with(b"\n") {
            out.extend_from_slice(&cur);
            out.extend_from_slice(&prev);
        } else {
            let (prev_body, prev_eol) = split_eol(&prev);
            out.extend_from_slice(&cur);
            out.extend_from_slice(prev_eol);
            out.extend_from_slice(prev_body);
        }
        let shift = prev.len() as u64;
        let sel = Selection {
            anchor: self.selection.anchor.saturating_sub(shift),
            head: self.selection.head.saturating_sub(shift),
        };
        self.change_keeping_selection(io, prev_start..block.end, &out, sel, Kind::Other)
    }

    /// Moves the caret's line or the selected lines down one line (FR-EDIT-9).
    fn move_lines_down(&mut self, io: &IoCtx) -> io::Result<()> {
        let block = self.selected_lines_range(io)?;
        let size = self.size();
        if block.end >= size {
            return Ok(());
        }
        let next_end = self.line_end_exact(io, block.end)?;
        let cur = self.doc.read(io, block.clone())?;
        let next = self.doc.read(io, block.end..next_end)?;
        let mut out = Vec::with_capacity(cur.len() + next.len());
        let shift = if next.ends_with(b"\n") {
            out.extend_from_slice(&next);
            out.extend_from_slice(&cur);
            next.len() as u64
        } else {
            let (cur_body, cur_eol) = split_eol(&cur);
            out.extend_from_slice(&next);
            out.extend_from_slice(cur_eol);
            out.extend_from_slice(cur_body);
            (next.len() + cur_eol.len()) as u64
        };
        let new_end = block.start + out.len() as u64;
        let sel = Selection {
            anchor: (self.selection.anchor + shift).min(new_end),
            head: (self.selection.head + shift).min(new_end),
        };
        self.change_keeping_selection(io, block.start..next_end, &out, sel, Kind::Other)
    }

    /// Toggles a line comment on the caret's line or the selected lines using the
    /// language's comment syntax (FR-EDIT-9).
    fn toggle_comment(&mut self, io: &IoCtx) -> io::Result<()> {
        let Some(syntax) = self
            .language()
            .and_then(otworz_syntax::Language::comment_syntax)
        else {
            return Ok(());
        };
        let block = self.selected_lines_range(io)?;
        let bytes = self.doc.read(io, block.clone())?;
        let lines = split_lines(&bytes);
        let mut out = Vec::with_capacity(bytes.len() + lines.len() * 8);
        let mut edits = Vec::new();
        let mut pos = block.start;

        match syntax {
            CommentSyntax::Line(prefix) => {
                let prefix = prefix.as_bytes();
                let non_blank: Vec<&[u8]> = lines
                    .iter()
                    .copied()
                    .filter(|l| !is_blank(split_eol(l).0))
                    .collect();
                let all_commented = !non_blank.is_empty()
                    && non_blank.iter().all(|l| {
                        let body = split_eol(l).0;
                        let indent = leading_ws(body);
                        body[indent..].starts_with(prefix)
                    });
                if all_commented {
                    for line in lines {
                        let (body, eol) = split_eol(line);
                        let indent = leading_ws(body);
                        if !is_blank(body) && body[indent..].starts_with(prefix) {
                            let mut rem = prefix.len();
                            if body.get(indent + rem) == Some(&b' ') {
                                rem += 1;
                            }
                            out.extend_from_slice(&body[..indent]);
                            out.extend_from_slice(&body[indent + rem..]);
                            out.extend_from_slice(eol);
                            edits.push((pos + indent as u64, -(rem as i64)));
                        } else {
                            out.extend_from_slice(line);
                        }
                        pos += line.len() as u64;
                    }
                } else {
                    let min_indent = non_blank
                        .iter()
                        .map(|l| leading_ws(split_eol(l).0))
                        .min()
                        .unwrap_or(0);
                    let only_blank = non_blank.is_empty();
                    for line in lines {
                        let (body, eol) = split_eol(line);
                        if !is_blank(body) || only_blank {
                            let at = min_indent.min(body.len());
                            out.extend_from_slice(&body[..at]);
                            out.extend_from_slice(prefix);
                            out.push(b' ');
                            out.extend_from_slice(&body[at..]);
                            out.extend_from_slice(eol);
                            edits.push((pos + at as u64, (prefix.len() + 1) as i64));
                        } else {
                            out.extend_from_slice(line);
                        }
                        pos += line.len() as u64;
                    }
                }
            }
            CommentSyntax::Block(open, close) => {
                let (open, close) = (open.as_bytes(), close.as_bytes());
                let non_blank: Vec<&[u8]> = lines
                    .iter()
                    .copied()
                    .filter(|l| !is_blank(split_eol(l).0))
                    .collect();
                let all_commented = !non_blank.is_empty()
                    && non_blank.iter().all(|l| {
                        let body = split_eol(l).0;
                        let trimmed = trim_ws(body);
                        trimmed.len() >= open.len() + close.len()
                            && trimmed.starts_with(open)
                            && trimmed.ends_with(close)
                    });
                let only_blank = non_blank.is_empty();
                for line in lines {
                    let (body, eol) = split_eol(line);
                    let indent = leading_ws(body);
                    let trail = trailing_ws(body);
                    let inner_end = body.len() - trail;
                    if all_commented && !is_blank(body) {
                        let inner = &body[indent..inner_end];
                        let mut rem_start = open.len();
                        if inner.get(rem_start) == Some(&b' ') {
                            rem_start += 1;
                        }
                        let mut rem_end = close.len();
                        if inner.len() > rem_start + rem_end
                            && inner[inner.len() - rem_end - 1] == b' '
                        {
                            rem_end += 1;
                        }
                        out.extend_from_slice(&body[..indent]);
                        out.extend_from_slice(&inner[rem_start..inner.len() - rem_end]);
                        out.extend_from_slice(&body[inner_end..]);
                        out.extend_from_slice(eol);
                        edits.push((pos + indent as u64, -(rem_start as i64)));
                        edits.push((pos + (inner_end - rem_end) as u64, -(rem_end as i64)));
                    } else if !is_blank(body) || only_blank {
                        out.extend_from_slice(&body[..indent]);
                        out.extend_from_slice(open);
                        out.push(b' ');
                        out.extend_from_slice(&body[indent..inner_end]);
                        out.push(b' ');
                        out.extend_from_slice(close);
                        out.extend_from_slice(&body[inner_end..]);
                        out.extend_from_slice(eol);
                        edits.push((pos + indent as u64, (open.len() + 1) as i64));
                        edits.push((pos + inner_end as u64, (close.len() + 1) as i64));
                    } else {
                        out.extend_from_slice(line);
                    }
                    pos += line.len() as u64;
                }
            }
        }
        if edits.is_empty() {
            return Ok(());
        }
        let sel = adjust_selection(self.selection, &edits);
        self.change_keeping_selection(io, block, &out, sel, Kind::Other)
    }

    /// All active selections (primary + extra) sorted by document offset (FR-EDIT-3).
    fn all_selections(&self) -> Vec<Selection> {
        let mut all = Vec::with_capacity(1 + self.extra_selections.len());
        all.push(self.selection);
        all.extend_from_slice(&self.extra_selections);
        all.sort_by_key(|s| (s.range().start, s.range().end));
        all
    }

    /// Normalizes `all` (sorted, merged overlaps, capped to `max_cursors`) and splits out
    /// the primary selection closest to `primary_hint`.
    fn set_selections(&mut self, mut all: Vec<Selection>, primary_hint: Selection) {
        if all.is_empty() {
            self.extra_selections.clear();
            return;
        }
        all.sort_by_key(|s| (s.range().start, s.range().end));
        let mut merged: Vec<Selection> = Vec::with_capacity(all.len());
        for sel in all {
            if let Some(last) = merged.last_mut() {
                let lr = last.range();
                let sr = sel.range();
                let overlaps = if lr.is_empty() && sr.is_empty() {
                    lr.start == sr.start
                } else {
                    sr.start < lr.end || (sr.is_empty() && sr.start <= lr.end)
                };
                if overlaps {
                    let start = lr.start.min(sr.start);
                    let end = lr.end.max(sr.end);
                    *last = if last.head >= last.anchor {
                        Selection {
                            anchor: start,
                            head: end,
                        }
                    } else {
                        Selection {
                            anchor: end,
                            head: start,
                        }
                    };
                    continue;
                }
            }
            merged.push(sel);
        }
        merged.truncate(self.max_cursors.max(1));
        let primary_idx = merged
            .iter()
            .position(|s| *s == primary_hint)
            .or_else(|| {
                let hr = primary_hint.range();
                merged.iter().position(|s| {
                    let r = s.range();
                    r.start <= hr.start && hr.end <= r.end
                })
            })
            .unwrap_or(merged.len() - 1);
        self.selection = merged.remove(primary_idx);
        self.extra_selections = merged;
        self.history.closed = true;
    }

    /// Moves all cursors by `motion` (FR-EDIT-3).
    fn move_all(&mut self, io: &IoCtx, motion: Motion, extend: bool) -> io::Result<()> {
        let all = self.all_selections();
        let mut moved = Vec::with_capacity(all.len());
        let mut primary_after = self.selection;
        let saved_goal = self.goal;
        for sel in all {
            self.goal = None;
            let selected = sel.range();
            let to = match motion {
                Motion::Left if !extend && !selected.is_empty() => selected.start,
                Motion::Right if !extend && !selected.is_empty() => selected.end,
                _ => self.target(io, sel.head, motion)?,
            };
            let next = Selection {
                anchor: if extend { sel.anchor } else { to },
                head: to,
            };
            if sel == self.selection {
                primary_after = next;
            }
            moved.push(next);
        }
        self.goal = saved_goal;
        self.set_selections(moved, primary_after);
        Ok(())
    }

    /// Adds a cursor one row above (`delta = -1`) or below (`delta = 1`) the extreme
    /// cursor (FR-EDIT-3).
    fn add_cursor_vertical(&mut self, io: &IoCtx, delta: i64) -> io::Result<()> {
        let mut all = self.all_selections();
        if all.len() >= self.max_cursors {
            self.cursor_cap_hit = Some(self.max_cursors);
            return Ok(());
        }
        let edge = if delta < 0 {
            all[0]
        } else {
            *all.last().unwrap_or(&self.selection)
        };
        let saved_goal = self.goal;
        self.goal = None;
        let to = self.target(io, edge.head, Motion::Rows(delta))?;
        self.goal = saved_goal;
        if to != edge.head {
            let added = Selection::caret(to);
            all.push(added);
            self.set_selections(all, added);
        }
        Ok(())
    }

    /// Adds the next occurrence of the primary selection (or selects the word at the
    /// caret if empty) as a new cursor (FR-EDIT-3).
    fn add_next_occurrence(&mut self, io: &IoCtx) -> io::Result<()> {
        let range = self.selection.range();
        if range.is_empty() {
            let word = self.word_around(io, self.selection.head)?;
            if !word.is_empty() {
                self.select(word.start, false);
                self.select(word.end, true);
            }
            return Ok(());
        }
        let mut all = self.all_selections();
        if all.len() >= self.max_cursors {
            self.cursor_cap_hit = Some(self.max_cursors);
            return Ok(());
        }
        let needle_len = range.end - range.start;
        if needle_len == 0 || needle_len > MAX_NEEDLE as u64 {
            return Ok(());
        }
        let needle = self.doc.read(io, range.clone())?;
        let last_end = all.iter().map(|s| s.range().end).max().unwrap_or(range.end);
        let size = self.size();
        let finder = memchr::memmem::Finder::new(&needle);
        // Search forward from `last_end`, then wrap around from 0..`last_end`.
        let found = self
            .find_bytes_in(io, &finder, needle.len(), last_end, size)?
            .or(self.find_bytes_in(io, &finder, needle.len(), 0, last_end)?);
        if let Some(m) = found {
            let already = all.iter().any(|s| s.range() == m);
            if !already {
                let added = Selection {
                    anchor: m.start,
                    head: m.end,
                };
                all.push(added);
                self.set_selections(all, added);
            }
        }
        Ok(())
    }

    /// Selects all occurrences of the current selection (or word at caret) up to
    /// `self.max_cursors`, setting `cursor_cap_hit` if more exist (FR-EDIT-3).
    fn select_all_occurrences(&mut self, io: &IoCtx) -> io::Result<()> {
        let range = if self.selection.is_empty() {
            let word = self.word_around(io, self.selection.head)?;
            if word.is_empty() {
                return Ok(());
            }
            self.select(word.start, false);
            self.select(word.end, true);
            word
        } else {
            self.selection.range()
        };
        let needle_len = range.end - range.start;
        if needle_len == 0 || needle_len > MAX_NEEDLE as u64 {
            return Ok(());
        }
        let needle = self.doc.read(io, range.clone())?;
        let finder = memchr::memmem::Finder::new(&needle);
        let size = self.size();
        let scan_end = size.min(OCCURRENCE_SCAN_LIMIT);
        let chunk_size: u64 = 64 << 10;
        let overlap = needle.len().saturating_sub(1) as u64;
        let mut found = Vec::new();
        let mut pos = 0u64;
        let mut hit_cap = false;
        while pos < scan_end {
            let end = pos.saturating_add(chunk_size).min(scan_end);
            let buf = self.doc.read(io, pos..end)?;
            let mut off = 0usize;
            while off + needle.len() <= buf.len() {
                let Some(rel) = finder.find(&buf[off..]) else {
                    break;
                };
                let start = pos + (off + rel) as u64;
                let finish = start + needle.len() as u64;
                if found
                    .last()
                    .is_none_or(|prev: &Selection| prev.range().end <= start)
                {
                    if found.len() >= self.max_cursors {
                        hit_cap = true;
                        break;
                    }
                    found.push(Selection {
                        anchor: start,
                        head: finish,
                    });
                }
                off += rel + needle.len();
            }
            if hit_cap || end >= scan_end {
                break;
            }
            pos = end.saturating_sub(overlap);
        }
        if hit_cap {
            self.cursor_cap_hit = Some(self.max_cursors);
        }
        if !found.is_empty() {
            let primary = self.selection;
            self.set_selections(found, primary);
        }
        Ok(())
    }

    fn find_bytes_in(
        &mut self,
        io: &IoCtx,
        finder: &memchr::memmem::Finder<'_>,
        needle_len: usize,
        from: u64,
        to: u64,
    ) -> io::Result<Option<Range<u64>>> {
        let limit = to.min(from.saturating_add(OCCURRENCE_SCAN_LIMIT));
        let chunk_size: u64 = 64 << 10;
        let overlap = needle_len.saturating_sub(1) as u64;
        let mut pos = from;
        while pos < limit {
            let end = pos.saturating_add(chunk_size).min(limit);
            let buf = self.doc.read(io, pos..end)?;
            if let Some(rel) = finder.find(&buf) {
                let start = pos + rel as u64;
                return Ok(Some(start..start + needle_len as u64));
            }
            if end >= limit {
                break;
            }
            pos = end.saturating_sub(overlap);
        }
        Ok(None)
    }

    /// Applies an edit at every active cursor as one undoable step (FR-EDIT-3).
    fn multi_edit(
        &mut self,
        io: &IoCtx,
        kind: Kind,
        mut make: impl FnMut(
            &mut Self,
            &IoCtx,
            Selection,
            usize,
            usize,
        ) -> io::Result<(Range<u64>, Vec<u8>)>,
    ) -> io::Result<()> {
        let all = self.all_selections();
        let count = all.len();
        let mut ops: Vec<(Range<u64>, Vec<u8>, bool)> = Vec::with_capacity(count);
        for (idx, sel) in all.into_iter().enumerate() {
            let (range, bytes) = make(self, io, sel, idx, count)?;
            let is_primary = sel == self.selection;
            ops.push((range, bytes, is_primary));
        }
        // Skip empty no-ops.
        if ops.iter().all(|(r, b, _)| r.is_empty() && b.is_empty()) {
            return Ok(());
        }
        let before = (self.doc.version(), self.selection);
        let before_extra = self.extra_selections.clone();
        // Apply from highest offset to lowest so earlier offsets remain valid.
        let mut changes = Vec::with_capacity(ops.len());
        for (range, bytes, _) in ops.iter().rev() {
            if range.is_empty() && bytes.is_empty() {
                continue;
            }
            self.doc.replace(io, range.clone(), bytes)?;
            let change = Change {
                at: range.start,
                old: range.end - range.start,
                new: bytes.len() as u64,
            };
            self.after_change(change.at, change.old, change.new);
            changes.push(change);
        }
        // Compute post-edit cursor positions by accumulating earlier deltas.
        let mut shift: i64 = 0;
        let mut after_all = Vec::with_capacity(ops.len());
        let mut primary_after = Selection::default();
        for (range, bytes, is_primary) in ops {
            let new_start = range.start.saturating_add_signed(shift);
            let new_pos = new_start + bytes.len() as u64;
            let delta = bytes.len() as i64 - (range.end - range.start) as i64;
            shift += delta;
            let caret = Selection::caret(new_pos);
            if is_primary {
                primary_after = caret;
            }
            after_all.push(caret);
        }
        self.set_selections(after_all, primary_after);
        self.history.push(
            io,
            Step {
                kind,
                changes,
                before,
                after: (self.doc.version(), self.selection),
                before_extra,
                after_extra: self.extra_selections.clone(),
                charset: None,
            },
        );
        if kind == Kind::Other {
            self.history.closed = true;
        }
        Ok(())
    }
}

fn line_op_too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "the selection is too large for this operation (4 MiB at most)",
    )
}

/// Splits `bytes` into slices each ending with `\n` (except possibly the last).
fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return vec![b""];
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            lines.push(&bytes[start..=i]);
            start = i + 1;
        }
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

fn split_eol(line: &[u8]) -> (&[u8], &[u8]) {
    if let Some(rest) = line.strip_suffix(b"\r\n") {
        (rest, b"\r\n")
    } else if let Some(rest) = line.strip_suffix(b"\n") {
        (rest, b"\n")
    } else {
        (line, b"")
    }
}

fn leading_ws(body: &[u8]) -> usize {
    body.iter()
        .take_while(|&&b| b == b' ' || b == b'\t')
        .count()
}

fn trailing_ws(body: &[u8]) -> usize {
    body.iter()
        .rev()
        .take_while(|&&b| b == b' ' || b == b'\t')
        .count()
}

fn is_blank(body: &[u8]) -> bool {
    leading_ws(body) == body.len()
}

fn trim_ws(body: &[u8]) -> &[u8] {
    let start = leading_ws(body);
    let end = body.len() - trailing_ws(body);
    &body[start..end.max(start)]
}

/// Maps `selection` across a sorted list of `(offset, delta)` insertions/deletions.
fn adjust_selection(selection: Selection, edits: &[(u64, i64)]) -> Selection {
    let is_empty = selection.is_empty();
    let start = selection.anchor.min(selection.head);
    let map = |p: u64| {
        let keep_at_start = !is_empty && p == start;
        let mut shifted = p;
        let mut shift: i64 = 0;
        for &(at, delta) in edits {
            if delta > 0 {
                if p > at || (p == at && !keep_at_start) {
                    shift += delta;
                }
            } else {
                let rem = (-delta) as u64;
                if p >= at + rem {
                    shift += delta;
                } else if p > at {
                    shifted = at;
                }
            }
        }
        shifted.saturating_add_signed(shift)
    };
    Selection {
        anchor: map(selection.anchor),
        head: map(selection.head),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Word,
    Space,
    Newline,
    Other,
}

/// Characters outside ASCII count as letters, so this works on bytes.
fn kind_of(b: u8) -> CharKind {
    match b {
        b'\n' | b'\r' => CharKind::Newline,
        b' ' | b'\t' => CharKind::Space,
        b'_' | 0x80.. => CharKind::Word,
        _ if b.is_ascii_alphanumeric() => CharKind::Word,
        _ => CharKind::Other,
    }
}

/// Spaces, then everything of one kind. A line end is a stop of its own.
fn word_len(bytes: &mut std::iter::Peekable<impl Iterator<Item = u8>>) -> u64 {
    let mut len = 0;
    while bytes.next_if(|b| kind_of(*b) == CharKind::Space).is_some() {
        len += 1;
    }
    let Some(kind) = bytes.peek().map(|b| kind_of(*b)) else {
        return len;
    };
    if kind == CharKind::Newline {
        if len > 0 {
            return len;
        }
        let first = bytes.next();
        let pair = bytes.next_if(|b| kind_of(*b) == kind && Some(*b) != first);
        return 1 + u64::from(pair.is_some());
    }
    while bytes.next_if(|b| kind_of(*b) == kind).is_some() {
        len += 1;
    }
    len
}

/// A byte that is not valid UTF-8 is a character of its own (ADR-0006).
fn first_char_len(bytes: &[u8], charset: Charset) -> usize {
    if charset != Charset::Utf8 {
        return if bytes.starts_with(b"\r\n") {
            2
        } else {
            bytes.len().min(1)
        };
    }
    let Some(chunk) = bytes.utf8_chunks().next() else {
        return 0;
    };
    chunk.valid().graphemes(true).next().map_or(1, str::len)
}

fn last_char_len(bytes: &[u8], charset: Charset) -> usize {
    if charset != Charset::Utf8 {
        return if bytes.ends_with(b"\r\n") {
            2
        } else {
            bytes.len().min(1)
        };
    }
    // The bytes may start within a character.
    let cut = bytes
        .iter()
        .take(3)
        .take_while(|b| **b & 0xc0 == 0x80)
        .count();
    let cut = if bytes.len() > 3 { cut } else { 0 };
    let Some(chunk) = bytes[cut..].utf8_chunks().last() else {
        return bytes.len().min(1);
    };
    if !chunk.invalid().is_empty() {
        return 1;
    }
    chunk
        .valid()
        .graphemes(true)
        .next_back()
        .map_or(1, str::len)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use otworz_syntax::Language;
    use otworz_testkit::SimFile;
    use otworz_text::cache::CacheBudget;
    use proptest::prelude::*;

    use super::*;
    use crate::view::{Request, Target};

    fn editor(name: &str, bytes: &[u8]) -> (FileView, IoCtx) {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::new(bytes));
        let mut view = FileView::new(file, CacheBudget::new(1 << 20));
        view.detect_language(&io, Path::new(name)).unwrap();
        (view, io)
    }

    fn content(view: &mut FileView, io: &IoCtx) -> Vec<u8> {
        let size = view.size();
        view.doc.read(io, 0..size).unwrap()
    }

    /// The text with the selection in brackets, or `|` for a caret.
    fn shown(view: &mut FileView, io: &IoCtx) -> String {
        let mut bytes = content(view, io);
        let range = view.selection.range();
        if range.is_empty() {
            bytes.insert(range.start as usize, b'|');
        } else {
            bytes.insert(range.end as usize, b']');
            bytes.insert(range.start as usize, b'[');
        }
        String::from_utf8(bytes).unwrap()
    }

    fn go(motion: Motion) -> Action {
        Action::Move {
            motion,
            extend: false,
        }
    }

    fn extend(motion: Motion) -> Action {
        Action::Move {
            motion,
            extend: true,
        }
    }

    fn type_text(view: &mut FileView, io: &IoCtx, text: &str) {
        for c in text.chars() {
            view.act(io, Action::Type(c.to_string())).unwrap();
        }
    }

    // covers: FR-EDIT-1
    #[test]
    fn the_caret_moves_by_characters_words_and_rows() {
        let (mut view, io) = editor("a", "e\u{301}👩‍👩‍👧x, two_2  ж!\r\n\tab\nlong line".as_bytes());
        let mut at = |motion| {
            view.act(&io, go(motion)).unwrap();
            view.selection.head
        };
        assert_eq!(at(Motion::Right), 3, "a letter and its accent");
        assert_eq!(at(Motion::Right), 21, "one emoji of several code points");
        assert_eq!(at(Motion::Left), 3);
        assert_eq!(at(Motion::WordRight), 22);
        assert_eq!(at(Motion::WordRight), 23);
        assert_eq!(at(Motion::WordRight), 29);
        assert_eq!(at(Motion::WordRight), 33);
        assert_eq!(at(Motion::RowEnd), 34, "before the line end");
        assert_eq!(at(Motion::Right), 36, "CRLF is one step");
        assert_eq!(at(Motion::Left), 34);
        assert_eq!(at(Motion::WordRight), 36);
        assert_eq!(at(Motion::RowEnd), 39);
        // The tab is four columns wide, and the column is kept over shorter rows.
        assert_eq!(at(Motion::Rows(1)), 46);
        assert_eq!(at(Motion::RowEnd), 49);
        assert_eq!(at(Motion::Rows(-1)), 39);
        assert_eq!(at(Motion::Rows(1)), 49);
        assert_eq!(at(Motion::Rows(1)), 49, "stays at the end");
        assert_eq!(at(Motion::WordLeft), 45);
        assert_eq!(at(Motion::RowStart), 40);
        assert_eq!(at(Motion::Rows(-9)), 0);
    }

    // covers: FR-EDIT-1, FR-ENC-1
    #[test]
    fn invalid_bytes_are_characters_of_their_own() {
        let (mut view, io) = editor("a", b"a\xff\xe4\xb8b");
        for expected in [1, 2, 3, 4, 5, 5] {
            view.act(&io, go(Motion::Right)).unwrap();
            assert_eq!(view.selection.head, expected);
        }
        view.act(&io, go(Motion::Left)).unwrap();
        view.act(&io, Action::Delete(Motion::Left)).unwrap();
        assert_eq!(content(&mut view, &io), b"a\xff\xe4b");
    }

    // covers: FR-EDIT-1
    #[test]
    fn selecting_replacing_and_the_clipboard() {
        let (mut view, io) = editor("a", b"one two\nthree");
        let mut act = |action| {
            let copied = view.act(&io, action).unwrap().map(|c| c.text);
            (shown(&mut view, &io), copied)
        };
        act(extend(Motion::WordRight));
        assert_eq!(
            act(Action::Copy),
            ("[one] two\nthree".into(), Some("one".into()))
        );
        assert_eq!(
            act(go(Motion::Right)).0,
            "one| two\nthree",
            "collapses first"
        );
        // Copy with nothing selected takes the whole line (FR-EDIT-10).
        assert_eq!(act(Action::Copy).1, Some("one two\n".into()));
        act(go(Motion::Right));
        assert_eq!(act(Action::SelectWord).0, "one [two]\nthree");
        assert_eq!(
            act(Action::Cut),
            ("one |\nthree".into(), Some("two".into()))
        );
        assert_eq!(act(Action::Paste("2\n".into())).0, "one 2\n|\nthree");
        act(extend(Motion::Left));
        assert_eq!(act(Action::Type("!".into())).0, "one 2!|\nthree");
        assert_eq!(act(Action::SelectAll).0, "[one 2!\nthree]");
        assert_eq!(act(Action::Delete(Motion::Right)).0, "|");
        assert_eq!(act(Action::Delete(Motion::Left)).0, "|");
        assert_eq!(act(Action::Undo).0, "[one 2!\nthree]");
        let click = |row, text, extend| Action::Click { row, text, extend };
        assert_eq!(act(click(7, 2, false)).0, "one 2!\nth|ree");
        assert_eq!(act(click(0, 99, true)).0, "one 2![\nth]ree");
    }

    // covers: FR-FIND-4
    #[test]
    fn a_match_is_replaced_if_it_is_still_there_and_all_are_undone_at_once() {
        use otworz_search::{Needle, ReplaceAll};

        let (mut view, io) = editor("a", b"key=1 key=22 key=3");
        let needle = Needle::regex(r"key=(\d+)", false, Charset::Utf8).unwrap();
        let replacement = Arc::new(Replacement::new("$1:key", Arc::new(needle)).unwrap());
        let replace = |found: Range<u64>| Action::Replace {
            replacement: replacement.clone(),
            found,
        };
        // Not a whole match: nothing happens.
        view.act(&io, replace(1..5)).unwrap();
        view.act(&io, replace(6..11)).unwrap();
        assert_eq!(shown(&mut view, &io), "|key=1 key=22 key=3");
        view.act(&io, replace(6..12)).unwrap();
        assert_eq!(shown(&mut view, &io), "key=1 22:key| key=3");

        let mut job = ReplaceAll::new(view.snapshot(), replacement.clone());
        while job.step(&io).unwrap() {}
        let replaced = job.finish();
        let old = view.version();
        assert!(view.replace_all(&io, &old, replaced.clone()).unwrap());
        assert_eq!(
            shown(&mut view, &io),
            "1:key 22:key| 3:key",
            "the caret stays"
        );
        assert!(
            !view.replace_all(&io, &old, replaced).unwrap(),
            "only on its version"
        );
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "key=1 22:key| key=3");
        view.act(&io, Action::Redo).unwrap();
        assert_eq!(shown(&mut view, &io), "1:key 22:key| 3:key");
        view.act(&io, Action::Undo).unwrap();
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "|key=1 key=22 key=3");
    }

    // covers: FR-FIND-1
    #[test]
    fn the_selection_can_be_read_to_find_it() {
        let mut text = b"one two\nthree\xff ".to_vec();
        text.resize(text.len() + MAX_NEEDLE + 1, b'x');
        let (mut view, io) = editor("a", &text);
        let mut read = |actions: Vec<Action>| {
            for action in actions {
                view.act(&io, action).unwrap();
            }
            let read = view
                .act(&io, Action::ReadSelection)
                .unwrap()
                .map(|c| c.text);
            (read, view.selection.range())
        };
        assert_eq!(read(vec![]), (None, 0..0), "a caret is not a selection");
        let word = extend(Motion::WordRight);
        assert_eq!(
            read(vec![word]),
            (Some("one".into()), 0..3),
            "kept selected"
        );
        let lines = extend(Motion::Rows(1));
        assert_eq!(read(vec![lines]).0, None, "the find bar holds one line");
        let start = Action::Click {
            row: 8,
            text: 0,
            extend: false,
        };
        let mut chars = vec![start];
        chars.extend(std::iter::repeat_n(extend(Motion::Right), 6));
        assert_eq!(read(chars).0, Some("three\u{fffd}".into()));
        let last = vec![go(Motion::DocumentEnd), extend(Motion::WordLeft)];
        let (read, range) = read(last);
        assert_eq!(range.end - range.start, MAX_NEEDLE as u64 + 1);
        assert_eq!(read, None, "longer than a search text can be");
    }

    // covers: FR-EDIT-2
    #[test]
    fn undo_takes_back_words_and_redo_returns_them() {
        let (mut view, io) = editor("a", b".");
        assert!(!view.history.is_modified(&view.doc));
        assert_eq!(view.history.can_undo_redo(), (false, false));
        type_text(&mut view, &io, "one two");
        assert_eq!(view.history.can_undo_redo(), (true, false));
        view.act(&io, Action::Newline).unwrap();
        type_text(&mut view, &io, "x");
        for _ in 0..3 {
            view.act(&io, Action::Delete(Motion::Left)).unwrap();
        }
        let mut states = Vec::new();
        for _ in 0..6 {
            view.act(&io, Action::Undo).unwrap();
            states.push(shown(&mut view, &io));
        }
        assert_eq!(
            states,
            [
                "one two\nx|.",
                "one two\n|.",
                "one two|.",
                "one |.",
                "|.",
                "|."
            ]
        );
        assert!(!view.history.is_modified(&view.doc), "as it was opened");
        assert_eq!(view.history.can_undo_redo(), (false, true));
        for expected in ["one |.", "one two|.", "one two\n|."] {
            view.act(&io, Action::Redo).unwrap();
            assert_eq!(shown(&mut view, &io), expected);
        }
        type_text(&mut view, &io, "new");
        view.act(&io, Action::Redo).unwrap();
        assert_eq!(shown(&mut view, &io), "one two\nnew|.", "nothing to redo");
        assert_eq!(view.history.can_undo_redo(), (true, false));
        // Moving the caret starts a new step.
        view.act(&io, go(Motion::Left)).unwrap();
        type_text(&mut view, &io, "e");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "one two\nne|w.");
        let version = view.version();
        view.saved(version);
        assert!(!view.history.is_modified(&view.doc));
        view.act(&io, Action::Undo).unwrap();
        assert!(view.history.is_modified(&view.doc));
    }

    // covers: FR-ENC-5
    #[test]
    fn new_lines_use_the_dominant_ending() {
        for (before, after) in [
            ("a\r\nb", "a\r\n\r\n|b"),
            ("a\nb\r\nc\r\n", "a\n\r\n|b\r\nc\r\n"),
            ("ab", "\n|ab"),
        ] {
            let (mut view, io) = editor("a", before.as_bytes());
            view.act(&io, go(Motion::Rows(1))).unwrap();
            view.act(&io, go(Motion::RowStart)).unwrap();
            view.act(&io, Action::Newline).unwrap();
            assert_eq!(shown(&mut view, &io), after);
        }
        let (mut view, io) = editor("a", b"a\r\n");
        view.act(&io, Action::Newline).unwrap();
        assert_eq!(shown(&mut view, &io), "\r\n|a\r\n");
    }

    // covers: FR-ENC-1, FR-ENC-4
    #[test]
    fn another_charset_changes_how_bytes_are_read_and_written() {
        let original = b"\xcf\xf0\xe8\xe2\xe5\xf2\r\n\x98";
        let (mut view, io) = editor("a", original);
        let version = view.version();
        let set = |charset| Action::SetCharset(charset);
        view.act(&io, set(Charset::Windows1251)).unwrap();
        assert!(view.version().is_same(&version), "only the view changes");
        let rows = |view: &mut FileView| {
            let request = Request {
                generation: 1,
                target: Target::Rows {
                    anchor: 0,
                    delta: 0,
                },
                visible: 5,
                wrap: None,
                tab_width: 4,
                show_whitespace: false,
                needle: None,
                mark: None,
            };
            let rows = view.viewport(&io, &request).unwrap().rows;
            rows.into_iter().map(|r| r.text).collect::<Vec<_>>()
        };
        assert_eq!(rows(&mut view), ["Привет", "⟨98⟩"]);

        view.act(&io, go(Motion::Right)).unwrap();
        type_text(&mut view, &io, "ж");
        view.act(&io, Action::Paste("№\n".to_owned())).unwrap();
        let edited = b"\xcf\xe6\xb9\n\xf0\xe8\xe2\xe5\xf2\r\n\x98";
        assert_eq!(content(&mut view, &io), edited);
        view.act(&io, Action::SelectAll).unwrap();
        let copied = view.act(&io, Action::Copy).unwrap().map(|c| c.text);
        assert_eq!(copied.as_deref(), Some("Пж№\nривет\r\n\u{fffd}"));

        // A character that does not exist there changes nothing.
        let error = view.act(&io, Action::Type("世".to_owned())).unwrap_err();
        assert_eq!(error.to_string(), "Windows-1251 has no “世”");
        assert_eq!(content(&mut view, &io), edited);

        view.act(&io, set(Charset::Utf8)).unwrap();
        for _ in 0..2 {
            view.act(&io, Action::Undo).unwrap();
        }
        assert_eq!(content(&mut view, &io), original);
    }

    // covers: FR-ENC-4
    #[test]
    fn every_byte_is_a_character_in_other_charsets() {
        // Valid UTF-8 as well, and a letter with an accent of its own.
        let (mut view, io) = editor("a", "że\u{301}\r\n".as_bytes());
        view.act(&io, Action::SetCharset(Charset::Windows1252))
            .unwrap();
        let mut at = |motion| {
            view.act(&io, go(motion)).unwrap();
            view.selection.head
        };
        for expected in [1, 2, 3, 4, 5, 7, 7] {
            assert_eq!(at(Motion::Right), expected);
        }
        for expected in [5, 4, 3, 2, 1, 0] {
            assert_eq!(at(Motion::Left), expected);
        }
    }

    #[derive(Clone, Debug)]
    enum Op {
        Act(Action),
        Select(prop::sample::Index, u64),
        Scan,
    }

    fn op() -> impl Strategy<Value = Op> {
        let text = prop::sample::select(vec![
            "\"", "\"\"\"", "'", "\n", ",", "a", "#", "\\", "def f", " ", "\"x\"", "ж",
        ]);
        prop_oneof![
            6 => text.prop_map(|t| Op::Act(Action::Type(t.to_owned()))),
            3 => (any::<prop::sample::Index>(), 0..40_u64).prop_map(|(i, n)| Op::Select(i, n)),
            1 => (any::<prop::sample::Index>(), 0..1_500_000_u64).prop_map(|(i, n)| Op::Select(i, n)),
            2 => Just(Op::Act(Action::Delete(Motion::Left))),
            2 => Just(Op::Act(Action::Undo)),
            1 => Just(Op::Act(Action::Redo)),
            2 => Just(Op::Scan),
        ]
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(40))]
        // covers: FR-SYN-2, FR-EDIT-2, FR-EDIT-6, FR-VIEW-3
        #[test]
        fn colours_and_line_numbers_survive_edits(
            language in 0..3_usize,
            ops in prop::collection::vec(op(), 1..25),
            places in prop::collection::vec(any::<prop::sample::Index>(), 3),
        ) {
            let (name, unit) = [
                ("a.py", "x = '''one\n# two \"\nthree''' + f(1) # it's\ndef f(): pass\n"),
                ("a.csv", "1,\"a, b\n c, \"\"d\"\"\n\",2\n"),
                ("a.json", "{\"key\": \"a, b: c\", \"n\": [1, true]}"),
            ][language];
            let mut model = unit.repeat((5 << 19) / unit.len()).into_bytes();
            let (mut view, io) = editor(name, &model);
            let mut scan = view.scan();
            let mut history = vec![model.clone()];
            for op in ops {
                match op {
                    Op::Scan => {
                        scan.step(&io).unwrap();
                    }
                    Op::Select(at, len) => {
                        let at = at.index(model.len() + 1) as u64;
                        view.select(at, false);
                        view.select((at + len).min(model.len() as u64), true);
                    }
                    Op::Act(action) => {
                        let range = view.selection.range();
                        let range = range.start as usize..range.end as usize;
                        let typed = match &action {
                            Action::Type(text) => Some(text.clone().into_bytes()),
                            Action::Delete(_) if !range.is_empty() => Some(Vec::new()),
                            _ => None,
                        };
                        view.act(&io, action).unwrap();
                        match typed {
                            Some(typed) => {
                                model.splice(range, typed);
                                prop_assert!(content(&mut view, &io) == model);
                            }
                            None => model = content(&mut view, &io),
                        }
                        history.push(model.clone());
                    }
                }
            }
            while scan.step(&io).unwrap() {}
            let language = Language::detect(Path::new(name), &model).unwrap();
            let all = language.tokens(language.start(), &model);
            for place in places {
                let anchor = place.index(model.len() + 1) as u64;
                let target = Target::Rows { anchor, delta: 0 };
                let request = Request { generation: 0, target, visible: 20, wrap: None, tab_width: 4, show_whitespace: false, needle: None, mark: None };
                let v = view.viewport(&io, &request).unwrap();
                let before = &model[..v.start as usize];
                let newlines = otworz_text::line_index::count_newlines(before);
                prop_assert!(v.lines_exact);
                if let Some(line) = v.rows[0].line {
                    prop_assert_eq!(line, newlines + 1);
                }
                // A quote can change the rest of the file. Then the colours are a guess, and
                // say so. Near the start they are always right.
                prop_assert!(v.tokens_exact || v.start > 1 << 20);
                if v.tokens_exact {
                    for row in &v.rows {
                        let from = row.offset as usize;
                        for (at, _) in row.text.char_indices().filter(|_| row.text.is_ascii()) {
                            let shown = row.tokens.iter().find(|(r, _)| r.contains(&at)).map(|t| t.1);
                            let i = all.partition_point(|t| t.range.end <= from + at);
                            let real = all.get(i).filter(|t| t.range.contains(&(from + at)));
                            prop_assert_eq!(shown, real.map(|t| t.class), "{} at {}", row.text, at);
                        }
                    }
                }
            }
        }
    }

    /// Pieces of files that an editor is tempted to tidy up.
    fn untidy() -> impl Strategy<Value = Vec<u8>> {
        let piece = prop::sample::select(vec![
            &b"\xEF\xBB\xBF"[..],
            b"\xFF\xFE",
            b"\r\n",
            b"\r",
            b"\n",
            b"  \t",
            b" \r\n",
            b"\0",
            b"\xFF",
            b"\xE2\x82",
            b"\xC0\xAF",
            b"e\xCC\x81",
            b"\xC2\xA0",
            b"\xE2\x80\xA8",
            b"abc",
            "Привет".as_bytes(),
        ]);
        prop::collection::vec(piece, 0..40).prop_map(|pieces| pieces.concat())
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(200))]
        // An edit changes the bytes where it happens and nowhere else: no BOM, line
        // ending, whitespace or invalid byte elsewhere is rewritten, and undo gives
        // back the file exactly.
        // covers: NFR-REL-2, FR-ENC-1, FR-ENC-5
        #[test]
        fn edits_leave_every_other_byte_alone(
            original in untidy(),
            at in any::<prop::sample::Index>(),
            kind in 0..3_usize,
        ) {
            let (mut view, io) = editor("a.txt", &original);
            view.select(at.index(original.len() + 1) as u64, false);
            let head = view.selection.head as usize;
            let action = [
                Action::Type("x".to_owned()),
                Action::Newline,
                Action::Delete(Motion::Right),
            ][kind].clone();
            if view.act(&io, action).is_err() {
                return Ok(()); // refused, e.g. a delete at the end
            }
            let edited = content(&mut view, &io);
            let (before, after) = original.split_at(head);
            prop_assert!(edited.starts_with(before), "{edited:?}");
            match kind {
                0 => prop_assert_eq!(&edited[head..], [b"x", after].concat()),
                1 => {
                    let inserted = &edited[head..edited.len() - after.len()];
                    prop_assert!(edited.ends_with(after));
                    let rest = inserted
                        .strip_prefix(b"\r\n")
                        .or_else(|| inserted.strip_prefix(b"\n"))
                        .or_else(|| inserted.strip_prefix(b"\r"));
                    let Some(indent) = rest else {
                        prop_assert!(false, "expected line ending, got {inserted:?}");
                        return Ok(());
                    };
                    prop_assert!(
                        indent.iter().all(|&b| b == b' ' || b == b'\t'),
                        "{inserted:?}"
                    );
                }
                _ => {
                    prop_assert!(after.ends_with(&edited[head..]));
                    // Nothing to delete at the end.
                    prop_assert_eq!(edited.len() < original.len(), !after.is_empty());
                }
            }
            view.act(&io, Action::Undo).unwrap();
            prop_assert_eq!(content(&mut view, &io), original);
        }
    }

    // covers: FR-EDIT-7
    #[test]
    fn enter_keeps_the_indentation_of_the_line() {
        let (mut view, io) = editor("a.py", b"  \tdef f():\r\n    pass");
        view.act(&io, go(Motion::RowEnd)).unwrap();
        view.act(&io, Action::Newline).unwrap();
        assert_eq!(shown(&mut view, &io), "  \tdef f():\r\n  \t|\r\n    pass");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "  \tdef f():|\r\n    pass");

        // Pressing Enter inside the indentation keeps only the spaces before the caret.
        let (mut view, io) = editor("a.py", b"    hello");
        view.select(2, false);
        view.act(&io, Action::Newline).unwrap();
        assert_eq!(shown(&mut view, &io), "  \n  |  hello");
    }

    // covers: FR-EDIT-8
    #[test]
    fn tab_and_shift_tab_indent_outdent_and_respect_settings() {
        // Tab with spaces=false inserts \t; with spaces=true inserts spaces to next stop.
        let (mut view, io) = editor("a.txt", b"ab");
        view.select(2, false);
        view.act(
            &io,
            Action::Indent {
                tab_width: 4,
                spaces: true,
            },
        )
        .unwrap();
        assert_eq!(shown(&mut view, &io), "ab  |");

        let (mut view, io) = editor("a.txt", b"one\n\ntwo\nthree");
        // Select across lines 1..3.
        view.select(0, false);
        view.select(7, true);
        view.act(
            &io,
            Action::Indent {
                tab_width: 2,
                spaces: true,
            },
        )
        .unwrap();
        assert_eq!(shown(&mut view, &io), "[  one\n\n  tw]o\nthree");
        // One undo reverses all lines.
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "[one\n\ntw]o\nthree");
        view.act(&io, Action::Redo).unwrap();
        assert_eq!(shown(&mut view, &io), "[  one\n\n  tw]o\nthree");

        // Shift+Tab outdents all selected lines as one undoable edit.
        view.act(&io, Action::Outdent { tab_width: 2 }).unwrap();
        assert_eq!(shown(&mut view, &io), "[one\n\ntw]o\nthree");

        // Shift+Tab without a selection outdents the caret's line (tab or up to tab_width spaces).
        let (mut view, io) = editor("a.txt", b"\tone\n   two");
        view.select(3, false);
        view.act(&io, Action::Outdent { tab_width: 4 }).unwrap();
        assert_eq!(shown(&mut view, &io), "on|e\n   two");
        view.select(8, false);
        view.act(&io, Action::Outdent { tab_width: 2 }).unwrap();
        assert_eq!(shown(&mut view, &io), "one\n t|wo");

        // Tab width in viewport display.
        let (mut view, io) = editor("a.txt", b"a\tb");
        let req = Request {
            generation: 1,
            target: Target::Rows {
                anchor: 0,
                delta: 0,
            },
            visible: 5,
            wrap: None,
            tab_width: 8,
            show_whitespace: false,
            needle: None,
            mark: None,
        };
        let vp = view.viewport(&io, &req).unwrap();
        assert_eq!(vp.rows[0].text, "a       b");
    }

    // covers: FR-EDIT-9
    #[test]
    fn line_operations_duplicate_delete_move_and_toggle_comment() {
        // Duplicate single line (including last line without newline).
        let (mut view, io) = editor("a.py", b"first\nsecond");
        view.select(2, false);
        view.act(&io, Action::DuplicateLines).unwrap();
        assert_eq!(shown(&mut view, &io), "first\nfi|rst\nsecond");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "fi|rst\nsecond");

        view.select(8, false);
        view.act(&io, Action::DuplicateLines).unwrap();
        assert_eq!(shown(&mut view, &io), "first\nsecond\nse|cond");

        // Delete line (including last line without trailing newline).
        view.act(&io, Action::DeleteLines).unwrap();
        assert_eq!(shown(&mut view, &io), "first\n|second");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "first\nsecond\nse|cond");

        // Move line up and down (handles last line without trailing newline).
        let (mut view, io) = editor("a.py", b"one\ntwo\nthree");
        view.select(10, false);
        view.act(&io, Action::MoveLinesUp).unwrap();
        assert_eq!(shown(&mut view, &io), "one\nth|ree\ntwo");
        view.act(&io, Action::MoveLinesDown).unwrap();
        assert_eq!(shown(&mut view, &io), "one\ntwo\nth|ree");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "one\nth|ree\ntwo");

        // Toggle line comment in Python (#) and CSS (/* ... */).
        let (mut view, io) = editor("a.py", b"  x = 1\n    y = 2\n");
        view.select(2, false);
        view.select(14, true);
        view.act(&io, Action::ToggleComment).unwrap();
        assert_eq!(shown(&mut view, &io), "  [# x = 1\n  #   y ]= 2\n");
        view.act(&io, Action::ToggleComment).unwrap();
        assert_eq!(shown(&mut view, &io), "  [x = 1\n    y ]= 2\n");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "  [# x = 1\n  #   y ]= 2\n");

        let (mut view, io) = editor("a.css", b"  color: red;");
        view.select(4, false);
        view.act(&io, Action::ToggleComment).unwrap();
        assert_eq!(shown(&mut view, &io), "  /* co|lor: red; */");
        view.act(&io, Action::ToggleComment).unwrap();
        assert_eq!(shown(&mut view, &io), "  co|lor: red;");
    }

    // covers: FR-EDIT-10
    #[test]
    fn whole_line_copy_cut_and_paste_above() {
        let (mut view, io) = editor("a.txt", b"alpha\nbeta\ngamma");
        view.select(8, false); // inside "beta"
        let copied = view.act(&io, Action::Copy).unwrap().unwrap();
        assert!(copied.whole_line);
        assert_eq!(copied.text, "beta\n");
        assert_eq!(shown(&mut view, &io), "alpha\nbe|ta\ngamma");

        // PasteLine inserts above the caret's line and keeps caret on its line.
        view.select(2, false); // inside "alpha"
        view.act(&io, Action::PasteLine(copied.text)).unwrap();
        assert_eq!(shown(&mut view, &io), "beta\nal|pha\nbeta\ngamma");

        // Cut with nothing selected takes the whole line and deletes it.
        view.select(13, false); // inside second "beta"
        let cut = view.act(&io, Action::Cut).unwrap().unwrap();
        assert!(cut.whole_line);
        assert_eq!(cut.text, "beta\n");
        assert_eq!(shown(&mut view, &io), "beta\nalpha\n|gamma");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(shown(&mut view, &io), "beta\nalpha\nbe|ta\ngamma");
    }

    // covers: FR-EDIT-11
    #[test]
    fn triple_click_and_dragging_by_words_or_lines() {
        let (mut view, io) = editor("a.txt", b"one two three\nfour five\nsix");
        // Double click on "two", then drag backward to "one", then forward to "three".
        view.select(5, false);
        view.act(&io, Action::SelectWord).unwrap();
        assert_eq!(shown(&mut view, &io), "one [two] three\nfour five\nsix");
        view.act(
            &io,
            Action::Drag {
                row: 0,
                text: 1,
                mode: SelectMode::Word,
            },
        )
        .unwrap();
        assert_eq!(shown(&mut view, &io), "[one two] three\nfour five\nsix");
        view.act(
            &io,
            Action::Drag {
                row: 0,
                text: 10,
                mode: SelectMode::Word,
            },
        )
        .unwrap();
        assert_eq!(shown(&mut view, &io), "one [two three]\nfour five\nsix");

        // Triple click on line 2, then drag up to line 1, then down to line 3.
        view.select(16, false);
        view.act(&io, Action::SelectLine).unwrap();
        assert_eq!(shown(&mut view, &io), "one two three\n[four five\n]six");
        view.act(
            &io,
            Action::Drag {
                row: 0,
                text: 2,
                mode: SelectMode::Line,
            },
        )
        .unwrap();
        assert_eq!(shown(&mut view, &io), "[one two three\nfour five\n]six");
        view.act(
            &io,
            Action::Drag {
                row: 24,
                text: 1,
                mode: SelectMode::Line,
            },
        )
        .unwrap();
        assert_eq!(shown(&mut view, &io), "one two three\n[four five\nsix]");
    }

    // covers: FR-EDIT-3
    #[test]
    fn multiple_cursors_add_edit_undo_and_stop_at_cap() {
        let (mut view, io) = editor("a.txt", b"foo 1\nfoo 2\nfoo 3\nfoo 4\n");
        // Add cursor below twice -> 3 cursors at column 0 of lines 1, 2, 3.
        view.act(&io, Action::AddCursorBelow).unwrap();
        view.act(&io, Action::AddCursorBelow).unwrap();
        assert_eq!(view.cursor_count(), 3);
        view.act(&io, Action::Type("> ".into())).unwrap();
        assert_eq!(
            content(&mut view, &io),
            b"> foo 1\n> foo 2\n> foo 3\nfoo 4\n"
        );
        // One undo reverses all 3 cursors at once.
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(content(&mut view, &io), b"foo 1\nfoo 2\nfoo 3\nfoo 4\n");
        assert_eq!(view.cursor_count(), 3);
        view.act(&io, Action::ClearExtraCursors).unwrap();
        assert_eq!(view.cursor_count(), 1);

        // AddNextOccurrence selects "foo", then adds the second "foo".
        view.select(1, false);
        view.act(&io, Action::AddNextOccurrence).unwrap();
        assert_eq!(view.cursor_count(), 1);
        view.act(&io, Action::AddNextOccurrence).unwrap();
        assert_eq!(view.cursor_count(), 2);
        view.act(&io, Action::Type("bar".into())).unwrap();
        assert_eq!(content(&mut view, &io), b"bar 1\nbar 2\nfoo 3\nfoo 4\n");
        view.act(&io, Action::Undo).unwrap();
        assert_eq!(content(&mut view, &io), b"foo 1\nfoo 2\nfoo 3\nfoo 4\n");

        // SelectAllOccurrences stops at configurable cap and reports it.
        view.act(&io, Action::ClearExtraCursors).unwrap();
        view.set_max_cursors(3);
        view.select(1, false);
        view.act(&io, Action::SelectAllOccurrences).unwrap();
        assert_eq!(view.cursor_count(), 3);
        let vp = view
            .viewport(
                &io,
                &Request {
                    generation: 1,
                    target: Target::Rows {
                        anchor: 0,
                        delta: 0,
                    },
                    visible: 10,
                    wrap: None,
                    tab_width: 4,
                    show_whitespace: false,
                    needle: None,
                    mark: None,
                },
            )
            .unwrap();
        assert_eq!(vp.cursor_count, 3);
        assert_eq!(vp.cursor_cap_hit, Some(3));
        view.act(&io, Action::Type("baz".into())).unwrap();
        assert_eq!(content(&mut view, &io), b"baz 1\nbaz 2\nbaz 3\nfoo 4\n");
    }

    // covers: FR-EDIT-2
    #[test]
    fn undo_history_spills_to_disk_and_restores() {
        let (mut view, io) = editor("spill.txt", b"base\n");
        view.history.max_in_memory = 3;

        for i in 1..=8 {
            view.act(&io, Action::Paste(format!("{i}-"))).unwrap();
        }
        assert_eq!(view.history.steps.len(), 3);
        assert_eq!(view.history.spill.len(), 5);
        assert_eq!(view.history.can_undo_redo(), (true, false));
        assert_eq!(content(&mut view, &io), b"1-2-3-4-5-6-7-8-base\n");

        // Undo all 8 steps (3 in memory + 5 spilled back from disk).
        for _ in 0..8 {
            assert!(view.history.can_undo_redo().0);
            view.act(&io, Action::Undo).unwrap();
        }
        assert_eq!(content(&mut view, &io), b"base\n");
        assert!(!view.history.is_modified(&view.doc));
        assert_eq!(view.history.can_undo_redo(), (false, true));
        assert_eq!(view.history.spill.len(), 0);

        // Redo all 8 steps back to the latest state.
        for _ in 0..8 {
            view.act(&io, Action::Redo).unwrap();
        }
        assert_eq!(content(&mut view, &io), b"1-2-3-4-5-6-7-8-base\n");
        assert_eq!(view.history.can_undo_redo(), (true, false));
    }
}

//! One file in a tab: its text, scrollbar, find bar and status bar.

mod bar;
mod caret;
mod edit;
mod input;
mod menu;
mod saving;
mod status;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use gpui::{
    Context, FocusHandle, FontStyle, FontWeight, HighlightStyle, KeyDownEvent, MouseButton,
    MouseMoveEvent, Pixels, Role, ScrollEvent, SharedString, StyledText, Subscription, Window,
    combine_highlights, div, prelude::*, px, rgb,
};
use otworz_editor::{
    Action, Charset, Conversion, Count, Direction, Language, LineIndex, Navigator, Position,
    Request, Row, SelectMode, Utf16, Viewport,
};
use otworz_storage::Stamp;

use self::bar::{BAR_HEIGHT, Bar, BarKind, Finder};
use self::caret::Caret;
use self::edit::shape;
use self::input::Composition;
pub use self::menu::Command;
use self::menu::{Menu, Place};
pub use self::saving::{After, PaneEvent};
use self::saving::{Question, Saving};
use crate::args::FileArg;
use crate::session::{Details, Events, Recovery, Resolved, Session};
use crate::settings::{Metrics, Settings};
use crate::theme::{Paint, Theme};

const STATUS_HEIGHT: f32 = 22.;
const SCROLLBAR_WIDTH: f32 = 12.;
/// The least, however long the file is.
const THUMB_HEIGHT: f32 = 28.;

const CARET_WIDTH: f32 = 2.;
/// How much wider and taller the caret is at the height of a pulse.
const CARET_GROWTH: (f32, f32) = (2., 4.);

const FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

/// When a screen of another part of the file takes longer than this, the old rows give
/// way to placeholders (FR-VIEW-8). Shorter waits would only flicker.
const PLACEHOLDER_DELAY: Duration = Duration::from_millis(250);

/// The storage counts as stalled after two seconds without an answer.
const STALL_CHECK: Duration = Duration::from_millis(250);
const STALL_CHECKS: u32 = 7;

/// How the file on disk changed relative to the opened stamp (M5, architecture.md §6.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExternalChange {
    Grew,
    Shrank,
    Replaced,
    Modified,
    Deleted,
}

fn classify_change(old: &Stamp, found: &std::io::Result<Stamp>) -> Option<ExternalChange> {
    match found {
        Ok(new) if new == old => None,
        Ok(new) if new.id != old.id => Some(ExternalChange::Replaced),
        Ok(new) if new.size > old.size => Some(ExternalChange::Grew),
        Ok(new) if new.size < old.size => Some(ExternalChange::Shrank),
        Ok(_) => Some(ExternalChange::Modified),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(ExternalChange::Deleted),
        Err(_) => None,
    }
}

/// How often an open pane polls for external file changes when not in Follow Tail mode.
const DISK_POLL_INTERVAL: Duration = Duration::from_secs(2);

pub struct Pane {
    /// For a new document, only its name: `Untitled-1`.
    file: FileArg,
    name: String,
    /// A new document that was never saved, so it is in no file (ADR-0024).
    untitled: bool,
    /// The journal that a crash left for this untitled document (ADR-0025).
    recover_from: Option<PathBuf>,
    /// The file as it was when it was opened, or looked up if it is not open yet.
    stamp: Option<Stamp>,
    /// The file has changed since then.
    outdated: bool,
    /// Classification of the external change on disk (M5).
    external_change: Option<ExternalChange>,
    /// Periodic background disk-change polling task (M5).
    disk_watch_task: Option<gpui::Task<()>>,
    /// Tests wait for this.
    #[cfg(test)]
    pub looked_up: bool,
    /// Where to continue after reloading.
    resume: Option<u64>,
    /// Distance from the top of the window.
    top: f32,
    /// Of the last frame, which the mouse points into.
    metrics: Metrics,
    /// Draws again in a new theme or size.
    _settings: Subscription,
    focus: FocusHandle,
    session: Option<Session>,
    state: State,
    /// The last read failed. Cleared by the next successful one.
    read_error: Option<String>,
    /// Counting lines stopped, so line numbers stay estimates.
    count_error: Option<String>,
    rows: Vec<ShownRow>,
    /// The first frame with rows was reported to benchmarks, see [`REPORT_FRAMES`].
    shown_content: bool,
    /// How the caret in the rows is painted.
    caret: Caret,
    lines_exact: bool,
    language: Option<Language>,
    tokens_exact: bool,
    /// Colours are off for this file: this lexer was too slow on it (NFR-SEC-2).
    lexer_too_slow: Option<Language>,
    /// Lines in the document as of the last screen.
    lines: Count,
    /// Can be older than the rows for a moment.
    details: Option<Details>,
    /// There are changes that are not on the disk.
    modified: bool,
    /// As of the last screen: for the main menu.
    can_undo: bool,
    can_redo: bool,
    selected: bool,
    /// The user does not want to save them.
    discarded: bool,
    saving: Option<Saving>,
    question: Option<Question>,
    menu: Option<Menu>,
    /// The part of the status bar that has the keys, after F6 (ADR-0029).
    status_focus: Option<Place>,
    /// How many there were so far.
    menus: u64,
    /// How the file is read.
    charset: Charset,
    /// Keeps the charset when the file is read again. Otherwise it is found out anew.
    charset_is_chosen: bool,
    /// What to do once the changes are saved.
    after: After,
    /// The mouse is selecting text, and what unit dragging extends by (FR-EDIT-11).
    selecting: Option<SelectMode>,
    /// Width of the line numbers.
    gutter: Pixels,
    wheel: f32,
    left: f32,
    /// Whether rows are wrapped to the window (ADR-0033).
    wrapping: bool,
    dragging: bool,
    bar: Option<Bar>,
    /// Where the parts of the bar were drawn: its field, message and buttons.
    #[cfg(test)]
    bar_parts: std::rc::Rc<std::cell::RefCell<Vec<gpui::Bounds<Pixels>>>>,
    /// The same for the replace row.
    #[cfg(test)]
    replace_parts: std::rc::Rc<std::cell::RefCell<Vec<gpui::Bounds<Pixels>>>>,
    finder: Finder,
    /// Direction of the search the user is waiting for.
    asked: Direction,
    /// A line that is not counted yet.
    going_to: Option<Position>,
    /// Shown in the status bar until the next key.
    note: Option<String>,
    /// Scroll sideways to the mark when it arrives.
    bring_into_view: bool,
    /// A task looks whether the storage answers.
    watching: bool,
    stalled: bool,
    /// The request whose wait is timed for placeholders.
    placeholder_for: Option<u64>,
    /// Rows are drawn as placeholders: they are not what the user asked to see.
    placeholders: bool,
    /// Text that a dead key or an input method composes, shown at the caret (ADR-0030).
    composition: Option<Composition>,
    /// Following a growing log file (FR-SAVE-8, ADR-0037).
    following: bool,
    /// User scrolled up while following; resumes at the end.
    follow_paused: bool,
    /// Background polling task while `following` is true.
    follow_task: Option<gpui::Task<()>>,
    /// Caret byte offset from the last viewport, for session saving (FR-UI-15).
    caret_offset: u64,
    /// Number of active cursors (1 for single cursor, FR-EDIT-3).
    cursor_count: usize,
    /// Set when a small file was decoded from a UTF-16 BOM (FR-ENC-3).
    utf16: Option<Utf16>,
}

enum State {
    Opening,
    Failed(String),
    Open {
        size: u64,
        index: Arc<LineIndex>,
        navigator: Navigator,
    },
}

#[derive(Clone)]
struct ShownRow {
    offset: u64,
    selected: Range<usize>,
    newline_selected: bool,
    caret: Option<usize>,
    extra_selections: Vec<Range<usize>>,
    extra_carets: Vec<usize>,
    number: SharedString,
    text: SharedString,
    colors: Vec<(Range<usize>, Paint)>,
    matches: Vec<Range<usize>>,
    brackets: Vec<Range<usize>>,
    word_occurrences: Vec<Range<usize>>,
    mark: Option<Range<usize>>,
    /// Text that is composed, not in the document yet (ADR-0030).
    composed: Option<Range<usize>>,
}

impl ShownRow {
    /// The text with its colours, and its matches highlighted, the marked part most.
    /// `appearing` are characters that were just typed, with their opacity.
    fn styled(&self, theme: &Theme, appearing: Vec<(Range<usize>, f32)>) -> StyledText {
        let mark = self.mark.clone().unwrap_or_default();
        let mut parts = Vec::with_capacity(self.matches.len() + 2);
        let mut add = |range: Range<usize>, color: u32| {
            if !range.is_empty() {
                let background_color = Some(rgb(color).into());
                let style = HighlightStyle {
                    background_color,
                    ..Default::default()
                };
                parts.push((range, style));
            }
        };
        for w in &self.word_occurrences {
            add(w.clone(), theme.word_occurrence);
        }
        for b in &self.brackets {
            add(b.clone(), theme.bracket);
        }
        for m in &self.matches {
            add(m.start..m.end.min(mark.start.max(m.start)), theme.matched);
            add(m.start.max(mark.end.min(m.end))..m.end, theme.matched);
        }
        add(mark, theme.current_match);
        // `combine_highlights` expects sorted, non-overlapping ranges per layer;
        // deduplicate / sort background highlights if any overlap.
        parts.sort_by_key(|(r, _)| (r.start, r.end));
        let mut flat: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(parts.len());
        for (range, style) in parts {
            let start = flat
                .last()
                .map_or(range.start, |(prev, _)| range.start.max(prev.end));
            if start < range.end {
                flat.push((start..range.end, style));
            }
        }
        let parts = flat;
        let colors = self.colors.iter().filter_map(|(range, paint)| {
            let look = theme.paint(*paint)?;
            let style = HighlightStyle {
                color: look.color.map(|color| rgb(color).into()),
                font_weight: look.bold.then_some(FontWeight::BOLD),
                font_style: look.italic.then_some(FontStyle::Italic),
                ..Default::default()
            };
            Some((range.clone(), style))
        });
        let appearing = appearing.into_iter().map(|(range, opacity)| {
            let style = HighlightStyle {
                fade_out: Some(1. - opacity),
                ..Default::default()
            };
            (range, style)
        });
        // These can overlap, but the ranges of one kind do not.
        let parts = combine_highlights(parts, colors);
        let parts = combine_highlights(parts, appearing);
        let composed = self.composed.iter().map(|range| {
            let style = HighlightStyle {
                underline: Some(gpui::UnderlineStyle {
                    thickness: px(1.),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (range.clone(), style)
        });
        let parts = combine_highlights(parts, composed);
        StyledText::new(self.text.clone()).with_highlights(parts)
    }
}

/// Invalid bytes win over the token they are in.
fn colors(row: &Row) -> Vec<(Range<usize>, Paint)> {
    let mut colors = Vec::with_capacity(row.tokens.len() + row.invalid.len());
    let mut invalid = row.invalid.iter().peekable();
    for (token, class) in &row.tokens {
        let color = Paint::Token(*class);
        let mut at = token.start;
        while invalid.next_if(|i| i.end <= at).is_some() {}
        let mut ahead = invalid.clone();
        while let Some(hole) = ahead.next_if(|i| i.start < token.end) {
            colors.push((at..hole.start.max(at), color));
            at = hole.end.min(token.end);
        }
        colors.push((at..token.end, color));
    }
    colors.extend(
        row.whitespace
            .iter()
            .map(|w| (w.clone(), Paint::Whitespace)),
    );
    colors.extend(row.invalid.iter().map(|i| (i.clone(), Paint::Invalid)));
    colors.sort_by_key(|(r, _)| (r.start, r.end));
    let mut flat: Vec<(Range<usize>, Paint)> = Vec::with_capacity(colors.len());
    for (range, paint) in colors {
        let start = flat
            .last()
            .map_or(range.start, |(prev, _)| range.start.max(prev.end));
        if start < range.end {
            flat.push((start..range.end, paint));
        }
    }
    flat
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl Pane {
    /// Does not open the file yet, see [`show_tab`](Self::show_tab).
    pub fn new(file: FileArg, cx: &mut Context<Self>) -> Self {
        Self {
            name: file_name(&file.path),
            file,
            untitled: false,
            recover_from: None,
            stamp: None,
            outdated: false,
            external_change: None,
            disk_watch_task: None,
            #[cfg(test)]
            looked_up: false,
            resume: None,
            top: 0.,
            metrics: Settings::get(cx).metrics(),
            _settings: cx.observe_global::<Settings>(|_, cx| cx.notify()),
            focus: cx.focus_handle(),
            session: None,
            state: State::Opening,
            read_error: None,
            count_error: None,
            rows: Vec::new(),
            shown_content: false,
            caret: Caret::default(),
            lines_exact: false,
            language: None,
            tokens_exact: true,
            lexer_too_slow: None,
            lines: Count::Estimate(0),
            details: None,
            modified: false,
            can_undo: false,
            can_redo: false,
            selected: false,
            discarded: false,
            saving: None,
            question: None,
            menu: None,
            status_focus: None,
            menus: 0,
            charset: Charset::default(),
            charset_is_chosen: false,
            after: After::Stay,
            selecting: None,
            gutter: px(0.),
            wheel: 0.,
            left: 0.,
            wrapping: false,
            dragging: false,
            bar: None,
            #[cfg(test)]
            bar_parts: std::rc::Rc::default(),
            #[cfg(test)]
            replace_parts: std::rc::Rc::default(),
            finder: Finder::default(),
            asked: Direction::Forward,
            going_to: None,
            note: None,
            bring_into_view: false,
            watching: false,
            stalled: false,
            placeholder_for: None,
            placeholders: false,
            composition: None,
            following: false,
            follow_paused: false,
            follow_task: None,
            caret_offset: 0,
            cursor_count: 1,
            utf16: None,
        }
    }

    /// A new, empty document called `name`, which asks for a file when it is saved.
    pub fn untitled(name: String, cx: &mut Context<Self>) -> Self {
        Self {
            untitled: true,
            ..Self::new(FileArg::exact(name.into()), cx)
        }
    }

    /// Ends the session for quitting. The receiver hears when it is done.
    pub fn close_session_for_quit(
        &mut self,
        _: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<()>> {
        self.session.take().map(Session::close)
    }

    /// An untitled document that a crash left in `journal`.
    pub fn recovered(name: String, journal: PathBuf, cx: &mut Context<Self>) -> Self {
        Self {
            recover_from: Some(journal),
            ..Self::untitled(name, cx)
        }
    }

    pub fn is_untitled(&self) -> bool {
        self.untitled
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn path(&self) -> &Path {
        &self.file.path
    }

    pub fn stamp(&self) -> Option<&Stamp> {
        self.stamp.as_ref()
    }

    pub fn caret_offset(&self) -> u64 {
        self.caret_offset
    }

    pub fn is_following(&self) -> bool {
        self.following
    }

    /// Toggles Follow Tail mode on this tab (FR-SAVE-8, ADR-0037).
    pub fn toggle_follow(&mut self, cx: &mut Context<Self>) {
        if self.following {
            self.following = false;
            self.follow_paused = false;
            self.follow_task = None;
            cx.notify();
            return;
        }
        if self.untitled || !matches!(self.state, State::Open { .. }) {
            return;
        }
        self.following = true;
        self.follow_paused = false;
        self.navigate(|n| Some(n.end()));
        self.check_disk();
        self.follow_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let keep = this
                    .update(cx, |this, _| {
                        if this.following {
                            this.check_disk();
                        }
                        this.following
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Converts line endings or one-byte encoding as a lazy whole-file transform (FR-ENC-8).
    pub fn convert(&mut self, conversion: Conversion, cx: &mut Context<Self>) {
        if self.saving.is_some() {
            self.note = Some("saving, please wait before converting".to_owned());
            return cx.notify();
        }
        if self.finder.replacing.is_some() {
            self.note = Some("replacing all matches: wait, or press Escape to stop".to_owned());
            return cx.notify();
        }
        if let Some(session) = &self.session {
            session.convert(conversion);
        }
        cx.notify();
    }

    pub fn set_top(&mut self, top: f32) {
        self.top = top;
    }

    /// The tab is on the screen now. The first time, this opens the file: a tab that is
    /// never looked at costs no threads and no memory.
    pub fn show_tab(&mut self, cx: &mut Context<Self>) {
        if self.session.is_none() && matches!(self.state, State::Opening) {
            self.start(cx);
        }
    }

    pub fn hide_tab(&mut self) {
        self.dragging = false;
        self.menu = None;
        self.caret.hide();
        if let Some(session) = &self.session {
            session.release_memory();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let session = if let Some(journal) = self.recover_from.take() {
            Session::recover_untitled(self.file.path.clone(), journal)
        } else if self.untitled {
            Session::untitled(self.file.path.clone())
        } else {
            Session::open(self.file.clone())
        };
        match session {
            Ok((session, mut woken)) => {
                cx.spawn(async move |this, cx| {
                    while woken.next().await.is_some() {
                        if this.update(cx, Self::receive).is_err() {
                            break; // the tab is closed
                        }
                    }
                })
                .detach();
                self.session = Some(session);
                self.state = State::Opening;
            }
            Err(e) => self.state = State::Failed(e.to_string()),
        }
    }

    /// Opens the file again, at the same place.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if let State::Open { navigator, .. } = &self.state {
            self.resume = Some(navigator.start());
        }
        self.bar = None;
        self.menu = None;
        self.stop_search();
        self.session = None;
        self.read_error = None;
        self.count_error = None;
        self.outdated = false;
        self.external_change = None;
        self.modified = false;
        self.can_undo = false;
        self.can_redo = false;
        self.selected = false;
        self.discarded = false;
        self.lines = Count::Estimate(0);
        self.start(cx);
    }

    /// Notices when the storage does not answer (NFR-RES-4). Runs only while something is
    /// asked for, so it costs nothing when the window is idle.
    fn watch_storage(&mut self, cx: &mut Context<Self>) {
        if self.watching || !self.is_waiting_for_storage() {
            return;
        }
        self.watching = true;
        cx.spawn(async move |this, cx| {
            let mut last = None;
            let mut same = 0;
            loop {
                cx.background_executor().timer(STALL_CHECK).await;
                let go_on = this.update(cx, |this, cx| {
                    let waiting = this.is_waiting_for_storage();
                    let busy = this.session.as_ref().and_then(Session::busy);
                    same = if busy == last { same + 1 } else { 0 };
                    last = busy;
                    let stalled = waiting && same >= STALL_CHECKS;
                    if stalled != this.stalled {
                        this.stalled = stalled;
                        cx.notify();
                    }
                    this.watching = waiting;
                    waiting
                });
                if !go_on.unwrap_or(false) {
                    break; // all is done, or the tab is closed
                }
            }
        })
        .detach();
    }

    /// Starts timing a request for another part of the file, and drops placeholders
    /// once nothing like it is outstanding.
    fn watch_moving_away(&mut self, cx: &mut Context<Self>) {
        let State::Open { navigator, .. } = &self.state else {
            self.placeholders = false;
            return;
        };
        if !navigator.is_moving_away() {
            self.placeholders = false;
            return;
        }
        let generation = navigator.generation();
        if self.placeholder_for == Some(generation) {
            return;
        }
        self.placeholder_for = Some(generation);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PLACEHOLDER_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                let still = matches!(&this.state, State::Open { navigator, .. }
                    if navigator.is_moving_away() && navigator.generation() == generation);
                if still && !this.placeholders {
                    this.placeholders = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn is_waiting_for_storage(&self) -> bool {
        // Overwriting keeps the reader busy and shows its own progress.
        let overwriting = self.saving.as_ref().is_some_and(Saving::is_overwrite);
        !overwriting
            && !matches!(self.state, State::Failed(_))
            && self.session.as_ref().is_some_and(|s| s.busy().is_some())
    }

    /// Looks whether another program has changed the file.
    pub fn check_disk(&self) {
        if let Some(session) = self.session.as_ref().filter(|_| !self.untitled) {
            session.check(self.file.path.clone());
        }
    }

    /// Starts lightweight background polling for external file changes (M5).
    fn ensure_disk_watch(&mut self, cx: &mut Context<Self>) {
        if self.untitled || self.disk_watch_task.is_some() {
            return;
        }
        self.disk_watch_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DISK_POLL_INTERVAL).await;
                let keep_going = this.update(cx, |this, _| {
                    if !this.untitled && !this.following && !this.outdated && this.saving.is_none()
                    {
                        this.check_disk();
                    }
                    !this.untitled
                });
                if !keep_going.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// The file was looked up, and no other tab shows it.
    pub fn resolved(&mut self, found: Resolved) {
        #[cfg(test)]
        {
            self.looked_up = true;
        }
        if self.session.is_none() {
            self.file = found.file;
            self.use_position();
            self.stamp = found.stamp.ok();
        }
    }

    /// The file was looked up before opening it, so the position is certain.
    fn use_position(&mut self) {
        if let Some((path, position)) = self.file.at.take() {
            self.file.path = path;
            self.going_to = Some(position);
        }
        self.name = file_name(&self.file.path);
    }

    /// The user asked for this file again.
    pub fn open_again(&mut self, found: Resolved, cx: &mut Context<Self>) {
        if let Some(old) = &self.stamp {
            self.external_change = classify_change(old, &found.stamp);
            self.outdated = self.external_change.is_some();
        }
        if let Some((_, position)) = found.file.at {
            self.go_to(position);
        }
        cx.notify();
    }

    fn receive(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let Events {
            opened,
            viewport,
            details,
            open_error,
            scan_error,
            found,
            search_error,
            copied,
            to_find,
            action_error,
            saved,
            on_disk,
            journal_error,
            replaced,
            converted,
        } = session.take_events();
        if let Some(result) = converted {
            match result {
                Ok(conversion) => {
                    if matches!(conversion, Conversion::ToUtf8(_)) {
                        self.charset = Charset::Utf8;
                        self.charset_is_chosen = true;
                    }
                    self.document_changed();
                    self.navigate(|n| n.refresh());
                }
                Err(e) => self.note = Some(format!("not converted: {e}")),
            }
        }
        if let Some(result) = replaced {
            self.receive_replaced(result);
        }
        if let Some(e) = journal_error {
            self.note = Some(format!("unsaved changes are not safe from a crash: {e}"));
        }
        if let Some(copied) = copied {
            Self::copied(copied, cx);
        }
        if let Some(text) = to_find {
            self.selection_to_find(text);
        }
        if let Some(e) = action_error {
            self.note = Some(format!("not done: {e}"));
        }
        if let (Some(found), Some(stamp)) = (on_disk, &self.stamp) {
            let stamp = stamp.clone();
            if self.following {
                if self.modified {
                    self.following = false;
                    self.follow_paused = false;
                    self.follow_task = None;
                    self.external_change = classify_change(&stamp, &found);
                    self.outdated = self.external_change.is_some();
                } else {
                    match found {
                        Ok(found) if found.id == stamp.id && found.size > stamp.size => {
                            // Append-only growth (FR-SAVE-8, ADR-0037).
                            if !self.follow_paused {
                                self.resume = Some(u64::MAX);
                            }
                            self.reload(cx);
                            return cx.notify();
                        }
                        Ok(found) if found.id == stamp.id && found.size < stamp.size => {
                            // Truncation.
                            self.note = Some("file was truncated".to_owned());
                            self.resume = Some(0);
                            self.reload(cx);
                            return cx.notify();
                        }
                        Ok(found) if found.id != stamp.id => {
                            // Rotation: different file identity at the same path.
                            self.following = false;
                            self.follow_paused = false;
                            self.follow_task = None;
                            self.external_change = Some(ExternalChange::Replaced);
                            self.outdated = true;
                            self.note = Some("file was rotated (F5 to reload)".to_owned());
                        }
                        Ok(found) => {
                            self.external_change = classify_change(&stamp, &Ok(found));
                            self.outdated = self.external_change.is_some();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            self.following = false;
                            self.follow_paused = false;
                            self.follow_task = None;
                            self.external_change = Some(ExternalChange::Deleted);
                            self.outdated = true;
                            self.note = Some("file was removed or rotated".to_owned());
                        }
                        Err(_) => {}
                    }
                }
            } else {
                self.external_change = classify_change(&stamp, &found);
                self.outdated = self.external_change.is_some();
            }
        }
        if let Some(e) = open_error {
            eprintln!("otworz: {}: {e}", self.name);
            self.state = State::Failed(e.to_string());
            self.rows.clear();
        }
        if let Some(opened) = opened {
            self.name = file_name(&opened.path);
            if !self.untitled {
                crate::recent::add(&opened.path, cx);
            }
            self.file = FileArg::exact(opened.path);
            self.stamp = opened.stamp;
            self.utf16 = opened.utf16;
            if let Some(recovery) = opened.recovery {
                if let Recovery::Refused {
                    ref journal,
                    ref edited,
                } = recovery
                    && let Some(edited) = edited
                {
                    self.ask_recovered_edits(journal, edited.clone());
                }
                self.note = Some(recovery_note(recovery));
            }
            self.outdated = false;
            self.external_change = None;
            self.details = None;
            self.ensure_disk_watch(cx);
            if opened.at.is_some() {
                self.going_to = opened.at;
            }
            // The real height arrives with the next frame, see `render`.
            let mut navigator = Navigator::new(opened.size, 50);
            let first = match self.resume.take() {
                Some(at) if at > 0 && at >= opened.size => navigator.end(),
                at => navigator.jump(at.unwrap_or(0)),
            };
            self.state = State::Open {
                size: opened.size,
                index: opened.index,
                navigator,
            };
            if !self.charset_is_chosen {
                self.charset = Charset::default();
            } else if let Some(session) = &self.session {
                // The queue is empty.
                session.act(Action::SetCharset(self.charset), None);
            }
            self.send(Some(first));
        }
        if let Some(e) = scan_error {
            self.count_error = Some(format!("cannot count lines: {e}"));
        }
        if let Some((id, found)) = found {
            self.receive_found(id, found);
        }
        if let Some(e) = search_error {
            self.finder.waiting = None;
            self.finder.problem = Some(format!("cannot search: {e}"));
        }
        match viewport {
            Some(Ok(viewport)) => {
                self.show(&viewport);
                // After the screen that shows the replaced match.
                if std::mem::take(&mut self.finder.replace_next) {
                    self.find_next(Direction::Forward);
                }
            }
            Some(Err(e)) => {
                self.read_error = Some(format!("cannot read: {e}"));
                if let State::Open { navigator, .. } = &mut self.state {
                    navigator.failed();
                }
            }
            None => {}
        }
        if let Some(new) = details {
            let known = self.details.and_then(|d| d.format);
            let format = new.format.or(known);
            self.details = Some(Details { format, ..new });
            // After a choice, this can still be about the time before.
            if !self.charset_is_chosen && new.charset != self.charset {
                self.charset = new.charset;
                self.navigate(|n| n.refresh());
                self.search_again();
            }
        }
        self.continue_going();
        // After the screen, which can be older than this.
        if let Some(saved) = saved {
            self.receive_saved(saved, cx);
        }
        // Replace estimated line numbers and colours once the scan has passed them.
        if !self.rows.is_empty()
            && let State::Open {
                index, navigator, ..
            } = &mut self.state
            && ((!(self.lines_exact && self.tokens_exact) && index.scanned() >= navigator.start())
                || (index.is_complete() && matches!(self.lines, Count::Estimate(_))))
        {
            let request = navigator.refresh();
            self.send(request);
        }
        cx.notify();
    }

    fn show(&mut self, viewport: &Viewport) {
        let State::Open {
            navigator, size, ..
        } = &mut self.state
        else {
            return;
        };
        let Some(next) = navigator.accept(viewport) else {
            return;
        };
        self.placeholders = false;
        *size = viewport.size;
        self.send(next);
        self.lines = viewport.lines;
        self.modified = viewport.modified;
        self.can_undo = viewport.can_undo;
        self.can_redo = viewport.can_redo;
        self.selected = viewport.selection.anchor != viewport.selection.head;
        self.caret_offset = viewport.selection.head;
        self.cursor_count = viewport.cursor_count;
        if let Some(cap) = viewport.cursor_cap_hit {
            self.note = Some(format!("stopped at {cap} cursors"));
        }
        self.charset = viewport.charset;
        self.read_error = None;
        self.lines_exact = viewport.lines_exact;
        self.language = viewport.language;
        self.tokens_exact = viewport.tokens_exact;
        if let Some(language) = viewport.lexer_too_slow
            && self.lexer_too_slow.is_none()
        {
            let name = language.name();
            self.note = Some(format!(
                "colours off: the {name} lexer was too slow on this file"
            ));
        }
        self.lexer_too_slow = viewport.lexer_too_slow;
        let rows = viewport
            .rows
            .iter()
            .map(|row| ShownRow {
                offset: row.offset,
                selected: row.selected.clone(),
                newline_selected: row.newline_selected,
                caret: row.caret,
                extra_selections: row.extra_selections.clone(),
                extra_carets: row.extra_carets.clone(),
                number: match row.line {
                    Some(n) if viewport.lines_exact => n.to_string().into(),
                    Some(n) => format!("~{n}").into(),
                    // A wrapped row needs no sign; a long line cut into rows does.
                    None if viewport.request.wrap.is_some() => "".into(),
                    None => "⋯".into(),
                },
                text: row.text.clone().into(),
                colors: colors(row),
                matches: row.matches.clone(),
                brackets: row.brackets.clone(),
                word_occurrences: row.word_occurrences.clone(),
                mark: row.mark.clone(),
                composed: None,
            })
            .collect();
        let old = std::mem::replace(&mut self.rows, rows);
        self.caret.follow_rows(&old, &self.rows);
    }

    fn send(&self, request: Option<Request>) {
        if let (Some(session), Some(request)) = (&self.session, request) {
            session.request(request);
        }
    }

    fn navigate(&mut self, go: impl FnOnce(&mut Navigator) -> Option<Request>) {
        if let State::Open { navigator, .. } = &mut self.state {
            let request = go(navigator);
            self.send(request);
        }
    }

    /// Columns that rows wrap at: what fits beside the gutter, with room for the caret
    /// after the last character. A space that hangs at the end of a row may go past the
    /// edge, where it is not seen. The gutter is measured for the number of lines in the
    /// file too, so that scrolling to longer line numbers does not wrap the rows again,
    /// and again back.
    ///
    /// Columns are measured with the font, not with `char_width`, which is rounded up:
    /// 200 columns of it are about 30 pixels wider than the text.
    fn wrap_columns(&self, shown_digits: Option<usize>, window: &Window) -> usize {
        let (Count::Exact(lines) | Count::Estimate(lines)) = self.lines;
        let digits = shown_digits
            .unwrap_or(1)
            .max(lines.max(1).ilog10() as usize + 1)
            .max(4);
        let Metrics { char_width, .. } = self.metrics;
        let gutter = char_width * digits as f32 + 20.;
        let text = f32::from(window.viewport_size().width) - gutter - SCROLLBAR_WIDTH;
        ((text - CARET_WIDTH) / self.advance(window)).floor() as usize
    }

    /// Width of one character of the font, as it is drawn.
    fn advance(&self, window: &Window) -> f32 {
        const SAMPLE: usize = 64;
        let sample = SharedString::from("0".repeat(SAMPLE));
        let width = f32::from(shape(&sample, self.metrics, window).width) / SAMPLE as f32;
        if width > 0. {
            width
        } else {
            self.metrics.char_width
        }
    }

    /// How far the text can move sideways. Unwrapped, until the end of the widest row
    /// is at the left edge. Wrapped, rows fit, so only as far as one is still wider than
    /// the window, measured with the font: a sideways touch of the fingers while
    /// scrolling down must not move text that fits.
    fn sideways_limit(&self, window: &Window) -> f32 {
        if !self.wrapping {
            let widest = self
                .rows
                .iter()
                .map(|row| width(&row.text, self.metrics))
                .fold(0., f32::max);
            return widest - self.metrics.char_width;
        }
        let room = f32::from(window.viewport_size().width - self.gutter) - SCROLLBAR_WIDTH;
        let widest = self
            .rows
            .iter()
            .map(|row| {
                let text = SharedString::from(row.text.trim_end().to_owned());
                f32::from(shape(&text, self.metrics, window).width)
            })
            .fold(0., f32::max);
        widest + CARET_WIDTH - room
    }

    fn scroll_sideways(&mut self, by: f32, window: &Window) {
        self.left = (self.left + by).min(self.sideways_limit(window)).max(0.);
    }

    /// Moves sideways so that the marked text is on the screen.
    fn show_mark_sideways(&mut self, text_width: f32, window: &Window) {
        let caret = self.rows.iter().find_map(|row| Some((row, row.caret?)));
        if let Some((row, caret)) = caret
            && self.rows.iter().all(|row| row.mark.is_none())
        {
            let x = f32::from(shape(&row.text, self.metrics, window).x_for_index(caret));
            let margin = self.metrics.caret_margin();
            if x <= text_width - margin && x < self.left + margin {
                self.left = 0.;
            } else if x < self.left + margin {
                self.left = x - margin;
            } else if x > self.left + text_width - margin {
                self.left = x - text_width + margin;
            }
            return;
        }
        let marked = self
            .rows
            .iter()
            .find_map(|row| Some((row, row.mark.as_ref()?)));
        let Some((row, mark)) = marked else { return };
        let m = self.metrics;
        let (from, to) = (
            width(&row.text[..mark.start], m),
            width(&row.text[..mark.end], m),
        );
        if from < self.left || to > self.left + text_width - m.char_width {
            let fits_at_start = to <= text_width - m.char_width;
            self.left = if fits_at_start {
                0.
            } else {
                from - text_width / 3.
            };
        }
    }

    /// Height of the area that shows the file.
    fn text_height(&self, window: &Window) -> f32 {
        let bar = self.bar.as_ref().map_or(0., |bar| BAR_HEIGHT * bar.rows());
        (f32::from(window.viewport_size().height) - self.top - STATUS_HEIGHT - bar).max(0.)
    }

    fn drag_to(&mut self, y: Pixels, window: &Window) {
        let height = self.text_height(window);
        let Some((_, length)) = self.thumb(height) else {
            return;
        };
        let free = (height - length).max(1.);
        let position = (f32::from(y) - self.top - length / 2.) / free;
        if self.following {
            self.follow_paused = position < 0.99;
        }
        self.navigate(|n| Some(n.jump_to_position(f64::from(position))));
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let command = modifiers.secondary(cx);
        let mac = cfg!(target_os = "macos");
        self.note = None;
        let direction = if modifiers.shift {
            Direction::Backward
        } else {
            Direction::Forward
        };
        match event.keystroke.key.as_str() {
            _ if self.question_key(&event.keystroke, cx) => {}
            _ if self.menu_key(&event.keystroke, cx) => {
                // A choice ends the visit to the status bar; Esc returns to its part.
                if self.menu.is_none() && event.keystroke.key != "escape" {
                    self.status_focus = None;
                }
            }
            _ if self.status_key(&event.keystroke, window, cx) => {}
            // AltGr on Windows types a character, which the system sends to the input
            // handler: Polish AltGr+C is ć, not the Alt+C below (ADR-0030).
            _ if event.prefer_character_input && self.takes_text() => return,
            "r" if modifiers.alt && (command || !mac) => self.toggle_regex(),
            "w" if modifiers.alt && (command || !mac) => self.toggle_whole_word(),
            "f" if command && modifiers.alt && mac => self.open_replace(),
            "h" if command && !mac => self.open_replace(),
            "r" if command => self.open_replace(),
            "f5" => self.ask_to_reload(cx),
            "s" if command && modifiers.shift => self.save_as(cx),
            "s" if command => self.save(cx),
            "escape" if self.cancel_saving() => {}
            "escape" if self.finder.replacing.is_some() => self.cancel(),
            "f" if command => self.open_bar(BarKind::Find),
            "g" if modifiers.control => self.open_bar(BarKind::GoTo),
            "l" if command && mac && !modifiers.shift => self.open_bar(BarKind::GoTo),
            "g" if command => self.find_next(direction),
            "f3" => self.find_next(direction),
            "c" if modifiers.alt && (command || !mac) => self.toggle_case(),
            "escape" if self.bar.is_none() && self.cursor_count > 1 => {
                self.perform(Action::ClearExtraCursors);
            }
            "escape" => self.cancel(),
            _ if self.bar_key(&event.keystroke, command, cx) => {}
            _ if self.text_key(&event.keystroke, cx) => {}
            _ => return,
        }
        // Tells the system that the key was used; macOS beeps otherwise.
        cx.stop_propagation();
        cx.notify();
    }

    fn on_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The text stays where it is under its menu, as under menus of the system. Closing
        // the menu instead would close it at once on a touchpad: fingers that rest on it or
        // leave it after a two-finger click send scroll events too, without any distance.
        if self.text_menu_is_open() {
            return;
        }
        let line_height = self.metrics.line_height;
        let delta = event.delta.pixel_delta(px(line_height));
        if delta.x != px(0.) {
            self.scroll_sideways(-f32::from(delta.x), window);
        }
        self.wheel -= f32::from(delta.y);
        let rows = (self.wheel / line_height).trunc();
        if rows != 0. {
            self.wheel -= rows * line_height;
            if self.following {
                if rows < 0. {
                    self.follow_paused = true;
                } else if let State::Open { navigator, .. } = &self.state
                    && navigator.position() >= 0.99
                {
                    self.follow_paused = false;
                }
            }
            self.navigate(|n| n.scroll(rows as i64));
        }
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button may have been released outside the window.
        self.dragging &= event.pressed_button == Some(MouseButton::Left);
        if event.pressed_button != Some(MouseButton::Left) {
            self.selecting = None;
        }
        if self.dragging {
            self.drag_to(event.position.y, window);
            cx.notify();
        } else if let Some(mode) = self.selecting {
            self.drag(event.position, mode, window);
            cx.notify();
        }
    }

    /// Until the next key.
    pub fn show_note(&mut self, note: String, cx: &mut Context<Self>) {
        self.note = Some(note);
        cx.notify();
    }

    fn failure(&self) -> Option<&String> {
        match &self.state {
            State::Failed(e) => Some(e),
            _ => self.read_error.as_ref().or(self.count_error.as_ref()),
        }
    }

    /// Whether the whole file is on the screen.
    fn fits(&self, navigator: &Navigator) -> bool {
        navigator.start() == 0 && self.rows.len() <= navigator.visible()
    }

    /// Distance of the scrollbar thumb from the top and its length, or `None` if everything
    /// fits.
    fn thumb(&self, height: f32) -> Option<(f32, f32)> {
        let State::Open { navigator, .. } = &self.state else {
            return None;
        };
        if self.fits(navigator) {
            return None;
        }
        // By lines and not by bytes, so that the length does not change while scrolling.
        let (Count::Exact(lines) | Count::Estimate(lines)) = self.lines;
        let share = navigator.visible() as f32 / lines.max(1) as f32;
        // Rows of long lines are not counted, so there can be more of them than lines.
        let length = (height * share.min(0.9)).max(THUMB_HEIGHT).min(height);
        Some((navigator.position() as f32 * (height - length), length))
    }
}

/// Set by `cargo xtask bench` to time startup and hand-off (docs/benchmarks.md §4.1,
/// §4.2): each tab prints one line on stdout once the frame with its first rows is on
/// the screen.
const REPORT_FRAMES: &str = "OTWORZ_REPORT_FRAMES";

fn report_first_content(name: &str, window: &mut Window) {
    static REPORT: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os(REPORT_FRAMES).is_some());
    if *REPORT {
        let name = name.to_owned();
        // Runs when the next frame starts, so this one has been presented.
        window.on_next_frame(move |_, _| {
            println!("first_content_frame {name}");
        });
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = Settings::get(cx);
        let theme = settings.theme(cx);
        self.metrics = settings.metrics();
        let Metrics {
            font_size,
            line_height,
            char_width,
        } = self.metrics;
        let height = self.text_height(window);
        self.navigate(|n| n.resize((height / line_height) as usize));
        self.watch_storage(cx);
        self.watch_moving_away(cx);
        self.fit_menu(f32::from(window.viewport_size().height));

        if !self.rows.is_empty() && !std::mem::replace(&mut self.shown_content, true) {
            report_first_content(&self.name, window);
        }
        let digits = self.rows.iter().map(|r| r.number.chars().count()).max();
        let gutter = px(char_width * digits.unwrap_or(1).max(4) as f32 + 20.);
        let wrap = settings
            .soft_wrap
            .then(|| self.wrap_columns(digits, window));
        if let State::Open { navigator, .. } = &mut self.state
            && let Some(request) = navigator.set_wrap(wrap)
        {
            if wrap.is_some() {
                // Rows fit now.
                self.left = 0.;
            }
            self.send(Some(request));
        }
        if let State::Open { navigator, .. } = &mut self.state
            && let Some(request) = navigator.set_tab_width(settings.tab_width)
        {
            self.send(Some(request));
        }
        if let State::Open { navigator, .. } = &mut self.state
            && let Some(request) = navigator.set_show_whitespace(settings.show_whitespace)
        {
            self.send(Some(request));
        }
        self.wrapping = wrap.is_some();
        let arrived =
            matches!(&self.state, State::Open { navigator, .. } if !navigator.is_waiting());
        if arrived && std::mem::take(&mut self.bring_into_view) {
            let width = f32::from(window.viewport_size().width - gutter) - SCROLLBAR_WIDTH;
            self.show_mark_sideways(width, window);
        }
        self.gutter = gutter;
        let left = px(-self.left);
        let caret = self.shown_rows().enumerate().find_map(|(i, row)| {
            let x = shape(&row.text, self.metrics, window).x_for_index(row.caret?);
            Some((f32::from(x), i as f32))
        });
        let caret = self.animate_caret(caret, window, cx);
        let caret = caret.map(|((x, row), grown, opacity)| {
            // While it pulses, it grows around its place, as in Fleet.
            let width = CARET_WIDTH + CARET_GROWTH.0 * grown;
            let taller = CARET_GROWTH.1 * grown;
            div()
                .absolute()
                .top(px(row * line_height - taller / 2.))
                .left(px((x - width / 2.).max(0.) - self.left))
                .w(px(width))
                .h(px(line_height + taller))
                .rounded(px(width / 4.))
                .bg(rgb(theme.caret))
                .opacity(opacity)
        });
        let now = cx.background_executor().now();
        let placeholders = self.placeholders.then(|| {
            let visible = match &self.state {
                State::Open { navigator, .. } => navigator.visible(),
                _ => 0,
            };
            (0..visible).map(|i| {
                // Lengths that vary like those of text, the same in every frame.
                let columns = 24 + (i * 37) % 47;
                div()
                    .h(px(line_height))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(div().w(gutter).flex_none())
                    .child(
                        div()
                            .w(px(columns as f32 * char_width))
                            .h(px(line_height * 0.45))
                            .rounded_sm()
                            .bg(rgb(theme.line_number))
                            .opacity(0.3),
                    )
                    .into_any_element()
            })
        });
        let rows = self.shown_rows().filter(|_| !self.placeholders).map(|row| {
            let number = div()
                .w(gutter)
                .flex_none()
                .flex()
                .justify_end()
                .pr_3()
                .text_color(rgb(theme.line_number))
                .child(row.number.clone());
            let needs_shape = !row.selected.is_empty()
                || row.newline_selected
                || !row.extra_selections.is_empty()
                || !row.extra_carets.is_empty();
            let shaped = needs_shape.then(|| shape(&row.text, self.metrics, window));
            let x = |index: usize| shaped.as_ref().map_or(px(0.), |s| s.x_for_index(index));
            let selection = (!row.selected.is_empty() || row.newline_selected).then(|| {
                let line_end = if row.newline_selected { char_width } else { 0. };
                let from = x(row.selected.start);
                div()
                    .absolute()
                    .top_0()
                    .left(from)
                    .w(x(row.selected.end) - from + px(line_end))
                    .h_full()
                    .bg(rgb(theme.selection))
            });
            let extra_selections = row.extra_selections.iter().map(|r| {
                let from = x(r.start);
                div()
                    .absolute()
                    .top_0()
                    .left(from)
                    .w(x(r.end) - from)
                    .h_full()
                    .bg(rgb(theme.selection))
            });
            let extra_carets = row.extra_carets.iter().map(|&at| {
                let pos = f32::from(x(at));
                div()
                    .absolute()
                    .top_0()
                    .left(px((pos - CARET_WIDTH / 2.).max(0.)))
                    .w(px(CARET_WIDTH))
                    .h_full()
                    .bg(rgb(theme.caret))
            });
            let text = div()
                .ml(left)
                .relative()
                .children(selection)
                .children(extra_selections)
                .child(row.styled(theme, self.caret.appearing(&row, now)))
                .children(extra_carets);
            div()
                .h(px(line_height))
                .flex_none()
                .flex()
                .whitespace_nowrap()
                .when(row.mark.is_some(), |d| d.bg(rgb(theme.marked_row)))
                .when(row.mark.is_none() && row.caret.is_some(), |d| {
                    d.bg(rgb(theme.current_line))
                })
                .child(number)
                .child(div().flex_1().overflow_hidden().child(text))
        });
        let scrollbar = div()
            .w(px(SCROLLBAR_WIDTH))
            .h_full()
            .flex_none()
            .relative()
            .bg(rgb(theme.track))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    this.dragging = true;
                    this.drag_to(event.position.y, window);
                    cx.notify();
                }),
            )
            .children(self.thumb(height).map(|(top, length)| {
                div()
                    .absolute()
                    .top(px(top))
                    .left_0()
                    .w_full()
                    .h(px(length))
                    .bg(rgb(theme.thumb))
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme.background))
            .text_color(rgb(theme.text))
            .font_family(FONT)
            .text_size(px(font_size))
            .line_height(px(line_height))
            .track_focus(&self.focus)
            .child(self.render_input(cx))
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(Self::on_wheel))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .relative()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("editor")
                            .role(Role::MultilineTextInput)
                            .aria_label(self.name.clone())
                            .flex_1()
                            .relative()
                            .overflow_hidden()
                            .cursor_text()
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_text_mouse_down))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(Self::on_text_right_mouse_down),
                            )
                            .children(rows.map(IntoElement::into_any_element))
                            .children(placeholders.into_iter().flatten())
                            // Above all rows, because it moves between them.
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(gutter)
                                    .right_0()
                                    .overflow_hidden()
                                    .children(caret.filter(|_| !self.placeholders)),
                            ),
                    )
                    .child(scrollbar)
                    .children(self.render_question(cx))
                    .children(
                        self.text_menu_is_open()
                            .then(|| self.render_menu(cx))
                            .flatten(),
                    ),
            )
            .children(self.render_bar(cx))
            .child(self.render_status(window, cx))
    }
}

/// Approximate width of `text`. Characters outside ASCII can be two columns wide.
fn width(text: &str, metrics: Metrics) -> f32 {
    let columns: usize = text.chars().map(otworz_editor::columns).sum();
    columns as f32 * metrics.char_width
}

/// One screen minus a row, so the reader keeps their place.
fn page(navigator: &Navigator) -> i64 {
    (navigator.visible() as i64 - 1).max(1)
}

fn format_percent(part: u64, whole: u64) -> String {
    format!("{:.0}%", 100. * part as f64 / whole.max(1) as f64)
}

fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut value = n as f64 / 1000.;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

// Two attributes: clippy.toml allows unwrap only under a plain `cfg(test)`.
#[cfg(test)]
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod tests;

/// What the user is told about changes that a crash left (ADR-0025).
fn recovery_note(recovery: Recovery) -> String {
    const BEFORE: &str = "unsaved changes from before Otworz stopped unexpectedly";
    match recovery {
        Recovery::Applied => format!("{BEFORE} are back"),
        Recovery::Refused { journal, .. } => format!(
            "{BEFORE} are not applied, because the file has changed since. They are kept in {}",
            journal.display()
        ),
        Recovery::Failed(e) => format!("{BEFORE} could not be brought back: {e}"),
    }
}

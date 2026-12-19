//! The UI-thread half of viewing: turns scrolling and jumps into viewport requests.
//!
//! Scrolling is relative to the screen being shown, so at most one scroll request is
//! outstanding and further scrolling is added up until its reply arrives. A jump
//! replaces whatever is outstanding.

use std::ops::Range;
use std::sync::Arc;

use otworz_search::{Direction, Needle};
use otworz_text::display::DEFAULT_TAB_WIDTH;

use crate::Position;
use crate::edit::Selection;
use crate::view::{Request, Target, Viewport};

#[derive(Debug)]
pub struct Navigator {
    size: u64,
    visible: usize,
    /// Columns that rows wrap at, or `None` (ADR-0033).
    wrap: Option<usize>,
    /// Columns per tab stop (FR-EDIT-8).
    tab_width: u8,
    /// Show spaces, tabs and line endings as visible marks (FR-VIEW-10).
    show_whitespace: bool,
    /// First byte of the screen being shown.
    start: u64,
    /// First byte after the rows that are completely visible.
    end: u64,
    generation: u64,
    waiting: bool,
    /// The outstanding request goes to the mark.
    going: bool,
    /// Rows scrolled since the outstanding request was sent.
    pending: i64,
    /// What the outstanding request asked for is not what is wanted now.
    stale: bool,
    /// The outstanding request is for another part of the file than the screen shown.
    away: bool,
    needle: Option<Arc<Needle>>,
    mark: Option<Range<u64>>,
    caret: Selection,
}

impl Navigator {
    #[must_use]
    pub fn new(size: u64, visible: usize) -> Self {
        Self {
            size,
            visible: visible.max(1),
            wrap: None,
            tab_width: DEFAULT_TAB_WIDTH as u8,
            show_whitespace: false,
            start: 0,
            end: 0,
            generation: 0,
            waiting: false,
            going: false,
            pending: 0,
            stale: false,
            away: false,
            needle: None,
            mark: None,
            caret: Selection::default(),
        }
    }

    #[must_use]
    pub fn visible(&self) -> usize {
        self.visible
    }

    /// Whether a request is outstanding.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Whether what is shown is about to be replaced by another part of the file: a
    /// jump, a position, or at least a screen of scrolling is outstanding. The rows shown
    /// are then not what the user asked to see (FR-VIEW-8).
    #[must_use]
    pub fn is_moving_away(&self) -> bool {
        self.waiting && (self.away || self.pending.unsigned_abs() >= self.visible as u64)
    }

    /// Identifies the outstanding request.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// First byte on screen.
    #[must_use]
    pub fn start(&self) -> u64 {
        self.start
    }

    /// How far the user has scrolled, for the scrollbar: 0 at the start of the file, and 1
    /// when the last row is on the screen.
    #[must_use]
    pub fn position(&self) -> f64 {
        if self.start == 0 {
            0.
        } else {
            (self.start as f64 / self.furthest().max(1) as f64).min(1.)
        }
    }

    /// The opposite of [`position`](Self::position).
    #[must_use]
    pub fn jump_to_position(&mut self, position: f64) -> Request {
        if position >= 1. {
            self.end()
        } else {
            self.jump((position.max(0.) * self.furthest() as f64) as u64)
        }
    }

    /// About where the last screen starts, if it has as many bytes as this one.
    fn furthest(&self) -> u64 {
        self.size
            .saturating_sub(self.end.saturating_sub(self.start))
    }

    /// The position the user went to last, or the current match.
    #[must_use]
    pub fn mark(&self) -> Option<&Range<u64>> {
        self.mark.as_ref()
    }

    /// Where to look for the next match. The mark acts as the cursor, until the user
    /// scrolls away from it; then it is the top of the screen.
    #[must_use]
    pub fn search_from(&self, direction: Direction) -> u64 {
        let in_view = |m: &&Range<u64>| m.start >= self.start && m.start < self.end;
        match &self.mark.as_ref().filter(|m| self.going || in_view(m)) {
            None if in_view(&&self.caret.range()) => match direction {
                Direction::Forward => self.caret.range().end,
                Direction::Backward => self.caret.range().start,
            },
            None => self.start,
            Some(mark) => match direction {
                Direction::Forward => mark.end,
                Direction::Backward => mark.start,
            },
        }
    }

    #[must_use]
    pub fn jump(&mut self, offset: u64) -> Request {
        self.request_rows(offset, 0)
    }

    /// Shows and marks a position. See [`Target::Position`] for lines.
    #[must_use]
    pub fn go_to(&mut self, position: Position) -> Request {
        self.mark = None;
        self.request(Target::Position(position))
    }

    /// Marks a match, and moves to it only if it is not on the screen already.
    #[must_use]
    pub fn show_match(&mut self, found: Range<u64>) -> Option<Request> {
        if self.waiting || found.start < self.start || found.end > self.end {
            // Known already, so that the next search can start from it.
            let request = self.go_to(Position::Match(found.clone()));
            self.mark = Some(found);
            return Some(request);
        }
        self.mark = Some(found);
        self.refresh()
    }

    #[must_use]
    pub fn unmark(&mut self) -> Option<Request> {
        self.mark.take().and_then(|_| self.refresh())
    }

    /// Shows the caret after the user did something to the document.
    #[must_use]
    pub fn follow_caret(&mut self) -> Request {
        self.mark = None;
        self.request(Target::Caret { anchor: self.start })
    }

    /// The same, for a caret that is going off the screen: to the start or the end of
    /// the file, or a page away.
    #[must_use]
    pub fn follow_caret_away(&mut self) -> Request {
        let request = self.follow_caret();
        self.away = true;
        request
    }

    /// Changes what is highlighted.
    #[must_use]
    pub fn highlight(&mut self, needle: Option<Arc<Needle>>) -> Option<Request> {
        if needle == self.needle {
            return None;
        }
        self.needle = needle;
        self.refresh()
    }

    /// Shows the end of the file, with the last row at the bottom.
    #[must_use]
    pub fn end(&mut self) -> Request {
        self.request_rows(self.size, 1 - self.visible as i64)
    }

    #[must_use]
    pub fn scroll(&mut self, rows: i64) -> Option<Request> {
        self.pending = self.pending.saturating_add(rows);
        self.flush()
    }

    /// Asks for the same screen again, because something about it changed. While a
    /// request is outstanding, [`accept`](Self::accept) does it.
    #[must_use]
    pub fn refresh(&mut self) -> Option<Request> {
        if self.waiting {
            self.stale = true;
            return None;
        }
        Some(self.request_rows(self.start, self.pending))
    }

    #[must_use]
    pub fn resize(&mut self, visible: usize) -> Option<Request> {
        let visible = visible.max(1);
        if visible == self.visible {
            return None;
        }
        self.visible = visible;
        let caret = self.caret.head;
        if !self.waiting && (self.start..self.end).contains(&caret) {
            // Opening a bar below the text must not cover the caret.
            return Some(self.request(Target::Caret { anchor: self.start }));
        }
        self.refresh()
    }

    /// Wraps rows at `wrap` columns, or stops wrapping them. The screen keeps its first
    /// byte, and the caret, if it was on the screen, stays on it.
    #[must_use]
    pub fn set_wrap(&mut self, wrap: Option<usize>) -> Option<Request> {
        if wrap == self.wrap {
            return None;
        }
        self.wrap = wrap;
        let caret = self.caret.head;
        if !self.waiting && (self.start..self.end).contains(&caret) {
            return Some(self.request(Target::Caret { anchor: self.start }));
        }
        self.refresh()
    }

    /// Changes the columns per tab stop (FR-EDIT-8).
    #[must_use]
    pub fn set_tab_width(&mut self, tab_width: u8) -> Option<Request> {
        let tab_width = tab_width.max(1);
        if tab_width == self.tab_width {
            return None;
        }
        self.tab_width = tab_width;
        self.refresh()
    }

    /// Shows or hides visible marks for whitespace (FR-VIEW-10).
    #[must_use]
    pub fn set_show_whitespace(&mut self, show: bool) -> Option<Request> {
        if show == self.show_whitespace {
            return None;
        }
        self.show_whitespace = show;
        self.refresh()
    }

    /// Handles a reply. `None` means it is outdated and must not be shown. Otherwise
    /// show it, and send the follow-up request if there is one.
    #[must_use]
    pub fn accept(&mut self, viewport: &Viewport) -> Option<Option<Request>> {
        if viewport.request.generation != self.generation {
            return None;
        }
        self.waiting = false;
        self.going = false;
        self.start = viewport.start;
        self.end = viewport.end;
        self.size = viewport.size;
        self.caret = viewport.selection;
        if matches!(viewport.request.target, Target::Position(_)) {
            self.mark.clone_from(&viewport.mark);
        }
        Some(if self.stale {
            self.refresh()
        } else {
            self.flush()
        })
    }

    /// The outstanding request failed. The screen stays, and the user can try again.
    pub fn failed(&mut self) {
        self.waiting = false;
        self.going = false;
        self.pending = 0;
        self.stale = false;
    }

    fn flush(&mut self) -> Option<Request> {
        (!self.waiting && self.pending != 0).then(|| self.request_rows(self.start, self.pending))
    }

    fn request_rows(&mut self, anchor: u64, delta: i64) -> Request {
        self.request(Target::Rows { anchor, delta })
    }

    fn request(&mut self, target: Target) -> Request {
        self.away = match target {
            Target::Rows { anchor, delta } => {
                !(self.start..=self.end).contains(&anchor)
                    || delta.unsigned_abs() >= self.visible as u64
            }
            Target::Position(_) => true,
            // The caret is on the screen, or next to it.
            Target::Caret { .. } => false,
        };
        self.generation += 1;
        self.waiting = true;
        self.going = matches!(target, Target::Position(_));
        self.pending = 0;
        self.stale = false;
        Request {
            generation: self.generation,
            target,
            visible: self.visible,
            wrap: self.wrap,
            tab_width: self.tab_width,
            show_whitespace: self.show_whitespace,
            needle: self.needle.clone(),
            mark: self.mark.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otworz_text::charset::Charset;

    /// Pretends that rows are 10 bytes long.
    fn reply(request: Request, start: u64) -> Viewport {
        let mark = match &request.target {
            Target::Position(Position::Match(found)) => Some(found.clone()),
            _ => request.mark.clone(),
        };
        Viewport {
            start,
            end: start + 10 * request.visible as u64,
            rows: Vec::new(),
            lines_exact: true,
            language: None,
            tokens_exact: true,
            lexer_too_slow: None,
            size: 1000,
            lines: crate::Count::Exact(100),
            modified: false,
            can_undo: false,
            can_redo: false,
            selection: Selection::default(),
            cursor_count: 1,
            cursor_cap_hit: None,
            charset: otworz_text::charset::Charset::default(),
            mark,
            request,
        }
    }

    fn rows(request: &Request) -> (u64, i64) {
        match request.target {
            Target::Rows { anchor, delta } => (anchor, delta),
            Target::Position(_) | Target::Caret { .. } => {
                panic!("not a request for rows: {request:?}")
            }
        }
    }

    #[test]
    fn scrolling_while_waiting_is_not_lost() {
        let mut nav = Navigator::new(1000, 10);
        let first = nav.scroll(3).unwrap();
        assert_eq!(rows(&first), (0, 3));
        assert_eq!(nav.scroll(2), None);
        assert_eq!(nav.scroll(4), None);
        let next = nav.accept(&reply(first, 30)).unwrap().unwrap();
        assert_eq!(rows(&next), (30, 6));
        assert_eq!(nav.accept(&reply(next, 90)), Some(None));
    }

    #[test]
    fn a_jump_replaces_what_is_outstanding() {
        let mut nav = Navigator::new(1000, 10);
        let scroll = nav.scroll(3).unwrap();
        assert_eq!(nav.scroll(5), None);
        let jump = nav.jump(500);
        assert_eq!(rows(&jump), (500, 0));
        assert_eq!(nav.accept(&reply(scroll, 30)), None, "outdated");
        assert_eq!(nav.accept(&reply(jump, 490)), Some(None));
        assert_eq!(nav.position(), 490. / 900.);
        let end = nav.end();
        assert_eq!(nav.accept(&reply(end, 900)), Some(None));
        assert_eq!(nav.position(), 1., "at the bottom");
        assert_eq!(rows(&nav.jump_to_position(0.5)), (450, 0));
        assert_eq!(rows(&nav.jump_to_position(1.)), (1000, -9));
    }

    // covers: FR-VIEW-8
    #[test]
    fn only_another_part_of_the_file_counts_as_moving_away() {
        let mut nav = Navigator::new(1000, 10);
        let first = nav.jump(0);
        assert_eq!(nav.accept(&reply(first, 0)), Some(None));
        assert!(!nav.is_moving_away(), "nothing is outstanding");
        let near = nav.scroll(3).unwrap();
        assert!(!nav.is_moving_away(), "a few rows");
        assert_eq!(nav.scroll(9), None);
        assert!(!nav.is_moving_away(), "less than a screen");
        assert_eq!(nav.scroll(1), None);
        assert!(nav.is_moving_away(), "a screen of rows piled up");
        let next = nav.accept(&reply(near, 30)).unwrap().unwrap();
        assert!(nav.is_moving_away());
        assert_eq!(nav.accept(&reply(next, 120)), Some(None));
        let _ = nav.follow_caret();
        assert!(!nav.is_moving_away(), "the caret is here");
        let _ = nav.follow_caret_away();
        assert!(nav.is_moving_away(), "the caret goes to the end");
        let far = nav.jump(700);
        assert!(nav.is_moving_away());
        assert_eq!(nav.accept(&reply(far, 700)), Some(None));
        let _ = nav.go_to(Position::Byte(0));
        assert!(nav.is_moving_away());
        nav.failed();
        assert!(!nav.is_moving_away());
    }

    #[test]
    fn resizing_while_waiting_asks_again() {
        let mut nav = Navigator::new(1000, 10);
        let first = nav.jump(0);
        assert_eq!(nav.resize(20), None);
        let again = nav.accept(&reply(first, 0)).unwrap().unwrap();
        assert_eq!((rows(&again), again.visible), ((0, 0), 20));
        assert_eq!(nav.accept(&reply(again, 0)), Some(None));
    }

    #[test]
    fn a_failure_does_not_block_later_requests() {
        let mut nav = Navigator::new(1000, 10);
        let _ = nav.scroll(3);
        nav.failed();
        assert!(nav.scroll(1).is_some());
    }

    // covers: FR-FIND-1
    #[test]
    fn a_visible_match_is_marked_without_moving() {
        let mut nav = Navigator::new(1000, 10);
        let first = nav.jump(200);
        assert_eq!(nav.accept(&reply(first, 200)), Some(None));
        let here = nav.show_match(250..253).unwrap();
        assert_eq!((rows(&here), here.mark.clone()), ((200, 0), Some(250..253)));
        assert_eq!(nav.accept(&reply(here, 200)), Some(None));

        let far = nav.show_match(700..703).unwrap();
        assert_eq!(far.target, Target::Position(Position::Match(700..703)));
        // The next search starts from the match, even before it is on the screen.
        assert_eq!(nav.search_from(Direction::Forward), 703);
        assert_eq!(nav.accept(&reply(far, 670)), Some(None));
        assert_eq!(nav.mark(), Some(&(700..703)));
        assert_eq!(nav.search_from(Direction::Forward), 703);
        assert_eq!(nav.search_from(Direction::Backward), 700);

        // After scrolling away, it starts from what is on the screen.
        let away = nav.jump(0);
        assert_eq!(away.mark, Some(700..703));
        assert_eq!(nav.accept(&reply(away, 0)), Some(None));
        assert_eq!(nav.search_from(Direction::Forward), 0);
    }

    #[test]
    fn highlighting_while_waiting_asks_again() {
        let mut nav = Navigator::new(1000, 10);
        let needle = Some(Arc::new(Needle::new("x", true, Charset::Utf8).unwrap()));
        let first = nav.jump(0);
        assert_eq!(nav.highlight(needle.clone()), None);
        let again = nav.accept(&reply(first, 0)).unwrap().unwrap();
        assert_eq!(again.needle, needle);
        assert_eq!(nav.accept(&reply(again, 0)), Some(None));
        assert_eq!(nav.highlight(needle), None, "no change");
    }
}

//! Keys and mouse for the caret, the selection and changing text.

use gpui::{
    App, ClipboardItem, Context, Global, Keystroke, MouseDownEvent, Pixels, Point, ShapedLine,
    SharedString, TextRun, Window, font, px, rgb,
};
use otworz_editor::{Action, Copied, Direction, Motion, Search, SearchCommand, SelectMode};

use super::bar::BarKind;
use super::menu::Command;
use super::{FONT, Pane, State, page};
use crate::settings::{Metrics, Settings};

/// The last text copied or cut as a whole line with nothing selected (FR-EDIT-10).
#[derive(Default)]
struct LineClipboard(Option<String>);

impl Global for LineClipboard {}

/// Larger texts are not pasted (FR-EDIT-4).
const MAX_PASTE: usize = 64 << 20;

const MAC: bool = cfg!(target_os = "macos");

impl Pane {
    /// A key for the text. Returns whether it was used.
    pub(super) fn text_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let modifiers = key.modifiers;
        let command = modifiers.secondary(cx);
        let settings = Settings::get(cx);
        let action = match key.key.as_str() {
            "a" if command => Action::SelectAll,
            "c" if command => Action::Copy,
            "x" if command => Action::Cut,
            "v" if command => match self.paste(cx) {
                Some(action) => action,
                None => return true,
            },
            "z" if command && modifiers.shift => Action::Redo,
            "z" if command => Action::Undo,
            "y" if command && !MAC => Action::Redo,
            "d" if command && modifiers.shift && !modifiers.alt => Action::AddNextOccurrence,
            "d" if command && !modifiers.shift && !modifiers.alt => Action::DuplicateLines,
            "l" if command && modifiers.shift && !modifiers.alt => Action::SelectAllOccurrences,
            "k" if command && modifiers.shift && !modifiers.alt => Action::DeleteLines,
            "/" if command && !modifiers.shift && !modifiers.alt => Action::ToggleComment,
            "up" if modifiers.alt && command && !modifiers.shift => Action::AddCursorAbove,
            "down" if modifiers.alt && command && !modifiers.shift => Action::AddCursorBelow,
            "up" if modifiers.alt && !command && !modifiers.control && !modifiers.shift => {
                Action::MoveLinesUp
            }
            "down" if modifiers.alt && !command && !modifiers.control && !modifiers.shift => {
                Action::MoveLinesDown
            }
            "enter" => Action::Newline,
            "tab" if modifiers.shift && !command && !modifiers.alt && !modifiers.control => {
                Action::Outdent {
                    tab_width: settings.tab_width,
                }
            }
            "tab" if !modifiers.modified() => Action::Indent {
                tab_width: settings.tab_width,
                spaces: settings.indent_with_spaces,
            },
            _ => match self.motion(key, command) {
                Some(Motion::Left) if key.key == "backspace" => Action::Delete(Motion::Left),
                Some(Motion::Right) if key.key == "delete" => Action::Delete(Motion::Right),
                Some(motion) if matches!(key.key.as_str(), "backspace" | "delete") => {
                    Action::Delete(motion)
                }
                Some(motion) => Action::Move {
                    motion,
                    extend: modifiers.shift,
                },
                // Characters, also with Option on macOS and AltGr elsewhere, are left to
                // the system, which types them through the input handler (`input.rs`).
                // Only it knows whether a key is a dead key or goes to an input method;
                // typing `key_char` here would type the accent of a dead key at once.
                None => return false,
            },
        };
        self.perform(action);
        true
    }

    /// What the clipboard holds, to paste. `None` if there is nothing to paste.
    fn paste(&mut self, cx: &App) -> Option<Action> {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        let text = text.filter(|text| !text.is_empty())?;
        if text.len() > MAX_PASTE {
            self.note = Some("the clipboard is too large to paste".to_owned());
            return None;
        }
        let whole_line = !self.selected
            && cx
                .try_global::<LineClipboard>()
                .and_then(|c| c.0.as_deref())
                == Some(text.as_str());
        Some(if whole_line {
            Action::PasteLine(text)
        } else {
            Action::Paste(text)
        })
    }

    /// An item of a menu: the same as its key.
    pub fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.bar_is_focused() && command.edits_text() {
            self.bar_command(command, cx);
            return cx.notify();
        }
        let action = match command {
            Command::Cut => Action::Cut,
            Command::Copy => Action::Copy,
            Command::SelectAll => Action::SelectAll,
            Command::Undo => Action::Undo,
            Command::Redo => Action::Redo,
            Command::DuplicateLines => Action::DuplicateLines,
            Command::DeleteLines => Action::DeleteLines,
            Command::MoveLinesUp => Action::MoveLinesUp,
            Command::MoveLinesDown => Action::MoveLinesDown,
            Command::ToggleComment => Action::ToggleComment,
            Command::AddCursorAbove => Action::AddCursorAbove,
            Command::AddCursorBelow => Action::AddCursorBelow,
            Command::AddNextOccurrence => Action::AddNextOccurrence,
            Command::SelectAllOccurrences => Action::SelectAllOccurrences,
            Command::ConvertToLf => return self.convert(otworz_editor::Conversion::ToLf, cx),
            Command::ConvertToCrLf => return self.convert(otworz_editor::Conversion::ToCrLf, cx),
            Command::ConvertToUtf8 => {
                if self.charset != otworz_editor::Charset::Utf8 {
                    return self.convert(otworz_editor::Conversion::ToUtf8(self.charset), cx);
                }
                return cx.notify();
            }
            Command::FollowTail => return self.toggle_follow(cx),
            Command::Paste => match self.paste(cx) {
                Some(action) => action,
                None => return cx.notify(),
            },
            Command::Find => return self.open_bar(BarKind::Find),
            Command::Replace => return self.open_replace(),
            // Opens the find bar if nothing was searched for yet.
            Command::FindNext => return self.find_next(Direction::Forward),
            Command::FindPrevious => return self.find_next(Direction::Backward),
            Command::Save => return self.save(cx),
            Command::SaveAs => return self.save_as(cx),
        };
        self.perform(action);
        cx.notify();
    }

    /// Whether a command would do something now, for menus: Undo and Redo need a step,
    /// Cut and Copy a selection, and all of them an open file. In the find bar, there
    /// is no undo, and the selection is all of its text.
    pub fn can(&self, command: Command) -> bool {
        if let Some(bar) = self.bar.as_ref().filter(|bar| bar.focused)
            && command.edits_text()
        {
            return match command {
                Command::Cut | Command::Copy => bar.field.is_selected(),
                Command::Undo | Command::Redo => false,
                _ => true,
            };
        }
        let State::Open { size, .. } = self.state else {
            return false;
        };
        match command {
            Command::Undo => self.can_undo,
            Command::Redo => self.can_redo,
            Command::Cut | Command::Copy => self.selected || size > 0,
            Command::ConvertToUtf8 => self.charset != otworz_editor::Charset::Utf8,
            Command::FollowTail => !self.untitled,
            Command::ConvertToLf
            | Command::ConvertToCrLf
            | Command::Paste
            | Command::SelectAll
            | Command::DuplicateLines
            | Command::DeleteLines
            | Command::MoveLinesUp
            | Command::MoveLinesDown
            | Command::ToggleComment
            | Command::AddCursorAbove
            | Command::AddCursorBelow
            | Command::AddNextOccurrence
            | Command::SelectAllOccurrences
            | Command::Find
            | Command::Replace
            | Command::FindNext
            | Command::FindPrevious
            | Command::Save
            | Command::SaveAs => true,
        }
    }

    /// What an arrow key moves over, and what Backspace and Delete delete.
    fn motion(&self, key: &Keystroke, command: bool) -> Option<Motion> {
        let word = if MAC {
            key.modifiers.alt
        } else {
            key.modifiers.control
        };
        let line = MAC && command;
        let rows = match &self.state {
            State::Open { navigator, .. } => page(navigator),
            _ => 1,
        };
        Some(match key.key.as_str() {
            "left" | "backspace" if line => Motion::RowStart,
            "right" | "delete" if line => Motion::RowEnd,
            "left" | "backspace" if word => Motion::WordLeft,
            "right" | "delete" if word => Motion::WordRight,
            "left" | "backspace" => Motion::Left,
            "right" | "delete" => Motion::Right,
            "home" | "up" if command => Motion::DocumentStart,
            "end" | "down" if command => Motion::DocumentEnd,
            "home" => Motion::RowStart,
            "end" => Motion::RowEnd,
            // Standard macOS Emacs-style line navigation (FR-UI-4).
            "a" if MAC && key.modifiers.control && !command && !key.modifiers.alt => {
                Motion::RowStart
            }
            "e" if MAC && key.modifiers.control && !command && !key.modifiers.alt => Motion::RowEnd,
            "up" => Motion::Rows(-1),
            "down" => Motion::Rows(1),
            "pageup" => Motion::Rows(-rows),
            "pagedown" => Motion::Rows(rows),
            _ => return None,
        })
    }

    /// Returns whether it was sent to the document.
    pub(super) fn perform(&mut self, action: Action) -> bool {
        let (Some(session), State::Open { navigator, .. }) = (&self.session, &mut self.state)
        else {
            return false;
        };
        let edits = action.edits();
        if edits && self.saving.is_some() {
            self.note = Some("saving, please wait before editing".to_owned());
            return false;
        }
        if edits && self.finder.replacing.is_some() {
            self.note = Some("replacing all matches: wait, or press Escape to stop".to_owned());
            return false;
        }
        let far = match &action {
            Action::Move { motion, .. } => match motion {
                Motion::DocumentStart | Motion::DocumentEnd => true,
                Motion::Rows(rows) => rows.unsigned_abs() >= page(navigator).unsigned_abs(),
                _ => false,
            },
            _ => false,
        };
        let show = (!matches!(action, Action::Copy | Action::ReadSelection)).then(|| {
            if far {
                navigator.follow_caret_away()
            } else {
                navigator.follow_caret()
            }
        });
        self.going_to = None;
        self.bring_into_view = true;
        self.caret.act(matches!(action, Action::Type(_)), edits);
        if !session.act(action, show) {
            self.note = Some("the storage does not answer, the last key was ignored".to_owned());
            return false;
        }
        if edits {
            self.document_changed();
        }
        true
    }

    /// After the document was changed.
    pub(super) fn document_changed(&mut self) {
        // The answer will tell. Until then, do not close without asking.
        self.modified = true;
        self.discarded = false;
        // Matches found so far are at other positions now.
        if let (Some(session), Some(old)) = (&self.session, &self.finder.search) {
            let search = Search::again(old);
            session.search(SearchCommand {
                search: Some(search.clone()),
                find: None,
            });
            self.finder.search = Some(search);
            self.finder.waiting = None;
        }
    }

    pub(super) fn copied(copied: Copied, cx: &mut App) {
        cx.set_global(LineClipboard(
            copied.whole_line.then(|| copied.text.clone()),
        ));
        cx.write_to_clipboard(ClipboardItem::new_string(copied.text));
    }

    pub(super) fn on_text_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note = None;
        self.unfocus_bar();
        self.status_focus = None;
        if event.click_count >= 3 {
            self.selecting = Some(SelectMode::Line);
            self.click(event.position, false, window);
            self.perform(Action::SelectLine);
        } else if event.click_count == 2 {
            self.selecting = Some(SelectMode::Word);
            self.click(event.position, false, window);
            self.perform(Action::SelectWord);
        } else {
            self.selecting = Some(SelectMode::Char);
            self.click(event.position, event.modifiers.shift, window);
        }
        cx.notify();
    }

    /// Extends the selection while dragging, by character, word or line (FR-EDIT-11).
    pub(super) fn drag(&mut self, at: Point<Pixels>, mode: SelectMode, window: &Window) {
        let y = f32::from(at.y) - self.top;
        let height = self.text_height(window);
        if y < 0. || y > height {
            let motion = Motion::Rows(if y < 0. { -1 } else { 1 });
            self.perform(Action::Move {
                motion,
                extend: true,
            });
            return;
        }
        let Some((row, text)) = self.hit(at, window) else {
            return;
        };
        self.perform(Action::Drag {
            row: self.rows[row].offset,
            text,
            mode,
        });
    }

    /// Opens the menu of the text. A click outside the selection puts the caret there
    /// first, as in other editors; one inside keeps the selection for Cut and Copy.
    pub(super) fn on_text_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.state, State::Open { .. }) {
            return;
        }
        self.note = None;
        self.unfocus_bar();
        let selected = self.hit(event.position, window).is_some_and(|(row, text)| {
            let row = &self.rows[row];
            let any = !row.selected.is_empty() || row.newline_selected;
            any && (row.selected.start..=row.selected.end).contains(&text)
        });
        if !selected {
            self.click(event.position, false, window);
        }
        self.open_text_menu(event.position, selected);
        cx.notify();
    }

    /// Puts the caret at a point of the window, or moves it by a row if the point is
    /// above or below the text.
    pub(super) fn click(&mut self, at: Point<Pixels>, extend: bool, window: &Window) {
        let y = f32::from(at.y) - self.top;
        let height = self.text_height(window);
        if extend && (y < 0. || y > height) {
            let motion = Motion::Rows(if y < 0. { -1 } else { 1 });
            self.perform(Action::Move { motion, extend });
            return;
        }
        let Some((row, text)) = self.hit(at, window) else {
            return;
        };
        self.perform(Action::Click {
            row: self.rows[row].offset,
            text,
            extend,
        });
    }

    /// The shown row at a point of the window and the place in its text. Below the rows,
    /// the end of the last one.
    pub(super) fn hit(&self, at: Point<Pixels>, window: &Window) -> Option<(usize, usize)> {
        let y = f32::from(at.y) - self.top;
        let row = (y.max(0.) / self.metrics.line_height) as usize;
        let last = self.rows.len().checked_sub(1)?;
        if row > last {
            return Some((last, self.rows[last].text.len()));
        }
        let x = at.x - self.gutter + px(self.left);
        let text = shape(&self.rows[row].text, self.metrics, window).closest_index_for_x(x);
        Some((row, text))
    }
}

/// The layout of a text as the pane draws it, to find out where its characters are.
pub fn shape(text: &SharedString, metrics: Metrics, window: &Window) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font(FONT),
        // Does not change where the characters are.
        color: rgb(0).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let system = window.text_system();
    system.shape_line(text.clone(), px(metrics.font_size), &[run], None)
}

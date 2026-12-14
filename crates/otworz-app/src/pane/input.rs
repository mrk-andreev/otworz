//! Text that the system types: characters, dead keys and input methods (FR-EDIT-1,
//! FR-EDIT-5, ADR-0030).
//!
//! The key handlers (`text_key`, `bar_key`) take only keys that do something else than
//! type, and leave characters to the system. Only the system knows whether a key types
//! a character, starts a dead key or feeds an input method. It types through the input
//! handler here: macOS asks its input context about a key that no handler used, Windows
//! turns such a key into `WM_CHAR`, and on Linux xkb composes before the key arrives
//! and GPUI passes the character of an unused key on. A character that a key handler
//! typed as well would arrive twice, and the accent of a dead key would be typed at once.
//!
//! Text that is still being composed (marked text) is only shown, at the caret: it is
//! not in the document. What is committed goes through [`Action::Type`] like a key
//! did, so the charset, undo, the crash journal and the caret animations see only that.
//!
//! Input methods see a small part of the text: the row of the caret, or the field of the
//! find bar. Offsets in UTF-16, which they count in, start there. Nothing is read from
//! the file: the row is on the screen already.

use std::borrow::Cow;
use std::ops::Range;

use gpui::{
    Bounds, Context, ElementInputHandler, EntityInputHandler, Pixels, Point, SharedString,
    UTF16Selection, Window, canvas, point, prelude::*, px, size,
};
use otworz_editor::Action;

use super::bar::BAR_HEIGHT;
use super::edit::shape;
use super::{Pane, ShownRow, State};
use crate::field::Edit;

/// Text that an input method composes, not committed yet.
pub struct Composition {
    text: String,
    /// Where the caret is in it, in UTF-16, if the input method says.
    caret: Option<usize>,
}

impl Composition {
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Where typed text goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Document,
    Bar,
}

/// The text that input methods see.
struct Surroundings {
    text: SharedString,
    /// In bytes. A composition stands in for it.
    selection: Range<usize>,
    /// The caret is at the start of the selection.
    reversed: bool,
    /// The row of the caret among the shown rows. `None` in the find bar, or if the
    /// caret is not on the screen.
    row: Option<usize>,
}

impl Surroundings {
    /// The text with the composition in place of the selection.
    fn composed(&self, composition: Option<&Composition>) -> Cow<'_, str> {
        match composition {
            Some(c) => {
                let (before, after) = (
                    &self.text[..self.selection.start],
                    &self.text[self.selection.end..],
                );
                Cow::Owned(format!("{before}{}{after}", c.text))
            }
            None => Cow::Borrowed(&self.text),
        }
    }
}

impl Pane {
    /// Where typed text goes now: nowhere while a question, a menu or the status bar has
    /// the keys, as their key handlers take every key then.
    fn target(&self) -> Option<Target> {
        if self.question.is_some() || self.menu.is_some() || self.status_focus.is_some() {
            return None;
        }
        if self.bar.as_ref().is_some_and(|bar| bar.focused) {
            return Some(Target::Bar);
        }
        matches!(self.state, State::Open { .. }).then_some(Target::Document)
    }

    /// Whether text that the system types is used: for key handlers, which leave keys
    /// that type to it.
    pub(super) fn takes_text(&self) -> bool {
        self.target().is_some()
    }

    fn surroundings(&self) -> Option<Surroundings> {
        match self.target()? {
            Target::Bar => {
                let bar = self.bar.as_ref()?;
                let field = match &bar.replace {
                    Some(replace) if bar.in_replace => replace,
                    _ => &bar.field,
                };
                let selection = field.selection();
                Some(Surroundings {
                    text: field.text().to_owned().into(),
                    reversed: field.cursor() == selection.start && !selection.is_empty(),
                    selection,
                    row: None,
                })
            }
            Target::Document => {
                let mut rows = self.rows.iter().enumerate();
                let found = rows.find_map(|(i, row)| Some((i, row, row.caret?)));
                let Some((i, row, caret)) = found else {
                    // Typing brings the caret back into view.
                    return Some(Surroundings {
                        text: SharedString::default(),
                        selection: 0..0,
                        reversed: false,
                        row: None,
                    });
                };
                let selection = caret_selection(row, caret);
                Some(Surroundings {
                    text: row.text.clone(),
                    reversed: caret == selection.start && !selection.is_empty(),
                    selection,
                    row: Some(i),
                })
            }
        }
    }

    /// Registers the pane as the place where the system types while it has the keys.
    pub(super) fn render_input(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pane = cx.entity();
        let focus = self.focus.clone();
        canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, pane), cx);
            },
        )
        .absolute()
        .size_full()
    }

    /// The rows as they are painted: the composition is in the row of the caret.
    pub(super) fn shown_rows(&self) -> impl Iterator<Item = Cow<'_, ShownRow>> {
        let mut composed = self.composed_row();
        self.rows.iter().enumerate().map(move |(i, row)| {
            match composed.take_if(|(at, _)| *at == i) {
                Some((_, row)) => Cow::Owned(row),
                None => Cow::Borrowed(row),
            }
        })
    }

    fn composed_row(&self) -> Option<(usize, ShownRow)> {
        let composition = self.composition.as_ref()?;
        if self.target()? != Target::Document {
            return None;
        }
        let s = self.surroundings()?;
        let i = s.row?;
        let row = &self.rows[i];
        let caret = composition.caret.map_or(composition.text.len(), |caret| {
            byte_at(&composition.text, caret)
        });
        Some((i, row.composed(s.selection, &composition.text, caret)))
    }

    /// Types committed text where the keys go.
    fn commit(&mut self, text: &str) {
        // Keys such as Shift+Tab can send control characters that type nothing.
        if text.chars().all(char::is_control) {
            return;
        }
        match self.target() {
            Some(Target::Bar) => {
                let edit = self.bar.as_mut().map(|bar| bar.active_field().insert(text));
                if edit == Some(Edit::Changed) {
                    self.bar_changed();
                }
            }
            Some(Target::Document) => {
                // As if it was pasted, so that line breaks stay as they are.
                let action = if text.contains(['\n', '\r']) {
                    Action::Paste(text.to_owned())
                } else {
                    Action::Type(text.to_owned())
                };
                self.perform(action);
            }
            None => {}
        }
    }

    /// Selects a range of what the input method sees, before it is replaced.
    fn select_for_input(&mut self, range: Range<usize>) {
        let Some(s) = self.surroundings() else { return };
        let (start, end) = (byte_at(&s.text, range.start), byte_at(&s.text, range.end));
        if (start..end) == s.selection {
            return;
        }
        match s.row {
            Some(row) => {
                let row = self.rows[row].offset;
                for (text, extend) in [(start, false), (end, true)] {
                    self.perform(Action::Click { row, text, extend });
                }
            }
            None => {
                if let Some(bar) = self.bar.as_mut().filter(|bar| bar.focused) {
                    bar.active_field().select(start..end);
                }
            }
        }
    }
}

impl EntityInputHandler for Pane {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let s = self.surroundings()?;
        let text = s.composed(self.composition.as_ref());
        let start = byte_at(&text, range.start);
        let end = byte_at(&text, range.end).max(start);
        *adjusted = Some(utf16_len(&text[..start])..utf16_len(&text[..end]));
        Some(text[start..end].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let s = self.surroundings()?;
        let start = utf16_len(&s.text[..s.selection.start]);
        if let Some(c) = &self.composition {
            let caret = start + c.caret.unwrap_or_else(|| utf16_len(&c.text));
            return Some(UTF16Selection {
                range: caret..caret,
                reversed: false,
            });
        }
        let end = start + utf16_len(&s.text[s.selection.clone()]);
        Some(UTF16Selection {
            range: start..end,
            reversed: s.reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let c = self.composition.as_ref()?;
        let start = self
            .surroundings()
            .map_or(0, |s| utf16_len(&s.text[..s.selection.start]));
        Some(start..start + utf16_len(&c.text))
    }

    /// The composition is accepted as it is: what was shown stays.
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(composition) = self.composition.take() {
            self.commit(&composition.text);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A composition is replaced by what it became. Other ranges come with the accent
        // menu of macOS, which replaces the character before the caret.
        if self.composition.take().is_none()
            && let Some(range) = range
        {
            self.select_for_input(range);
        }
        self.commit(text);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composition.is_none()
            && let Some(range) = range
        {
            self.select_for_input(range);
        }
        // An empty one ends the composition: the dead key or the input method was
        // cancelled.
        self.composition = (!text.is_empty()).then(|| Composition {
            text: text.to_owned(),
            caret: selected.map(|selected| selected.end.min(utf16_len(text))),
        });
        if self.composition.is_some()
            && self.target() == Some(Target::Document)
            && self.rows.iter().all(|row| row.caret.is_none())
        {
            self.navigate(|n| Some(n.follow_caret()));
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let s = self.surroundings()?;
        let text: SharedString = s.composed(self.composition.as_ref()).into_owned().into();
        let shaped = shape(&text, self.metrics, window);
        let x = |utf16: usize| shaped.x_for_index(byte_at(&text, utf16));
        let (start, end) = (x(range.start), x(range.end.max(range.start)));
        let line_height = self.metrics.line_height;
        let origin = match s.row {
            Some(row) => point(
                self.gutter - px(self.left) + start,
                px(self.top + row as f32 * line_height),
            ),
            // The field of the bar, near enough for the window of an input method: its
            // padding and that of the bar are 8 pixels each.
            None => {
                let in_replace = self.bar.as_ref().is_some_and(|bar| bar.in_replace);
                let row = if in_replace { 1. } else { 0. };
                let top = self.top + self.text_height(window) + row * BAR_HEIGHT;
                point(px(16.) + start, px(top + (BAR_HEIGHT - line_height) / 2.))
            }
        };
        Some(Bounds::new(origin, size(end - start, px(line_height))))
    }

    fn character_index_for_point(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let s = self.surroundings()?;
        let (row, text) = self.hit(at, window)?;
        (Some(row) == s.row).then(|| utf16_len(&s.text[..text.min(s.text.len())]))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.takes_text()
    }
}

impl ShownRow {
    /// The row with `marked` in place of the bytes in `replaced`, and the caret at
    /// `caret` in it. The rest of the row moves along.
    fn composed(&self, replaced: Range<usize>, marked: &str, caret: usize) -> ShownRow {
        let text = format!(
            "{}{marked}{}",
            &self.text[..replaced.start],
            &self.text[replaced.end..]
        );
        let at = |i: usize| {
            if i <= replaced.start {
                i
            } else if i >= replaced.end {
                i - replaced.len() + marked.len()
            } else {
                replaced.start
            }
        };
        let range = |r: &Range<usize>| at(r.start)..at(r.end);
        let start = replaced.start;
        ShownRow {
            offset: self.offset,
            selected: start..start,
            newline_selected: self.newline_selected,
            caret: Some(start + caret.min(marked.len())),
            extra_selections: Vec::new(),
            extra_carets: Vec::new(),
            number: self.number.clone(),
            text: text.into(),
            colors: self.colors.iter().map(|(r, p)| (range(r), *p)).collect(),
            matches: self.matches.iter().map(range).collect(),
            brackets: self.brackets.iter().map(range).collect(),
            word_occurrences: self.word_occurrences.iter().map(range).collect(),
            mark: self.mark.as_ref().map(range),
            composed: Some(start..start + marked.len()),
        }
    }
}

/// The selection in the row of the caret, as the input method sees it: the selected
/// part of the row if the caret is at one of its ends, or else the caret.
fn caret_selection(row: &ShownRow, caret: usize) -> Range<usize> {
    let selected = &row.selected;
    if !selected.is_empty() && (selected.start == caret || selected.end == caret) {
        selected.clone()
    } else {
        caret..caret
    }
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The byte offset of a UTF-16 offset in `text`. One past the end, or inside a
/// character, means the end of it.
fn byte_at(text: &str, utf16: usize) -> usize {
    let mut counted = 0;
    for (i, c) in text.char_indices() {
        if counted >= utf16 {
            return i;
        }
        counted += c.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_offsets_become_bytes() {
        let text = "aé😀b";
        assert_eq!(utf16_len(text), 5);
        assert_eq!(byte_at(text, 0), 0);
        assert_eq!(byte_at(text, 1), 1);
        assert_eq!(byte_at(text, 2), 3);
        assert_eq!(byte_at(text, 3), 7, "inside 😀: after it");
        assert_eq!(byte_at(text, 4), 7);
        assert_eq!(byte_at(text, 5), 8);
        assert_eq!(byte_at(text, 99), 8);
    }
}

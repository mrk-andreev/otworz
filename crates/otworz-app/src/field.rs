//! A one-line text field. GPUI has none built in.
//!
//! Keys move and delete here. Characters are typed with [`Field::insert`] by the
//! pane's input handler, so that dead keys and input methods compose them (ADR-0030).

use std::ops::Range;

use gpui::Keystroke;

const MAC: bool = cfg!(target_os = "macos");

/// The text between `anchor` and `cursor` is selected. Both are byte positions in
/// `text`, always between characters.
#[derive(Debug, Default)]
pub struct Field {
    text: String,
    cursor: usize,
    anchor: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Changed,
    Moved,
    /// The key means nothing to a text field.
    Ignored,
}

/// Where a key moves the cursor to.
#[derive(Clone, Copy)]
enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

impl Field {
    /// A field with all of `text` selected.
    pub fn new(text: String) -> Self {
        Self {
            cursor: text.len(),
            anchor: 0,
            text,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    pub fn is_selected(&self) -> bool {
        self.anchor != self.cursor
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }

    /// Selects `range`, made to fit the text and to fall between characters.
    pub fn select(&mut self, range: Range<usize>) {
        let fit = |at: usize| {
            let at = at.min(self.text.len());
            (0..=at)
                .rev()
                .find(|&i| self.text.is_char_boundary(i))
                .unwrap_or(0)
        };
        self.anchor = fit(range.start);
        self.cursor = fit(range.end.max(range.start));
    }

    /// Inserts the first line of `text` in place of the selection.
    pub fn insert(&mut self, text: &str) -> Edit {
        let line = text.lines().next().unwrap_or_default();
        if line.is_empty() {
            return Edit::Ignored;
        }
        self.delete_selected();
        self.text.insert_str(self.cursor, line);
        self.cursor += line.len();
        self.anchor = self.cursor;
        Edit::Changed
    }

    /// `command` is whether Cmd (macOS) or Ctrl (elsewhere) is held. Shift extends the
    /// selection. Words are crossed with Option on macOS and Ctrl elsewhere, and Cmd
    /// with an arrow goes to an end on macOS, as in the text. Keys that type characters
    /// are [`Edit::Ignored`]: their text arrives through the input handler.
    pub fn key(&mut self, key: &Keystroke, command: bool) -> Edit {
        let modifiers = key.modifiers;
        let word = if MAC {
            modifiers.alt
        } else {
            modifiers.control
        };
        let line = MAC && modifiers.platform;
        let motion = match key.key.as_str() {
            "left" | "backspace" if line => Some(Motion::Start),
            "right" | "delete" if line => Some(Motion::End),
            "left" | "backspace" if word => Some(Motion::WordLeft),
            "right" | "delete" if word => Some(Motion::WordRight),
            "left" | "backspace" => Some(Motion::Left),
            "right" | "delete" => Some(Motion::Right),
            "home" => Some(Motion::Start),
            "end" => Some(Motion::End),
            _ => None,
        };
        match (key.key.as_str(), motion) {
            ("a", _) if command => {
                self.select_all();
                Edit::Moved
            }
            ("backspace" | "delete", Some(motion)) => {
                if !self.is_selected() {
                    self.anchor = self.target(motion);
                }
                if self.delete_selected() {
                    Edit::Changed
                } else {
                    Edit::Moved
                }
            }
            (_, Some(motion)) => {
                let collapse = !modifiers.shift && self.is_selected();
                self.cursor = match motion {
                    // An arrow ends the selection at its side.
                    Motion::Left if collapse => self.selection().start,
                    Motion::Right if collapse => self.selection().end,
                    _ => self.target(motion),
                };
                if !modifiers.shift {
                    self.anchor = self.cursor;
                }
                Edit::Moved
            }
            _ => Edit::Ignored,
        }
    }

    /// Where a motion from the cursor ends.
    fn target(&self, motion: Motion) -> usize {
        let (before, after) = self.text.split_at(self.cursor);
        let is_word = |c: &char| c.is_alphanumeric() || *c == '_';
        let len = |chars: &mut dyn Iterator<Item = char>| chars.map(char::len_utf8).sum::<usize>();
        match motion {
            Motion::Left => self.cursor - before.chars().next_back().map_or(0, char::len_utf8),
            Motion::Right => self.cursor + after.chars().next().map_or(0, char::len_utf8),
            Motion::WordLeft => {
                let spaces = len(&mut before.chars().rev().take_while(|c| !is_word(c)));
                let rest = &before[..before.len() - spaces];
                self.cursor - spaces - len(&mut rest.chars().rev().take_while(is_word))
            }
            Motion::WordRight => {
                let spaces = len(&mut after.chars().take_while(|c| !is_word(c)));
                self.cursor + spaces + len(&mut after[spaces..].chars().take_while(is_word))
            }
            Motion::Start => 0,
            Motion::End => self.text.len(),
        }
    }

    /// Deletes the selection. Returns whether there was one.
    pub fn delete_selected(&mut self) -> bool {
        let range = self.selection();
        if range.is_empty() {
            return false;
        }
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = range.start;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key, or a character as the input handler types it.
    fn press(field: &mut Field, key: &str) -> Edit {
        if key.chars().count() == 1 {
            return field.insert(key);
        }
        let key = Keystroke {
            key: key.to_owned(),
            ..Keystroke::default()
        };
        field.key(&key, false)
    }

    /// A key with modifiers, as `shift-left`.
    fn chord(field: &mut Field, keys: &'static str) -> Edit {
        let key = Keystroke::parse(keys).unwrap();
        let command = if MAC {
            key.modifiers.platform
        } else {
            key.modifiers.control
        };
        field.key(&key, command)
    }

    #[test]
    fn shift_and_arrows_select() {
        let mut f = Field::new("one two".to_owned());
        press(&mut f, "end");
        assert!(!f.is_selected());
        chord(&mut f, "shift-left");
        chord(&mut f, "shift-left");
        assert_eq!(f.selected_text(), "wo");
        chord(&mut f, "shift-right");
        assert_eq!(f.selected_text(), "o");
        let word = if MAC {
            "alt-shift-left"
        } else {
            "ctrl-shift-left"
        };
        chord(&mut f, word);
        assert_eq!(f.selected_text(), "two");
        chord(&mut f, word);
        assert_eq!(f.selected_text(), "one two");
        // An arrow without Shift ends the selection at its side.
        press(&mut f, "right");
        assert_eq!((f.cursor(), f.is_selected()), (7, false));
        chord(&mut f, "shift-home");
        assert_eq!(f.selected_text(), "one two");
        press(&mut f, "left");
        assert_eq!(f.cursor(), 0);
        chord(&mut f, "shift-end");
        chord(&mut f, "shift-left");
        assert_eq!(f.selected_text(), "one tw");
        // Typing replaces only the selection.
        press(&mut f, "x");
        assert_eq!((f.text(), f.cursor()), ("xo", 1));
    }

    #[test]
    fn words_and_lines_are_deleted_at_once() {
        let mut f = Field::new("ab cd_e  ".to_owned());
        press(&mut f, "end");
        let word = if MAC {
            "alt-backspace"
        } else {
            "ctrl-backspace"
        };
        assert_eq!(chord(&mut f, word), Edit::Changed);
        assert_eq!(f.text(), "ab ");
        press(&mut f, "home");
        let word = if MAC { "alt-delete" } else { "ctrl-delete" };
        chord(&mut f, word);
        assert_eq!(f.text(), " ");
        if MAC {
            press(&mut f, "end");
            chord(&mut f, "cmd-backspace");
            assert_eq!(f.text(), "");
        }
        assert_eq!(press(&mut f, "backspace"), Edit::Moved, "nothing to delete");
    }

    #[test]
    fn edits_text_of_any_script() {
        let mut f = Field::default();
        for c in ["я", "世", "x"] {
            assert_eq!(press(&mut f, c), Edit::Changed);
        }
        assert_eq!(press(&mut f, "left"), Edit::Moved);
        assert_eq!(press(&mut f, "left"), Edit::Moved);
        assert_eq!(f.text().split_at(f.cursor()), ("я", "世x"));
        assert_eq!(press(&mut f, "delete"), Edit::Changed);
        assert_eq!(press(&mut f, "backspace"), Edit::Changed);
        assert_eq!(press(&mut f, "backspace"), Edit::Moved, "nothing before");
        assert_eq!(press(&mut f, "end"), Edit::Moved);
        assert_eq!(press(&mut f, "right"), Edit::Moved, "nothing after");
        assert_eq!(press(&mut f, "delete"), Edit::Moved);
        assert_eq!(f.text().split_at(f.cursor()), ("x", ""));
        assert_eq!(press(&mut f, "pagedown"), Edit::Ignored);
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut f = Field::new("old".to_owned());
        assert_eq!(press(&mut f, "n"), Edit::Changed);
        assert_eq!(f.text(), "n");
        f.select_all();
        assert_eq!(press(&mut f, "backspace"), Edit::Changed);
        assert_eq!(f.text(), "");
        let mut f = Field::new("old".to_owned());
        press(&mut f, "left");
        press(&mut f, "n");
        assert_eq!(f.text(), "nold");
    }

    // covers: FR-EDIT-5
    #[test]
    fn keys_do_not_type_characters() {
        let mut f = Field::default();
        let key = Keystroke {
            key: "e".to_owned(),
            key_char: Some("´".to_owned()),
            modifiers: gpui::Modifiers::alt(),
        };
        assert_eq!(f.key(&key, false), Edit::Ignored, "a dead key, perhaps");
        assert_eq!(f.text(), "");
    }

    #[test]
    fn a_range_is_selected_between_characters() {
        let mut f = Field::new("aé".to_owned());
        f.select(1..2);
        assert_eq!(f.selection(), 1..1, "not inside é");
        f.select(1..9);
        assert_eq!(f.selected_text(), "é");
        assert_eq!(f.insert("e"), Edit::Changed);
        assert_eq!(f.text(), "ae");
    }

    #[test]
    fn pastes_only_the_first_line() {
        let mut f = Field::default();
        assert_eq!(f.insert("one\r\ntwo"), Edit::Changed);
        assert_eq!(f.text(), "one");
        assert_eq!(f.insert("\n"), Edit::Ignored);
    }
}

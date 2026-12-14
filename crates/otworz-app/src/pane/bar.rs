//! Finding text and going to a position: the bar above the status bar, and what its
//! answers do to the window.

use std::sync::Arc;

use gpui::{
    ClipboardItem, Context, Keystroke, MouseButton, MouseDownEvent, Role, Toggled, div, prelude::*,
    px, rgb,
};
use otworz_editor::{
    Action, Count, Direction, Find, Found, MAX_REGEX_MATCH, Needle, NeedleError, Position,
    Replacement, Search, SearchCommand,
};

use super::input::Composition;
use super::menu::Command;
use super::{Pane, State, format_percent};
use crate::field::{Edit, Field};
use crate::session::ReplaceProgress;
use crate::settings::Settings;
use crate::theme::Theme;

/// Of one row. Replacing adds a second.
pub const BAR_HEIGHT: f32 = 30.;

/// The buttons of the find bar.
pub(super) const PREVIOUS: &str = "↑";
pub(super) const NEXT: &str = "↓";
pub(super) const MATCH_CASE: &str = "Aa";
pub(super) const WHOLE_WORD: &str = "W";
pub(super) const REGEX: &str = ".*";
pub(super) const CLOSE: &str = "✕";
pub(super) const REPLACE: &str = "Replace";
pub(super) const REPLACE_ALL: &str = "Replace All";

/// Characters shown before the cursor, so that it stays visible in a long text.
const SHOWN_BEFORE_CURSOR: usize = 60;

pub struct Bar {
    pub kind: BarKind,
    pub field: Field,
    /// What replaces the matches, in a second row (FR-FIND-4).
    pub replace: Option<Field>,
    /// The keys go to the replace field rather than to the first one.
    pub in_replace: bool,
    /// Keys and the Edit commands go to the field, not to the text. A click on the text
    /// takes this away, and a click on the bar gives it back.
    pub focused: bool,
}

impl Bar {
    /// The field that has the keys.
    pub fn active_field(&mut self) -> &mut Field {
        match &mut self.replace {
            Some(replace) if self.in_replace => replace,
            _ => &mut self.field,
        }
    }

    pub fn rows(&self) -> f32 {
        if self.replace.is_some() { 2. } else { 1. }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarKind {
    Find,
    GoTo,
}

/// The search of one window. Outlives the bar, so that it can be repeated.
#[derive(Default)]
pub struct Finder {
    pub search: Option<Arc<Search>>,
    last_text: String,
    match_case: bool,
    /// Match whole words only (FR-FIND-5).
    whole_word: bool,
    /// The text is a regex (FR-FIND-2).
    regex: bool,
    last_id: u64,
    /// The request whose answer the user is waiting for.
    pub waiting: Option<u64>,
    pub problem: Option<String>,
    /// The selection was asked for, to replace the text in the bar. Typing gives it up.
    wants_selection: bool,
    last_replacement: String,
    /// Replace All is running. The document is not changed meanwhile.
    pub replacing: Option<Arc<ReplaceProgress>>,
    /// What the last replacing did, and whether that is a problem.
    pub replace_note: Option<(String, bool)>,
    /// One match was replaced: find the next once the screen shows the change.
    pub replace_next: bool,
}

impl Pane {
    /// Opens the find bar with the replace row.
    pub(super) fn open_replace(&mut self) {
        if !matches!(self.state, State::Open { .. }) {
            return;
        }
        self.open_bar(BarKind::Find);
        let last = self.finder.last_replacement.clone();
        let wants_selection = self.finder.wants_selection;
        if let Some(bar) = &mut self.bar {
            if bar.replace.is_none() {
                bar.replace = Some(Field::new(last));
            }
            // Replacing what is in the first field already, else first that.
            bar.in_replace = !bar.field.text().is_empty() || wants_selection;
            if let Some(replace) = &mut bar.replace {
                replace.select_all();
            }
        }
    }

    pub(super) fn open_bar(&mut self, kind: BarKind) {
        if !matches!(self.state, State::Open { .. }) {
            return;
        }
        // Read in the background, as it can be anywhere in the file.
        self.finder.wants_selection = kind == BarKind::Find && self.selected;
        if self.finder.wants_selection {
            self.perform(Action::ReadSelection);
        }
        if let Some(bar) = self.bar.as_mut().filter(|bar| bar.kind == kind) {
            bar.field.select_all();
            bar.focused = true;
            bar.replace = None;
            bar.in_replace = false;
            return;
        }
        let text = match kind {
            BarKind::Find => self.finder.last_text.clone(),
            BarKind::GoTo => String::new(),
        };
        self.bar = Some(Bar {
            kind,
            field: Field::new(text),
            replace: None,
            in_replace: false,
            focused: true,
        });
        if kind == BarKind::Find && self.finder.search.is_none() {
            self.start_search();
        }
    }

    /// Escape: gives up the thing that was started last.
    pub(super) fn cancel(&mut self) {
        if self.going_to.take().is_some() {
            return;
        }
        if let Some(replacing) = self.finder.replacing.take() {
            replacing.cancel();
            self.finder.replace_note = Some(("cancelled, nothing was replaced".to_owned(), false));
            return;
        }
        self.bar = None;
        self.finder.wants_selection = false;
        self.stop_search();
    }

    /// The selected text that [`Self::open_bar`] asked for.
    pub(super) fn selection_to_find(&mut self, text: String) {
        if !std::mem::take(&mut self.finder.wants_selection) {
            return;
        }
        if let Some(bar) = self.bar.as_mut().filter(|bar| bar.kind == BarKind::Find) {
            let text = if self.finder.regex {
                Needle::escape(&text)
            } else {
                text
            };
            bar.field = Field::new(text);
            self.start_search();
        }
    }

    /// Whether keys and the Edit commands go to the bar.
    pub(super) fn bar_is_focused(&self) -> bool {
        self.bar.as_ref().is_some_and(|bar| bar.focused)
    }

    fn focus_bar(&mut self, in_replace: bool) {
        self.note = None;
        if let Some(bar) = &mut self.bar {
            bar.focused = true;
            bar.in_replace = in_replace && bar.replace.is_some();
        }
    }

    /// A click on the text: keys go there now, and the bar stays open.
    pub(super) fn unfocus_bar(&mut self) {
        if let Some(bar) = &mut self.bar {
            bar.focused = false;
        }
    }

    /// Cut, Copy, Paste and Select All of the field, from a key or a menu. The field
    /// has no undo, and the document is not changed while the field has the keys.
    pub(super) fn bar_command(&mut self, command: Command, cx: &mut Context<Self>) {
        let Some(bar) = self.bar.as_mut().filter(|bar| bar.focused) else {
            return;
        };
        let field = bar.active_field();
        let edit = match command {
            Command::Cut | Command::Copy if field.is_selected() => {
                let text = field.selected_text().to_owned();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                if command == Command::Cut && field.delete_selected() {
                    Edit::Changed
                } else {
                    Edit::Moved
                }
            }
            Command::Paste => {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                field.insert(&text.unwrap_or_default())
            }
            Command::SelectAll => {
                field.select_all();
                Edit::Moved
            }
            _ => Edit::Ignored,
        };
        if edit == Edit::Changed {
            self.bar_changed();
        }
    }

    /// The text in the bar was changed by the user.
    pub(super) fn bar_changed(&mut self) {
        if let Some(bar) = self.bar.as_ref().filter(|bar| bar.in_replace)
            && let Some(replace) = &bar.replace
        {
            replace.text().clone_into(&mut self.finder.last_replacement);
            self.finder.replace_note = None;
            return;
        }
        self.finder.wants_selection = false;
        if self
            .bar
            .as_ref()
            .is_some_and(|bar| bar.kind == BarKind::Find)
        {
            self.start_search();
        }
    }

    pub(super) fn stop_search(&mut self) {
        self.finder.search = None;
        self.finder.waiting = None;
        self.finder.problem = None;
        if let Some(session) = &self.session {
            session.search(SearchCommand::default());
        }
        self.navigate(|n| n.highlight(None));
    }

    /// A key for the bar, if it has the keys. Returns whether it was used.
    pub(super) fn bar_key(
        &mut self,
        key: &Keystroke,
        command: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(bar) = self.bar.as_mut().filter(|bar| bar.focused) else {
            return false;
        };
        let replacing = bar.replace.is_some();
        let edit = match key.key.as_str() {
            "enter" => {
                match bar.kind {
                    BarKind::Find if replacing && command => self.replace_all(),
                    BarKind::Find if bar.in_replace => self.replace_one(),
                    BarKind::Find if key.modifiers.shift => self.find_next(Direction::Backward),
                    BarKind::Find => self.find_next(Direction::Forward),
                    BarKind::GoTo => self.submit_position(),
                }
                return true;
            }
            "tab" if replacing => {
                bar.in_replace = !bar.in_replace;
                return true;
            }
            "x" | "c" | "v" if command => {
                let command = match key.key.as_str() {
                    "x" => Command::Cut,
                    "c" => Command::Copy,
                    _ => Command::Paste,
                };
                self.bar_command(command, cx);
                return true;
            }
            _ => bar.active_field().key(key, command),
        };
        if edit == Edit::Changed {
            self.bar_changed();
        }
        // The keys that would change the text do nothing. The others, such as those that
        // move through the text or switch tabs, still work.
        let changes_text = matches!(key.key.as_str(), "tab" | "backspace" | "delete")
            || (command && matches!(key.key.as_str(), "z" | "y"));
        edit != Edit::Ignored || changes_text
    }

    /// What replaces the matches of the current search, or `None` if there is none or
    /// the text cannot be: then the replace row says why.
    fn replacement(&mut self) -> Option<Arc<Replacement>> {
        let needle = self.finder.search.as_ref()?.needle.clone();
        let text = match self.bar.as_ref().and_then(|bar| bar.replace.as_ref()) {
            Some(replace) => replace.text(),
            None => &self.finder.last_replacement,
        };
        match Replacement::new(text, needle) {
            Ok(replacement) => Some(Arc::new(replacement)),
            Err(e) => {
                self.finder.replace_note = Some((e.to_string(), true));
                None
            }
        }
    }

    /// Replaces the current match and goes to the next one. Without a current match, it
    /// only goes to the next one.
    pub(super) fn replace_one(&mut self) {
        if self.finder.replacing.is_some() {
            return;
        }
        let Some(replacement) = self.replacement() else {
            return;
        };
        self.finder.replace_note = None;
        let mark = match &self.state {
            State::Open { navigator, .. } => navigator.mark().cloned(),
            _ => None,
        };
        let Some(found) = mark else {
            return self.find_next(Direction::Forward);
        };
        if self.perform(Action::Replace { replacement, found }) {
            self.finder.replace_next = true;
        }
    }

    /// Replaces every match, in the background (ADR-0028).
    pub(super) fn replace_all(&mut self) {
        if self.finder.replacing.is_some() {
            return;
        }
        if self.saving.is_some() {
            self.note = Some("saving, please wait before editing".to_owned());
            return;
        }
        let Some(replacement) = self.replacement() else {
            return;
        };
        let Some(session) = &self.session else { return };
        let progress = Arc::new(ReplaceProgress::default());
        session.replace_all(replacement, progress.clone());
        self.finder.replacing = Some(progress);
        self.finder.replace_note = None;
    }

    /// The answer to [`Self::replace_all`].
    pub(super) fn receive_replaced(&mut self, result: std::io::Result<u64>) {
        if self.finder.replacing.take().is_none() {
            return;
        }
        match result {
            Ok(count) => {
                let s = if count == 1 { "" } else { "es" };
                self.finder.replace_note = Some((format!("{count} match{s} replaced"), false));
                self.document_changed();
                self.navigate(|n| Some(n.follow_caret()));
            }
            Err(e) => self.finder.replace_note = Some((format!("not replaced: {e}"), true)),
        }
    }

    pub(super) fn toggle_case(&mut self) {
        self.finder.match_case = !self.finder.match_case;
        self.search_again();
    }

    pub(super) fn toggle_regex(&mut self) {
        self.finder.regex = !self.finder.regex;
        self.search_again();
    }

    pub(super) fn toggle_whole_word(&mut self) {
        self.finder.whole_word = !self.finder.whole_word;
        self.search_again();
    }

    /// After a change of how to search.
    pub(super) fn search_again(&mut self) {
        // There is no search either if the text could not be looked for before.
        if self.finder.search.is_some() || self.finder.problem.is_some() {
            self.start_search();
        }
    }

    /// Searches for the text in the bar, or for the last one if the bar is closed.
    fn start_search(&mut self) {
        if let Some(bar) = self.bar.as_ref().filter(|bar| bar.kind == BarKind::Find) {
            bar.field.text().clone_into(&mut self.finder.last_text);
        }
        let (text, ignore_case) = (&self.finder.last_text, !self.finder.match_case);
        let needle = if self.finder.whole_word {
            Needle::whole_word(text, ignore_case, self.finder.regex, self.charset)
        } else if self.finder.regex {
            Needle::regex(text, ignore_case, self.charset)
        } else {
            Needle::new(text, ignore_case, self.charset)
        };
        match needle {
            Ok(needle) => {
                let search = Search::new(needle);
                self.finder.problem = None;
                self.finder.search = Some(search.clone());
                self.navigate(|n| n.highlight(Some(search.needle.clone())));
                // From the start of the current match, which a longer text may extend.
                let from = match &self.state {
                    State::Open { navigator, .. } => navigator.search_from(Direction::Backward),
                    _ => 0,
                };
                self.ask(from, Direction::Forward);
            }
            Err(e) => {
                self.stop_search();
                if e != NeedleError::Empty {
                    self.finder.problem = Some(e.to_string());
                }
            }
        }
    }

    pub(super) fn find_next(&mut self, direction: Direction) {
        let Some(search) = self.finder.search.clone() else {
            if self.finder.last_text.is_empty() {
                self.open_bar(BarKind::Find);
            } else {
                self.start_search();
            }
            return;
        };
        let State::Open { navigator, .. } = &self.state else {
            return;
        };
        let from = navigator.search_from(direction);
        match search.matches.find(from, direction) {
            Some(found) => {
                self.finder.waiting = None;
                self.show_found(found);
            }
            None => self.ask(from, direction),
        }
    }

    fn ask(&mut self, from: u64, direction: Direction) {
        self.finder.last_id += 1;
        let id = self.finder.last_id;
        self.finder.waiting = Some(id);
        self.asked = direction;
        if let Some(session) = &self.session {
            session.search(SearchCommand {
                search: self.finder.search.clone(),
                find: Some(Find {
                    id,
                    from,
                    direction,
                }),
            });
        }
    }

    pub(super) fn receive_found(&mut self, id: u64, found: Option<Found>) {
        if self.finder.waiting == Some(id) {
            self.finder.waiting = None;
            self.show_found(found);
        }
    }

    fn show_found(&mut self, found: Option<Found>) {
        let Some(found) = found else {
            return self.navigate(|n| n.unmark());
        };
        self.bring_into_view = true;
        self.navigate(|n| n.show_match(found.range));
    }

    fn submit_position(&mut self) {
        let Some(bar) = &self.bar else { return };
        if let Some(position) = Position::parse(bar.field.text()) {
            self.bar = None;
            self.go_to(position);
        }
    }

    /// Goes to a position now, or as soon as the lines before it are counted.
    pub(super) fn go_to(&mut self, position: Position) {
        self.going_to = Some(position);
        self.continue_going();
    }

    pub(super) fn continue_going(&mut self) {
        let State::Open {
            index, navigator, ..
        } = &mut self.state
        else {
            return;
        };
        let counted = match self.lines {
            Count::Exact(_) => true,
            Count::Estimate(_) => false,
        };
        let exists = |line| match self.lines {
            Count::Exact(lines) => line <= lines,
            Count::Estimate(_) => index.checkpoint_before_line(line).is_some(),
        };
        if let Some(Position::Line { line, .. }) = self.going_to
            && !exists(line)
        {
            if !counted && self.count_error.is_none() {
                return;
            }
            self.note = Some(format!("line {line} does not exist"));
            if !counted {
                self.note = Some(format!("cannot find line {line}"));
                self.going_to = None;
                return;
            }
        }
        if let Some(position) = self.going_to.take() {
            let request = navigator.go_to(position);
            self.bring_into_view = true;
            self.send(Some(request));
        }
    }

    /// What the bar says about its text, and whether that is a problem.
    pub(super) fn bar_message(&self) -> (String, bool) {
        let (
            Some(bar),
            State::Open {
                size, navigator, ..
            },
        ) = (&self.bar, &self.state)
        else {
            return (String::new(), false);
        };
        if bar.kind == BarKind::GoTo {
            let text = bar.field.text();
            return if text.is_empty() || Position::parse(text).is_some() {
                ("line, line:column or @byte".to_owned(), false)
            } else {
                ("not a position".to_owned(), true)
            };
        }
        if let Some(problem) = &self.finder.problem {
            return (problem.clone(), true);
        }
        let Some(search) = &self.finder.search else {
            return (String::new(), false);
        };
        let count = search.matches.count();
        let complete = search.matches.is_complete();
        if complete && count == 0 {
            let message = if self.finder.regex {
                format!("no matches of at most {} MiB", MAX_REGEX_MATCH >> 20)
            } else {
                "no matches".to_owned()
            };
            return (message, true);
        }
        let ordinal = navigator
            .mark()
            .and_then(|m| search.matches.ordinal(m.start));
        let mut message = match (ordinal, count) {
            (Some(i), _) => format!("{i}/{count}"),
            (None, 1) => "1 match".to_owned(),
            (None, _) => format!("{count} matches"),
        };
        if !complete {
            let percent = format_percent(search.examined(), *size);
            message = if self.finder.waiting.is_some() && count == 0 {
                format!("searching, {percent}")
            } else {
                format!("{message} so far, {percent}")
            };
        }
        (message, false)
    }

    /// What the replace row says, and whether that is a problem.
    pub(super) fn replace_message(&self) -> (String, bool) {
        if let (Some(replacing), State::Open { size, .. }) = (&self.finder.replacing, &self.state) {
            let percent = format_percent(replacing.done(), *size);
            return (format!("replacing, {percent} (Escape stops)"), false);
        }
        self.finder.replace_note.clone().unwrap_or_default()
    }

    pub(super) fn render_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let bar = self.bar.as_ref()?;
        let theme = Settings::get(cx).theme(cx);
        let composing = |in_replace: bool| {
            let composition = self.composition.as_ref();
            composition.filter(|_| bar.focused && bar.in_replace == in_replace)
        };
        let field = render_field(
            "find-input",
            if bar.kind == BarKind::GoTo {
                "Go to line"
            } else {
                "Find"
            },
            &bar.field,
            bar.focused && !bar.in_replace,
            composing(false).map(Composition::text),
            theme,
        );
        let message = |(message, problem): (String, bool)| {
            // Next to the field. It takes the room up to the buttons, which are at the
            // right end, and is cut off before them.
            div()
                .flex_1()
                .min_w_0()
                .ml_1()
                .truncate()
                .text_color(rgb(if problem {
                    theme.find_problem
                } else {
                    theme.text
                }))
                .child(message)
        };
        let button = |label: &'static str, name: &'static str, toggle: Option<bool>| {
            let on = toggle.unwrap_or(false);
            div()
                .id(label)
                .role(Role::Button)
                .aria_label(name)
                .when_some(toggle, |d, on| {
                    d.aria_toggled(if on { Toggled::True } else { Toggled::False })
                })
                .flex_none()
                .h(px(22.))
                .min_w(px(22.))
                .px_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .cursor_pointer()
                .text_color(rgb(if on { theme.find_cursor } else { theme.text }))
                .when(on, |d| d.bg(rgb(theme.selection)))
                .when(!on, |d| d.hover(|d| d.bg(rgb(theme.tab_hover))))
                .child(label)
        };
        let finding = (bar.kind == BarKind::Find).then(|| {
            [
                button(PREVIOUS, "Previous match", None).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.find_next(Direction::Backward);
                        cx.notify();
                    }),
                ),
                button(NEXT, "Next match", None).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.find_next(Direction::Forward);
                        cx.notify();
                    }),
                ),
                button(MATCH_CASE, "Match case", Some(self.finder.match_case)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_case();
                        cx.notify();
                    }),
                ),
                button(WHOLE_WORD, "Whole word", Some(self.finder.whole_word)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_whole_word();
                        cx.notify();
                    }),
                ),
                button(REGEX, "Regular expression", Some(self.finder.regex)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_regex();
                        cx.notify();
                    }),
                ),
            ]
        });
        let close = button(CLOSE, "Close find bar", None).on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                // Not the click of the bar, which would give it the keys.
                cx.stop_propagation();
                this.bar = None;
                this.finder.wants_selection = false;
                this.stop_search();
                cx.notify();
            }),
        );
        // A click in a row gives the keys to its field.
        let row = |in_replace: bool| {
            div()
                .h(px(BAR_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .whitespace_nowrap()
                .overflow_hidden()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.focus_bar(in_replace);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.focus_bar(in_replace);
                        let selected = this
                            .bar
                            .as_mut()
                            .is_some_and(|b| b.active_field().is_selected());
                        this.open_text_menu(event.position, selected);
                        cx.notify();
                    }),
                )
        };
        let first = row(false);
        #[cfg(test)]
        let first = {
            let parts = self.bar_parts.clone();
            first.on_children_prepainted(move |bounds, _, _| *parts.borrow_mut() = bounds)
        };
        let first = first
            .when(bar.kind == BarKind::GoTo, |d| {
                d.child(div().flex_none().pr_1().child("Go to"))
            })
            .child(field)
            .child(message(self.bar_message()))
            .children(finding.into_iter().flatten())
            .child(close);
        let second = bar.replace.as_ref().map(|replace| {
            let field = render_field(
                "replace-input",
                "Replace",
                replace,
                bar.focused && bar.in_replace,
                composing(true).map(Composition::text),
                theme,
            );
            let second = row(true);
            #[cfg(test)]
            let second = {
                let parts = self.replace_parts.clone();
                second.on_children_prepainted(move |bounds, _, _| *parts.borrow_mut() = bounds)
            };
            second
                .child(field)
                .child(message(self.replace_message()))
                .child(button(REPLACE, "Replace", None).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.replace_one();
                        cx.notify();
                    }),
                ))
                .child(button(REPLACE_ALL, "Replace all", None).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.replace_all();
                        cx.notify();
                    }),
                ))
        });
        Some(
            div()
                .id("find-bar")
                .role(Role::Toolbar)
                .aria_label(if bar.kind == BarKind::GoTo {
                    "Go to line"
                } else {
                    "Find and replace"
                })
                .flex_none()
                .flex()
                .flex_col()
                .bg(rgb(theme.find_bar))
                .child(first)
                .children(second),
        )
    }
}

/// A field of the bar: its text from where it is shown, the selection and the cursor.
/// `marked` is text that an input method composes: it stands in for the selection,
/// underlined, until it is committed.
fn render_field(
    id: &'static str,
    label: &'static str,
    field: &Field,
    focused: bool,
    marked: Option<&str>,
    theme: &Theme,
) -> impl IntoElement + use<> {
    let (text, cursor, selected) = (field.text(), field.cursor(), field.selection());
    let composed;
    let (text, cursor, selected, marked) = match marked {
        Some(marked) => {
            composed = format!(
                "{}{marked}{}",
                &text[..selected.start],
                &text[selected.end..]
            );
            let end = selected.start + marked.len();
            (composed.as_str(), end, end..end, selected.start..end)
        }
        None => (
            text,
            cursor,
            selected.clone(),
            selected.start..selected.start,
        ),
    };
    let before = &text[..cursor];
    let hidden = before.chars().count().saturating_sub(SHOWN_BEFORE_CURSOR);
    let shown = before.char_indices().nth(hidden).map_or(cursor, |(i, _)| i);
    let part = |range: std::ops::Range<usize>| {
        div()
            .flex_none()
            .child(text[range.start.max(shown)..range.end.max(shown)].to_owned())
    };
    let caret = focused.then(|| {
        div()
            .flex_none()
            .w(px(1.))
            .h(px(15.))
            .bg(rgb(theme.find_cursor))
    });
    let (caret_first, caret_last) = if cursor == selected.start {
        (caret, None)
    } else {
        (None, caret)
    };
    div()
        .id(id)
        .role(Role::TextInput)
        .aria_label(label)
        .aria_value(field.text().to_owned())
        .flex_none()
        .w(px(380.))
        .h(px(22.))
        .flex()
        .items_center()
        .px_2()
        .overflow_hidden()
        .bg(rgb(theme.background))
        .border_1()
        .rounded_sm()
        .border_color(rgb(if focused {
            theme.current_match
        } else {
            theme.background
        }))
        .child(part(0..marked.start))
        .child(part(marked).underline())
        .children(caret_first)
        .child(part(selected.clone()).bg(rgb(theme.selection)))
        .children(caret_last)
        .child(part(selected.end..text.len()))
}

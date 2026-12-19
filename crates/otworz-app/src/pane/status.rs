//! The status bar: where the file is, what happens to it, and what is in it (FR-UI-2).

use std::path::{Path, PathBuf};

use gpui::{Context, Keystroke, MouseButton, Role, Window, div, prelude::*, px, rgb, rgba};
use otworz_editor::{CaretPosition, Charset, Count, Encoding, LineEnding, Position};

use super::menu::Place;
use super::{Pane, STATUS_HEIGHT, State, format_bytes, format_percent};
use crate::settings::Settings;
use crate::theme::DARK;

const SEPARATOR: &str = "  ·  ";
const TEXT_SIZE: f32 = 12.;
/// Advance of one character, rounded up.
const COLUMN: f32 = 7.3;
/// Columns between the parts of the bar, and what one more folder takes.
const GAP: usize = 3;

/// A part of the path.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Crumb {
    label: String,
    path: PathBuf,
    /// The folder it is in, which is what a click shows.
    folder: PathBuf,
}

/// The root has no name of its own on Unix, so there the path starts below it.
fn crumbs(path: &Path) -> Vec<Crumb> {
    let mut crumbs: Vec<_> = path
        .ancestors()
        .filter_map(|path| {
            let (label, folder) = match path.file_name() {
                Some(name) => (name.to_string_lossy().into_owned(), path.parent()?),
                None => {
                    let drive = path.to_string_lossy();
                    (drive.trim_end_matches(['/', '\\']).to_owned(), path)
                }
            };
            (!label.is_empty()).then(|| Crumb {
                label,
                path: path.to_owned(),
                folder: folder.to_owned(),
            })
        })
        .collect();
    crumbs.reverse();
    crumbs
}

/// What there is room for.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    /// The first folder of the path that is shown.
    first_crumb: usize,
    details: usize,
    info: bool,
}

/// Decides what to leave out in a narrow window. The file name and messages stay. Then
/// count the details from the first to the last, then the size, then the folders from the
/// last to the first. All widths are in columns.
fn plan(room: usize, fixed: usize, details: &[usize], info: usize, crumbs: &[usize]) -> Plan {
    let mut room = room.saturating_sub(fixed);
    let mut take = |width: usize| {
        let fits = width + GAP <= room;
        room = if fits { room - width - GAP } else { 0 };
        fits
    };
    let details = details.iter().take_while(|w| take(**w)).count();
    let info = take(info);
    // The last one is the file.
    let folders = &crumbs[..crumbs.len().saturating_sub(1)];
    let shown = folders.iter().rev().take_while(|w| take(**w)).count();
    Plan {
        first_crumb: folders.len() - shown,
        details,
        info,
    }
}

/// What the bar shows at the width of the window.
struct Layout {
    crumbs: Vec<Crumb>,
    plan: Plan,
    info: String,
    messages: String,
    details: Vec<(Option<Place>, String)>,
}

fn columns(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

impl Pane {
    /// Everything in one line, for tests.
    #[cfg(test)]
    pub fn status(&self) -> String {
        let name = format!("{}{}", self.name, self.edited());
        let mut parts = vec![name];
        parts.extend(self.info());
        parts.extend(self.messages());
        parts.extend(self.details().into_iter().map(|(_, text)| text));
        parts.join(SEPARATOR)
    }

    fn edited(&self) -> &'static str {
        if self.modified { " (edited)" } else { "" }
    }

    /// About the whole file.
    fn info(&self) -> Vec<String> {
        let State::Open {
            size,
            index,
            navigator,
        } = &self.state
        else {
            return Vec::new();
        };
        let lines = match self.lines {
            Count::Estimate(_) if !index.is_complete() => index.line_count(),
            lines => lines,
        };
        let lines = match lines {
            Count::Exact(1) => "1 line".to_owned(),
            Count::Exact(n) => format!("{n} lines"),
            Count::Estimate(n) => format!(
                "~{n} lines, counting {}",
                format_percent(index.scanned(), *size)
            ),
        };
        let mut info = vec![format_bytes(*size), lines];
        if !self.fits(navigator) {
            info.push(format!("{:.0}%", 100. * navigator.position()));
        }
        info
    }

    pub(super) fn messages(&self) -> Vec<String> {
        let mut parts = Vec::new();
        match &self.state {
            State::Opening => parts.push("opening…".to_owned()),
            State::Failed(_) => {}
            State::Open { size, .. } => {
                parts.extend(self.saving_status(*size));
                if let Some(Position::Line { line, .. }) = self.going_to {
                    parts.push(format!("going to line {line} (Esc to cancel)"));
                }
            }
        }
        if self.outdated {
            // F5 since ADR-0028; Cmd+R and Ctrl+R open Replace.
            let msg = match self.external_change {
                Some(super::ExternalChange::Deleted) => "deleted on disk",
                Some(super::ExternalChange::Grew) => "changed on disk: grew (F5 to reload)",
                Some(super::ExternalChange::Shrank) => "changed on disk: shrank (F5 to reload)",
                Some(super::ExternalChange::Replaced) => "changed on disk: replaced (F5 to reload)",
                Some(super::ExternalChange::Modified) | None => "changed on disk (F5 to reload)",
            };
            parts.push(msg.to_owned());
        }
        if self.stalled {
            parts.push("the storage does not answer, waiting".to_owned());
        }
        parts.extend(self.note.clone());
        parts.extend(self.failure().cloned());
        parts
    }

    /// About the caret and the format, the most important first. The charset can be
    /// changed.
    pub(super) fn details(&self) -> Vec<(Option<Place>, String)> {
        let mut parts = Vec::new();
        if let (State::Open { .. }, Some(details)) = (&self.state, self.details) {
            let mut pos = describe_caret(&details.caret);
            if self.cursor_count > 1 {
                pos.push_str(&format!(" ({} cursors)", self.cursor_count));
            }
            parts.push((None, pos));
            if let Some(format) = details.format {
                let encoding = match (self.utf16, self.charset, format.encoding) {
                    (Some(utf16), Charset::Utf8, _) => utf16.name(),
                    (_, Charset::Utf8, Encoding::Utf8) => "UTF-8",
                    (_, Charset::Utf8, Encoding::Utf8Bom) => "UTF-8 with BOM",
                    (_, Charset::Utf8, Encoding::Utf16) => "UTF-16, shown as bytes",
                    (_, Charset::Utf8, Encoding::Other) => "not UTF-8",
                    (_, charset, _) => charset.name(),
                };
                // A guess can be wrong, so it does not look like a fact.
                let guess = if details.is_detected && !self.charset_is_chosen {
                    " (detected)"
                } else {
                    ""
                };
                parts.push((Some(Place::Charset), format!("{encoding}{guess}")));
                let line_ending = format.line_ending.map(|ending| match ending {
                    LineEnding::Lf => "LF",
                    LineEnding::CrLf => "CRLF",
                    LineEnding::Mixed { .. } => "LF and CRLF",
                    LineEnding::Cr => "CR",
                });
                parts.extend(line_ending.map(|text| (None, text.to_owned())));
            }
        }
        if let Some(language) = self.language {
            let guess = if self.tokens_exact {
                ""
            } else {
                " (colours approximate)"
            };
            parts.push((Some(Place::Language), format!("{}{guess}", language.name())));
        }
        // So that it is clear later too why there are no colours.
        if let Some(language) = self.lexer_too_slow {
            parts.push((
                Some(Place::Language),
                format!("{} (colours off)", language.name()),
            ));
        }
        parts
    }

    fn layout(&self, window: &Window) -> Layout {
        let crumbs = crumbs(&self.file.path);
        let info = self.info().join(SEPARATOR);
        let messages = self.messages().join(SEPARATOR);
        let details = self.details();
        let room = (f32::from(window.viewport_size().width) - 16.) / COLUMN;
        let name = columns(&self.name) + GAP + self.edited().len();
        let message = if messages.is_empty() {
            0
        } else {
            columns(&messages) + GAP
        };
        let plan = plan(
            room as usize,
            name + message,
            &details
                .iter()
                .map(|(_, text)| columns(text))
                .collect::<Vec<_>>(),
            columns(&info),
            &crumbs.iter().map(|c| columns(&c.label)).collect::<Vec<_>>(),
        );
        Layout {
            crumbs,
            plan,
            info,
            messages,
            details,
        }
    }

    /// The parts of the bar that open a menu and are shown, from left to right.
    fn places(&self, window: &Window) -> Vec<Place> {
        let Layout {
            crumbs,
            plan,
            details,
            ..
        } = self.layout(window);
        let path = crumbs
            .into_iter()
            .skip(plan.first_crumb)
            .map(|c| Place::Path {
                current: c.path,
                folder: c.folder,
            });
        let path = path.filter(|_| !self.untitled);
        let details = details.into_iter().take(plan.details);
        path.chain(details.filter_map(|(place, _)| place)).collect()
    }

    /// The keys of the bar (NFR-A11Y-3, ADR-0029). F6 brings them here, to the name of the
    /// file; the arrows go from part to part, and Enter, Space or Down opens the menu of
    /// one. Esc or F6 goes back to the text, and any other key goes back and does there
    /// what it does. Returns whether the key was used.
    pub(super) fn status_key(
        &mut self,
        key: &Keystroke,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let plain = !key.modifiers.modified();
        let Some(focus) = &self.status_focus else {
            if key.key != "f6" || !plain {
                return false;
            }
            let places = self.places(window);
            let file = places.iter().rfind(|p| matches!(p, Place::Path { .. }));
            self.status_focus = file.or(places.first()).cloned();
            if self.status_focus.is_none() {
                self.note = Some("nothing in the status bar to choose".to_owned());
            }
            return true;
        };
        let places = self.places(window);
        let Some(at) = places.iter().position(|p| p == focus).filter(|_| plain) else {
            // Not shown anymore, or a command.
            self.status_focus = None;
            return false;
        };
        match key.key.as_str() {
            "left" => self.status_focus = Some(places[at.saturating_sub(1)].clone()),
            "right" => self.status_focus = Some(places[(at + 1).min(places.len() - 1)].clone()),
            "enter" | "space" | "down" => self.toggle_menu(places[at].clone(), cx),
            "escape" | "f6" => self.status_focus = None,
            _ => {
                self.status_focus = None;
                return false;
            }
        }
        true
    }

    pub(super) fn render_status(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let Layout {
            crumbs,
            plan,
            info,
            messages,
            details,
        } = self.layout(window);
        let edited = self.edited();
        let theme = Settings::get(cx).theme(cx);
        // The red of a failure is the same in both themes, with white over it.
        let (background, text, faint, hover) = if self.failure().is_some() {
            let white = &DARK;
            let (faint, hover) = (white.bar_faint_alpha, white.bar_hover_alpha);
            (theme.failing, theme.failing_text, faint, hover)
        } else {
            let (faint, hover) = (theme.bar_faint_alpha, theme.bar_hover_alpha);
            (theme.bar, theme.bar_text, faint, hover)
        };

        let slash = || div().flex_none().text_color(rgba(faint)).child("/");
        let mut path = div().flex_none().flex().items_center();
        if plan.first_crumb > 0 {
            path = path.child(div().flex_none().text_color(rgba(faint)).child("…"));
        }
        for (i, crumb) in crumbs.into_iter().enumerate().skip(plan.first_crumb) {
            if self.untitled {
                // In no folder, so there is nothing to list.
                path = path.child(div().flex_none().child(crumb.label));
                continue;
            }
            let place = Place::Path {
                current: crumb.path,
                folder: crumb.folder,
            };
            let button = self.button(("path", i).into(), crumb.label, place, hover, cx);
            path = path.child(slash()).child(button);
        }
        let mut shown = Vec::with_capacity(plan.details);
        for (place, text) in details.into_iter().take(plan.details) {
            shown.push(match place {
                Some(place) => {
                    let id = match place {
                        Place::Language => "language",
                        _ => "charset",
                    };
                    self.button(id.into(), text, place, hover, cx)
                        .into_any_element()
                }
                None => div().flex_none().child(text).into_any_element(),
            });
        }
        div()
            .id("status-bar")
            .role(Role::Status)
            .aria_label("Status bar")
            .h(px(STATUS_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px_2()
            .gap_4()
            .whitespace_nowrap()
            .overflow_hidden()
            .bg(rgb(background))
            .text_color(rgb(text))
            .text_size(px(TEXT_SIZE))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_menu();
                    cx.notify();
                }),
            )
            .child(path.child(edited))
            .when(plan.info && !info.is_empty(), |d| {
                d.child(div().flex_none().text_color(rgba(faint)).child(info))
            })
            .when(!messages.is_empty(), |d| {
                d.child(div().flex_none().child(messages))
            })
            .child(div().flex_1())
            .children(shown)
    }

    /// Opens a menu.
    fn button(
        &self,
        id: gpui::ElementId,
        label: String,
        place: Place,
        hover: u32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_open = self.menu.as_ref().is_some_and(|menu| menu.place == place);
        let has_keys = self.status_focus.as_ref() == Some(&place);
        let menu = is_open.then(|| self.render_menu(cx)).flatten();
        let a11y_label = match &place {
            Place::Charset => format!("Encoding: {label}"),
            Place::Language => format!("Syntax highlighting: {label}"),
            Place::Path { .. } => format!("Folder: {label}"),
            Place::Text { .. } => label.clone(),
        };
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(a11y_label)
            .aria_expanded(is_open)
            .flex_none()
            .relative()
            .px_1()
            .rounded_sm()
            .cursor_pointer()
            .when(is_open || has_keys, |d| d.bg(rgba(hover)))
            .when(has_keys && !is_open, |d| d.underline())
            .hover(move |d| d.bg(rgba(hover)))
            .child(label)
            .children(menu)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_menu(place.clone(), cx);
                    cx.notify();
                }),
            )
    }
}

/// As in the go-to bar, so that the same text leads back there. When there is a
/// selection, its size follows in parentheses (FR-UI-14).
pub(super) fn describe_caret(caret: &CaretPosition) -> String {
    let line = match caret.line {
        Count::Exact(n) => n.to_string(),
        Count::Estimate(n) => format!("~{n}"),
    };
    let mut text = match caret.column {
        Some(column) => format!("{line}:{column}"),
        None => format!("{line}, @{}", caret.offset),
    };
    if let Some(sel) = caret.selection {
        let size = match sel.chars {
            Some(1) => "1 char".to_owned(),
            Some(n) => format!("{n} chars"),
            None => format_bytes(sel.bytes),
        };
        match sel.lines {
            Count::Exact(n) if n > 1 => {
                text.push_str(&format!(" ({size}, {n} lines)"));
            }
            Count::Estimate(n) if n > 1 => {
                text.push_str(&format!(" ({size}, ~{n} lines)"));
            }
            _ => {
                text.push_str(&format!(" ({size})"));
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: FR-UI-2, FR-UI-14
    #[test]
    fn numbers_that_are_not_certain_are_marked() {
        let mut caret = CaretPosition {
            offset: 5_000_000,
            line: Count::Estimate(1200),
            column: None,
            selection: None,
        };
        assert_eq!(describe_caret(&caret), "~1200, @5000000");
        caret.line = Count::Exact(12);
        caret.column = Some(5);
        assert_eq!(describe_caret(&caret), "12:5");
        caret.selection = Some(otworz_editor::SelectionSize {
            bytes: 3,
            chars: Some(3),
            lines: Count::Exact(1),
        });
        assert_eq!(describe_caret(&caret), "12:5 (3 chars)");
        caret.selection = Some(otworz_editor::SelectionSize {
            bytes: 12,
            chars: Some(10),
            lines: Count::Exact(2),
        });
        assert_eq!(describe_caret(&caret), "12:5 (10 chars, 2 lines)");
        caret.selection = Some(otworz_editor::SelectionSize {
            bytes: 200_000,
            chars: None,
            lines: Count::Estimate(500),
        });
        assert_eq!(describe_caret(&caret), "12:5 (200.0 kB, ~500 lines)");
    }

    // covers: FR-UI-6
    #[cfg(unix)]
    #[test]
    fn a_path_has_a_part_for_each_folder() {
        let found = crumbs(Path::new("/Users/me/a.txt"));
        let found: Vec<_> = found
            .iter()
            .map(|c| {
                (
                    &c.label[..],
                    c.path.to_str().unwrap(),
                    c.folder.to_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("Users", "/Users", "/"),
                ("me", "/Users/me", "/Users"),
                ("a.txt", "/Users/me/a.txt", "/Users/me"),
            ]
        );
    }

    // covers: FR-UI-2, FR-UI-6
    #[test]
    fn a_narrow_window_leaves_out_the_folders_first() {
        // Details of 4 and 5 columns, 10 for the size, folders of 5 and 7, the file of 9.
        let plan = |room| plan(room, 20, &[4, 5], 10, &[5, 7, 9]);
        let expect = |first_crumb, details, info| Plan {
            first_crumb,
            details,
            info,
        };
        assert_eq!(plan(1000), expect(0, 2, true));
        assert_eq!(plan(66), expect(0, 2, true));
        assert_eq!(plan(65), expect(1, 2, true));
        assert_eq!(plan(57), expect(2, 2, true));
        assert_eq!(plan(47), expect(2, 2, false));
        assert_eq!(plan(34), expect(2, 1, false));
        assert_eq!(plan(0), expect(2, 0, false));
    }
}

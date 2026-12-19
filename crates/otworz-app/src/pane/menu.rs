//! The lists that open above the status bar: folders to choose a file from (ADR-0019), and
//! charsets (ADR-0018). Also the menu that a right click on the text opens (FR-UI-8).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use futures::channel::oneshot;
use gpui::{
    Anchor, AnyElement, Context, Keystroke, MouseButton, Pixels, Point, Role, ScrollEvent,
    SharedString, anchored, deferred, div, prelude::*, px, rgb,
};
use otworz_editor::{Action, Charset, Language};
use otworz_storage::IoCtx;
use otworz_storage::folder::{self, Folder};

use super::{Pane, PaneEvent, STATUS_HEIGHT, State, file_name};
use crate::settings::Settings;

const ROW_HEIGHT: f32 = 24.;
const SEPARATOR_HEIGHT: f32 = 9.;
const MAX_ROWS: usize = 16;
/// In all folders that are open in one menu.
const MAX_ITEMS: usize = 50_000;
/// Each one is a thread, and stays one for as long as the storage does not answer.
const MAX_LISTINGS: usize = 8;

static LISTINGS: AtomicUsize = AtomicUsize::new(0);

pub struct Menu {
    pub place: Place,
    /// Answers for an earlier menu are dropped.
    id: u64,
    items: Vec<Item>,
    chosen: usize,
    /// The first item on the screen.
    first: usize,
    /// Rows on the screen.
    rows: usize,
    wheel: f32,
    /// The chosen item is shown. A menu at the text shows none until the mouse or a key
    /// points at one, as menus of the system do.
    pointing: bool,
}

/// What the menu belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A part of the path, with the folder to list.
    Path {
        current: PathBuf,
        folder: PathBuf,
    },
    Charset,
    /// Choosing the syntax language manually (FR-SYN-3).
    Language,
    /// Opened by a right click at this point of the window.
    Text {
        at: Point<Pixels>,
    },
}

struct Item {
    depth: usize,
    label: SharedString,
    what: What,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum What {
    Charset(Charset),
    Language(Option<Language>),
    File(PathBuf),
    Folder(PathBuf, Content),
    /// Cannot be chosen if it is off.
    Command(Command, bool),
    /// Cannot be chosen.
    Note,
    Separator,
}

/// What the menu at the text and the main menu can do to a file. Each is also a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Cut,
    Copy,
    Paste,
    SelectAll,
    Undo,
    Redo,
    DuplicateLines,
    DeleteLines,
    MoveLinesUp,
    MoveLinesDown,
    ToggleComment,
    AddCursorAbove,
    AddCursorBelow,
    AddNextOccurrence,
    SelectAllOccurrences,
    ConvertToLf,
    ConvertToCrLf,
    ConvertToUtf8,
    FollowTail,
    Find,
    Replace,
    FindNext,
    FindPrevious,
    Save,
    SaveAs,
}

impl Command {
    /// Whether it is for any text: the find bar does it to its own while it has the keys.
    pub fn edits_text(self) -> bool {
        matches!(
            self,
            Self::Cut | Self::Copy | Self::Paste | Self::SelectAll | Self::Undo | Self::Redo
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::SelectAll => "Select All",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::DuplicateLines => "Duplicate Line",
            Self::DeleteLines => "Delete Line",
            Self::MoveLinesUp => "Move Line Up",
            Self::MoveLinesDown => "Move Line Down",
            Self::ToggleComment => "Toggle Line Comment",
            Self::AddCursorAbove => "Add Cursor Above",
            Self::AddCursorBelow => "Add Cursor Below",
            Self::AddNextOccurrence => "Add Next Occurrence",
            Self::SelectAllOccurrences => "Select All Occurrences",
            Self::ConvertToLf => "Convert Line Endings to LF",
            Self::ConvertToCrLf => "Convert Line Endings to CRLF",
            Self::ConvertToUtf8 => "Convert Encoding to UTF-8",
            Self::FollowTail => "Follow Tail",
            Self::Find => "Find",
            Self::Replace => "Replace",
            Self::FindNext => "Find Next",
            Self::FindPrevious => "Find Previous",
            Self::Save => "Save File",
            Self::SaveAs => "Save As…",
        }
    }

    /// The key, written as the system writes it in its own menus.
    pub fn keys(self) -> &'static str {
        let mac = cfg!(target_os = "macos");
        match self {
            Self::Cut if mac => "⌘X",
            Self::Copy if mac => "⌘C",
            Self::Paste if mac => "⌘V",
            Self::SelectAll if mac => "⌘A",
            Self::Undo if mac => "⌘Z",
            Self::Redo if mac => "⇧⌘Z",
            Self::DuplicateLines if mac => "⌘D",
            Self::DeleteLines if mac => "⇧⌘K",
            Self::MoveLinesUp if mac => "⌥↑",
            Self::MoveLinesDown if mac => "⌥↓",
            Self::ToggleComment if mac => "⌘/",
            Self::AddCursorAbove if mac => "⌥⌘↑",
            Self::AddCursorBelow if mac => "⌥⌘↓",
            Self::AddNextOccurrence if mac => "⇧⌘D",
            Self::SelectAllOccurrences if mac => "⇧⌘L",
            Self::ConvertToLf | Self::ConvertToCrLf | Self::ConvertToUtf8 | Self::FollowTail => "",
            Self::Find if mac => "⌘F",
            Self::Replace if mac => "⌘R",
            Self::FindNext if mac => "⌘G",
            Self::FindPrevious if mac => "⇧⌘G",
            Self::Save if mac => "⌘S",
            Self::SaveAs if mac => "⇧⌘S",
            Self::Cut => "Ctrl+X",
            Self::Copy => "Ctrl+C",
            Self::Paste => "Ctrl+V",
            Self::SelectAll => "Ctrl+A",
            Self::Undo => "Ctrl+Z",
            Self::Redo => "Ctrl+Y",
            Self::DuplicateLines => "Ctrl+D",
            Self::DeleteLines => "Ctrl+Shift+K",
            Self::MoveLinesUp => "Alt+Up",
            Self::MoveLinesDown => "Alt+Down",
            Self::ToggleComment => "Ctrl+/",
            Self::AddCursorAbove => "Ctrl+Alt+Up",
            Self::AddCursorBelow => "Ctrl+Alt+Down",
            Self::AddNextOccurrence => "Ctrl+Shift+D",
            Self::SelectAllOccurrences => "Ctrl+Shift+L",
            Self::Find => "Ctrl+F",
            Self::Replace => "Ctrl+R",
            Self::FindNext => "F3",
            Self::FindPrevious => "Shift+F3",
            Self::Save => "Ctrl+S",
            Self::SaveAs => "Ctrl+Shift+S",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    Closed,
    Reading,
    Open,
}

impl Item {
    fn note(depth: usize, text: impl Into<SharedString>) -> Self {
        Self {
            depth,
            label: text.into(),
            what: What::Note,
        }
    }

    fn can_be_chosen(&self) -> bool {
        !matches!(
            self.what,
            What::Note | What::Separator | What::Command(_, false)
        )
    }

    fn path(&self) -> Option<&Path> {
        match &self.what {
            What::File(path) | What::Folder(path, _) => Some(path),
            _ => None,
        }
    }
}

impl Menu {
    fn choose(&mut self, index: usize) {
        self.chosen = index.min(self.items.len().saturating_sub(1));
        self.first = self
            .first
            .clamp((self.chosen + 1).saturating_sub(self.rows), self.chosen);
    }

    /// The next item that can be chosen, from `from` on.
    fn step(&self, from: usize, down: bool) -> Option<usize> {
        let can_be_chosen = |i: &usize| self.items[*i].can_be_chosen();
        if down {
            (from..self.items.len()).find(can_be_chosen)
        } else {
            (0..self.items.len().min(from + 1))
                .rev()
                .find(can_be_chosen)
        }
    }

    fn go(&mut self, index: usize, down: bool) {
        self.pointing = true;
        let index = index.min(self.items.len().saturating_sub(1));
        if let Some(i) = self.step(index, down).or_else(|| self.step(index, !down)) {
            self.choose(i);
        }
    }

    /// The items inside the folder at `index`.
    fn inside(&self, index: usize) -> usize {
        let depth = self.items[index].depth;
        let inside = self.items[index + 1..].iter();
        inside.take_while(|item| item.depth > depth).count()
    }

    fn parent(&self, index: usize) -> Option<usize> {
        let depth = self.items[index].depth;
        (0..index).rev().find(|i| self.items[*i].depth < depth)
    }

    fn close_folder(&mut self, index: usize) {
        let inside = self.inside(index);
        self.items.drain(index + 1..=index + inside);
        if let What::Folder(_, content) = &mut self.items[index].what {
            *content = Content::Closed;
        }
        if self.chosen > index {
            self.chosen = self.chosen.saturating_sub(inside).max(index);
        }
        self.choose(self.chosen);
    }

    fn listed(&mut self, folder: &Path, result: io::Result<Folder>) {
        let Place::Path {
            current,
            folder: root,
        } = &self.place
        else {
            return;
        };
        let reading = |item: &Item| matches!(&item.what, What::Folder(path, Content::Reading) if path == folder);
        let parent = self.items.iter().position(reading);
        let depth = match parent {
            Some(i) => self.items[i].depth + 1,
            None if folder == root => 0,
            None => return, // closed meanwhile
        };
        let mut items = Vec::new();
        match result {
            Ok(Folder {
                mut entries,
                has_more,
            }) => {
                let room = MAX_ITEMS.saturating_sub(self.items.len());
                let has_more = has_more || entries.len() > room;
                entries.truncate(room);
                let count = entries.len();
                items.extend(entries.into_iter().map(|entry| {
                    let path = folder.join(&entry.name);
                    Item {
                        depth,
                        label: entry.name.to_string_lossy().into_owned().into(),
                        what: if entry.is_folder {
                            What::Folder(path, Content::Closed)
                        } else {
                            What::File(path)
                        },
                    }
                }));
                if has_more {
                    let note = format!("there is more than these {count}");
                    items.push(Item::note(depth, note));
                } else if count == 0 {
                    items.push(Item::note(depth, "empty"));
                }
            }
            Err(e) => items.push(Item::note(depth, format!("cannot read this folder: {e}"))),
        }
        let count = items.len();
        match parent {
            Some(i) => {
                if let What::Folder(_, content) = &mut self.items[i].what {
                    *content = Content::Open;
                }
                self.items.splice(i + 1..=i, items);
                if self.chosen > i {
                    self.chosen += count;
                    self.first += if self.first > i { count } else { 0 };
                }
                // Show as much of the folder as possible.
                let last = (i + count).min(i + self.rows.saturating_sub(1));
                self.first = self.first.max((last + 1).saturating_sub(self.rows));
            }
            None => {
                let here = items.iter().position(|i| i.path() == Some(current));
                self.items = items;
                let here = here.or_else(|| self.step(0, true)).unwrap_or(0);
                self.first = here.saturating_sub(self.rows / 2);
                self.choose(here);
            }
        }
    }
}

impl Pane {
    /// Opens the menu, or closes it if it is open there already.
    pub(super) fn toggle_menu(&mut self, place: Place, cx: &mut Context<Self>) {
        let same = self.menu.take().is_some_and(|menu| menu.place == place);
        if same || self.question.is_some() {
            return;
        }
        self.menus += 1;
        let (items, chosen) = match &place {
            Place::Charset => {
                let items = Charset::ALL.map(|charset| Item {
                    depth: 0,
                    label: charset.name().into(),
                    what: What::Charset(charset),
                });
                let chosen = Charset::ALL.iter().position(|c| *c == self.charset);
                (items.into(), chosen.unwrap_or(0))
            }
            Place::Language => {
                let mut items = Vec::with_capacity(1 + Language::ALL.len());
                items.push(Item {
                    depth: 0,
                    label: "Plain Text".into(),
                    what: What::Language(None),
                });
                items.extend(Language::ALL.iter().copied().map(|lang| Item {
                    depth: 0,
                    label: lang.name().into(),
                    what: What::Language(Some(lang)),
                }));
                let chosen = self
                    .language
                    .and_then(|l| Language::ALL.iter().position(|c| *c == l).map(|i| i + 1))
                    .unwrap_or(0);
                (items, chosen)
            }
            Place::Path { .. } => (vec![Item::note(0, "reading…")], 0),
            Place::Text { .. } => return,
        };
        self.menu = Some(Menu {
            place: place.clone(),
            id: self.menus,
            items,
            chosen,
            first: 0,
            rows: MAX_ROWS,
            wheel: 0.,
            pointing: true,
        });
        if let Place::Path { folder, .. } = place {
            self.list(folder, cx);
        }
    }

    /// Opens the menu of the text at a point of the window, instead of any other menu.
    /// Cut and Copy are off if nothing is selected.
    pub(super) fn open_text_menu(&mut self, at: Point<Pixels>, selected: bool) {
        if self.question.is_some() {
            return;
        }
        self.menus += 1;
        let command = |command: Command, on: bool| Item {
            depth: 0,
            label: command.label().into(),
            what: What::Command(command, on),
        };
        let separator = Item {
            depth: 0,
            label: "".into(),
            what: What::Separator,
        };
        self.menu = Some(Menu {
            place: Place::Text { at },
            id: self.menus,
            items: vec![
                command(Command::Cut, selected),
                command(Command::Copy, selected),
                command(Command::Paste, true),
                separator,
                command(Command::SelectAll, true),
            ],
            chosen: 0,
            first: 0,
            rows: MAX_ROWS,
            wheel: 0.,
            pointing: false,
        });
    }

    pub(super) fn text_menu_is_open(&self) -> bool {
        matches!(&self.menu, Some(menu) if matches!(menu.place, Place::Text { .. }))
    }

    pub(super) fn close_menu(&mut self) {
        self.menu = None;
    }

    /// Reads a folder in the background.
    fn list(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let id = self.menus;
        let (found, result) = oneshot::channel();
        let path = folder.clone();
        let busy = LISTINGS.fetch_add(1, Ordering::Relaxed) >= MAX_LISTINGS;
        let started = !busy
            && thread::Builder::new()
                .name("otworz-folder".to_owned())
                .spawn(move || {
                    let io = IoCtx::for_background_thread();
                    // Nobody listens if the menu is closed.
                    let _ = found.send(folder::list(&io, &path));
                    LISTINGS.fetch_sub(1, Ordering::Relaxed);
                })
                .is_ok();
        if !started {
            LISTINGS.fetch_sub(1, Ordering::Relaxed);
        }
        cx.spawn(async move |this, cx| {
            let no_answer = || Err(io::Error::other("the storage does not answer"));
            let result = result.await.unwrap_or_else(|_| no_answer());
            // Fails only if the tab is closed.
            let _ = this.update(cx, |this, cx| {
                if let Some(menu) = this.menu.as_mut().filter(|menu| menu.id == id) {
                    menu.listed(&folder, result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// All keys belong to the menu while there is one, except commands.
    pub(super) fn menu_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(menu) = &mut self.menu else {
            return false;
        };
        if key.modifiers.secondary(cx) || key.modifiers.control {
            self.menu = None;
            return false;
        }
        let (chosen, last) = (menu.chosen, menu.items.len().saturating_sub(1));
        match key.key.as_str() {
            "escape" => self.menu = None,
            // Nothing is chosen yet: the first or the last item is next.
            "up" | "end" if !menu.pointing => menu.go(last, false),
            "down" | "home" if !menu.pointing => menu.go(0, true),
            "enter" if !menu.pointing => {}
            "up" => menu.go(chosen.saturating_sub(1), false),
            "down" => menu.go(chosen + 1, true),
            "pageup" => menu.go(chosen.saturating_sub(menu.rows), false),
            "pagedown" => menu.go(chosen + menu.rows, true),
            "home" => menu.go(0, true),
            "end" => menu.go(last, false),
            "left" => match &menu.items[chosen].what {
                What::Folder(_, Content::Open) => menu.close_folder(chosen),
                _ => {
                    if let Some(parent) = menu.parent(chosen) {
                        menu.choose(parent);
                    }
                }
            },
            "right" => match &menu.items[chosen].what {
                What::Folder(_, Content::Open) => menu.go(chosen + 1, true),
                What::Folder(_, Content::Closed) => self.pick(chosen, cx),
                _ => {}
            },
            "enter" => self.pick(chosen, cx),
            _ => {
                // The next item that starts with this letter.
                let letter = key.key_char.as_ref().map(|c| c.to_lowercase());
                let Some(letter) = letter.filter(|c| !c.is_empty()) else {
                    return true;
                };
                let count = menu.items.len();
                // From the first item if none is chosen yet.
                let from = if menu.pointing { chosen + 1 } else { 0 };
                let found = (0..count).map(|n| (from + n) % count).find(|i| {
                    let item = &menu.items[*i];
                    item.can_be_chosen() && item.label.to_lowercase().starts_with(&letter)
                });
                if let Some(found) = found {
                    menu.pointing = true;
                    menu.choose(found);
                }
            }
        }
        true
    }

    /// Does what an item is for.
    fn pick(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.menu else { return };
        let Some(item) = menu.items.get_mut(index) else {
            return;
        };
        match &mut item.what {
            What::Note | What::Separator | What::Command(_, false) => {}
            What::Command(command, true) => {
                let command = *command;
                self.menu = None;
                self.run(command, cx);
            }
            What::Charset(charset) => {
                let charset = *charset;
                self.menu = None;
                self.set_charset(charset);
            }
            What::Language(language) => {
                let language = *language;
                self.menu = None;
                self.set_language(language);
            }
            What::File(path) => {
                let path = std::mem::take(path);
                self.menu = None;
                if path != self.file.path {
                    cx.emit(PaneEvent::Open(path));
                }
            }
            What::Folder(path, content @ Content::Closed) => {
                let path = path.clone();
                *content = Content::Reading;
                menu.choose(index);
                self.list(path, cx);
            }
            What::Folder(_, Content::Open) => {
                menu.choose(index);
                menu.close_folder(index);
            }
            What::Folder(_, Content::Reading) => {}
        }
    }

    /// Reads the file in another way. Nothing in it changes.
    pub(super) fn set_charset(&mut self, charset: Charset) {
        let (Some(session), State::Open { .. }) = (&self.session, &self.state) else {
            return;
        };
        if !session.act(Action::SetCharset(charset), None) {
            self.note = Some("the storage does not answer".to_owned());
            return;
        }
        self.charset = charset;
        self.charset_is_chosen = true;
        self.navigate(|n| n.refresh());
        self.search_again();
    }

    /// Manually overrides the syntax language (FR-SYN-3).
    pub fn set_language(&mut self, language: Option<Language>) {
        if !self.perform(Action::SetLanguage(language)) {
            return;
        }
        self.language = language;
        self.lexer_too_slow = None;
        self.navigate(|n| n.refresh());
    }

    pub(super) fn fit_menu(&mut self, height: f32) {
        if let Some(menu) = &mut self.menu {
            // Room for the title and the borders.
            let rows = ((height - STATUS_HEIGHT - 2. * ROW_HEIGHT) / ROW_HEIGHT) as usize;
            menu.rows = rows.clamp(1, MAX_ROWS);
            menu.first = menu.first.min(menu.items.len().saturating_sub(menu.rows));
        }
    }

    /// Put a menu of the status bar into the element that it belongs to: it opens upwards
    /// from there. The menu of the text can be anywhere: it opens at its point.
    pub(super) fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let theme = Settings::get(cx).theme(cx);
        let at_text = match menu.place {
            Place::Text { at } => Some(at),
            _ => None,
        };
        let shown = menu
            .items
            .iter()
            .enumerate()
            .skip(menu.first)
            .take(menu.rows);
        let rows = shown.map(|(i, item)| {
            if item.what == What::Separator {
                let line = div().h(px(1.)).mx_2().bg(rgb(theme.menu_border));
                return div()
                    .id(("item", i))
                    .h(px(SEPARATOR_HEIGHT))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(line);
            }
            let sign = match &item.what {
                What::Folder(_, Content::Closed) => "▸",
                What::Folder(..) => "▾",
                What::Charset(charset) if *charset == self.charset => "✓",
                What::Language(language) if *language == self.language => "✓",
                _ => "",
            };
            let hint = match &item.what {
                What::Charset(charset) => charset.region(),
                What::Command(command, _) => command.keys(),
                _ => "",
            };
            let active = item.can_be_chosen();
            div()
                .id(("item", i))
                .role(Role::MenuItem)
                .aria_label(item.label.clone())
                .h(px(ROW_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .pl(px(8. + 16. * item.depth as f32))
                .pr_3()
                .rounded_sm()
                .when(!active, |d| d.text_color(rgb(theme.menu_faint)))
                .when(active, |d| d.cursor_pointer())
                .when(i == menu.chosen && active && menu.pointing, |d| {
                    d.bg(rgb(theme.menu_chosen))
                })
                // Commands have no signs.
                .when(at_text.is_none(), |d| {
                    d.child(div().w(px(12.)).flex_none().child(sign))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(item.label.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(theme.menu_faint))
                        .child(hint),
                )
                // The mouse chooses, as in the menus of the system.
                .when(at_text.is_some() && active, |d| {
                    d.on_mouse_move(cx.listener(move |this, _, _, cx| {
                        let Some(menu) = &mut this.menu else { return };
                        if menu.chosen != i || !menu.pointing {
                            menu.pointing = true;
                            menu.choose(i);
                            cx.notify();
                        }
                    }))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pick(i, cx);
                    cx.notify();
                }))
        });
        let title = match &menu.place {
            Place::Charset => Some("Read the file as (it is not converted)".to_owned()),
            Place::Language => Some("Syntax highlighting".to_owned()),
            Place::Path { folder, .. } => Some(file_name(folder)),
            Place::Text { .. } => None,
        };
        let right_aligned = matches!(menu.place, Place::Charset | Place::Language);
        let corner = if right_aligned {
            Anchor::BottomRight
        } else {
            Anchor::BottomLeft
        };
        let menu_label = title.clone().unwrap_or_else(|| "Context menu".to_owned());
        let list = div()
            .id("menu")
            .role(Role::Menu)
            .aria_label(menu_label)
            .occlude()
            .w(px(if at_text.is_some() { 220. } else { 340. }))
            .flex()
            .flex_col()
            .p_1()
            .bg(rgb(theme.menu))
            .border(px(1.))
            .border_color(rgb(theme.menu_border))
            .rounded_md()
            .text_color(rgb(theme.text))
            .children(title.map(|title| {
                div()
                    .px_2()
                    .pb_1()
                    .truncate()
                    .text_color(rgb(theme.menu_faint))
                    .child(title)
            }))
            .children(rows)
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let Some(menu) = &mut this.menu else { return };
                menu.wheel -= f32::from(event.delta.pixel_delta(px(ROW_HEIGHT)).y);
                let rows = (menu.wheel / ROW_HEIGHT).trunc();
                menu.wheel -= rows * ROW_HEIGHT;
                let last = menu.items.len().saturating_sub(menu.rows);
                menu.first = menu.first.saturating_add_signed(rows as isize).min(last);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    // The status bar looks after its own menus: the same place closes them.
                    let bar = window.viewport_size().height - px(STATUS_HEIGHT);
                    if event.position.y < bar || this.text_menu_is_open() {
                        this.close_menu();
                        cx.notify();
                    }
                }),
            );
        if let Some(at) = at_text {
            let list = anchored()
                .position(at)
                .offset(gpui::point(px(2.), px(2.)))
                .snap_to_window_with_margin(px(4.))
                .child(list);
            return Some(deferred(list).into_any_element());
        }
        let list = anchored()
            .anchor(corner)
            .offset(gpui::point(px(0.), px(-2.)))
            .snap_to_window_with_margin(px(4.))
            .child(list);
        // Drawn last, so it is above the text and not cut off by the status bar.
        let at = div().absolute().top_0();
        let at = if right_aligned {
            at.right_0()
        } else {
            at.left_0()
        };
        Some(at.child(deferred(list)).into_any_element())
    }

    /// The items on the screen, for tests.
    #[cfg(test)]
    pub fn menu_items(&self) -> Vec<String> {
        let Some(menu) = &self.menu else {
            return Vec::new();
        };
        let shown = menu
            .items
            .iter()
            .enumerate()
            .skip(menu.first)
            .take(menu.rows);
        shown
            .map(|(i, item)| {
                let mark = if i == menu.chosen && menu.pointing {
                    ">"
                } else {
                    ""
                };
                let label = &item.label;
                match item.what {
                    What::Separator => "-".to_owned(),
                    What::Command(command, on) => {
                        let off = if on { "" } else { " (off)" };
                        format!("{mark}{label} {}{off}", command.keys())
                    }
                    _ => format!("{}{mark}{label}", "  ".repeat(item.depth)),
                }
            })
            .collect()
    }

    /// No folder is being read.
    #[cfg(test)]
    pub fn menu_is_ready(&self) -> bool {
        let reading = |item: &Item| {
            matches!(item.what, What::Folder(_, Content::Reading)) || item.label == "reading…"
        };
        !self.menu.iter().flat_map(|m| &m.items).any(reading)
    }
}

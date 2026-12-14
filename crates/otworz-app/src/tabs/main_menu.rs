//! The main menu behind ☰ in the title bar (FR-UI-12, ADR-0024): File, Edit, View and Help,
//! each a submenu, with Open Recent a submenu of File and Theme one of View.
//!
//! Submenus open to the right of their item when the mouse rests on it, as in the menus of
//! the system. The arrow keys, Enter and Escape work too. A click anywhere outside closes
//! the menu and does nothing else.
//!
//! Choosing an item closes the menu, except the font size items (ADR-0026).

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, Role, Toggled, Window, anchored, deferred, div, point, prelude::*, px, rgb,
};

use super::{MAC, TITLE_HEIGHT, Tabs};
use crate::pane::{Command, file_name};
use crate::settings::{DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE, Settings};
use crate::theme::ThemeName;

/// Where Help › Report an Issue goes, in the browser.
pub const ISSUES: &str = "https://github.com/mrk-andreev/otworz/issues/new";
/// On macOS right of the buttons to close, minimize and zoom.
pub const BURGER_LEFT: f32 = if MAC { 84. } else { 10. };
pub const BURGER_SIZE: f32 = 24.;
const GAP: f32 = 4.;
const PADDING: f32 = 4.;
const ROW: f32 = 26.;
const SEPARATOR: f32 = 9.;
/// Of the top level, of File, Edit, View and Help, of the list of recent files and of the
/// themes.
const MENU_WIDTH: f32 = 180.;
const SUBMENU_WIDTH: f32 = 270.;
const RECENT_WIDTH: f32 = 400.;
const THEMES_WIDTH: f32 = 150.;
/// Left of the label, for the mark of the chosen theme.
const CHECK_WIDTH: f32 = 14.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    NewFile,
    NewWindow,
    Open,
    OpenRecent(PathBuf),
    ClearRecent,
    CloseTab,
    CloseWindow,
    /// To the file in the active tab.
    Pane(Command),
    Theme(ThemeName),
    /// Turns soft wrap on or off (FR-VIEW-6, ADR-0033).
    SoftWrap,
    /// Turns visible whitespace marks on or off (FR-VIEW-10).
    ShowWhitespace,
    /// Larger or smaller by this many pixels, or 0 for the default.
    FontSize(i8),
    ReportIssue,
}

impl Action {
    /// The font size is changed in steps, watching the text, so the menu stays open for
    /// the next one.
    pub fn keeps_menu_open(&self) -> bool {
        matches!(self, Action::FontSize(_))
    }
}

pub struct Entry {
    label: String,
    /// Dimmed after the label: the folder of a recent file.
    detail: Option<String>,
    keys: &'static str,
    /// `Some` for one of a choice, or for something that is on or off: whether it is
    /// chosen, or on.
    checked: Option<bool>,
    kind: Kind,
}

enum Kind {
    /// `None` is shown, but off.
    Action(Option<Action>),
    /// Its entries, and how wide they are drawn.
    Submenu(Vec<Entry>, f32),
    Separator,
}

impl Entry {
    fn action(label: &str, keys: &'static str, action: Option<Action>) -> Self {
        Self {
            label: label.to_owned(),
            detail: None,
            keys,
            checked: None,
            kind: Kind::Action(action),
        }
    }

    fn submenu(label: &str, entries: Vec<Entry>, width: f32) -> Self {
        Self {
            label: label.to_owned(),
            detail: None,
            keys: "",
            checked: None,
            kind: Kind::Submenu(entries, width),
        }
    }

    const SEPARATOR: Self = Self {
        label: String::new(),
        detail: None,
        keys: "",
        checked: None,
        kind: Kind::Separator,
    };

    fn can_be_chosen(&self) -> bool {
        matches!(self.kind, Kind::Action(Some(_)) | Kind::Submenu(..))
    }

    fn height(&self) -> f32 {
        match self.kind {
            Kind::Separator => SEPARATOR,
            _ => ROW,
        }
    }
}

/// The key as the system writes it in its own menus.
fn keys(mac: &'static str, other: &'static str) -> &'static str {
    if MAC { mac } else { other }
}

/// What the menu has. `tab`: the window has a tab; `can`: whether a command would do
/// something in it now.
pub fn entries(
    tab: bool,
    following: bool,
    can: impl Fn(Command) -> bool,
    recent: &[PathBuf],
    settings: Settings,
) -> Vec<Entry> {
    let command =
        |c: Command| Entry::action(c.label(), c.keys(), can(c).then_some(Action::Pane(c)));
    let mut recents: Vec<Entry> = recent
        .iter()
        .map(|path| Entry {
            label: file_name(path),
            detail: path.parent().map(|folder| folder.display().to_string()),
            keys: "",
            checked: None,
            kind: Kind::Action(Some(Action::OpenRecent(path.clone()))),
        })
        .collect();
    if recents.is_empty() {
        recents.push(Entry::action("No recent files", "", None));
    }
    recents.push(Entry::SEPARATOR);
    let clear = (!recent.is_empty()).then_some(Action::ClearRecent);
    recents.push(Entry::action("Clear Recently Opened", "", clear));
    let file = vec![
        Entry::action("New File", keys("⌘T", "Ctrl+T"), Some(Action::NewFile)),
        Entry::action("New Window", keys("⌘N", "Ctrl+N"), Some(Action::NewWindow)),
        Entry::SEPARATOR,
        Entry::action("Open…", keys("⌘O", "Ctrl+O"), Some(Action::Open)),
        Entry::submenu("Open Recent", recents, RECENT_WIDTH),
        Entry::SEPARATOR,
        command(Command::Save),
        command(Command::SaveAs),
        Entry::SEPARATOR,
        Entry::action(
            "Close Tab",
            keys("⌘W", "Ctrl+W"),
            tab.then_some(Action::CloseTab),
        ),
        Entry::action(
            "Close Window",
            keys("⇧⌘W", "Ctrl+Shift+W"),
            Some(Action::CloseWindow),
        ),
    ];
    let edit = vec![
        command(Command::Undo),
        command(Command::Redo),
        Entry::SEPARATOR,
        command(Command::Cut),
        command(Command::Copy),
        command(Command::Paste),
        Entry::SEPARATOR,
        command(Command::DuplicateLines),
        command(Command::DeleteLines),
        command(Command::MoveLinesUp),
        command(Command::MoveLinesDown),
        command(Command::ToggleComment),
        Entry::SEPARATOR,
        if tab {
            Entry::submenu(
                "Selection",
                vec![
                    command(Command::AddCursorAbove),
                    command(Command::AddCursorBelow),
                    command(Command::AddNextOccurrence),
                    command(Command::SelectAllOccurrences),
                ],
                SUBMENU_WIDTH,
            )
        } else {
            Entry::action("Selection", "", None)
        },
        if tab {
            Entry::submenu(
                "Convert",
                vec![
                    command(Command::ConvertToLf),
                    command(Command::ConvertToCrLf),
                    command(Command::ConvertToUtf8),
                ],
                SUBMENU_WIDTH,
            )
        } else {
            Entry::action("Convert", "", None)
        },
        Entry::SEPARATOR,
        command(Command::Find),
        command(Command::Replace),
        command(Command::FindNext),
        command(Command::FindPrevious),
    ];
    // The settings (ADR-0022), which the gear had before.
    let themes = ThemeName::ALL
        .into_iter()
        .map(|name| Entry {
            checked: Some(settings.theme == name),
            ..Entry::action(name.label(), "", Some(Action::Theme(name)))
        })
        .collect();
    let size = settings.font_size;
    let font = |label, keys, by, active: bool| {
        Entry::action(label, keys, active.then_some(Action::FontSize(by)))
    };
    let view = vec![
        Entry::submenu("Theme", themes, THEMES_WIDTH),
        Entry {
            checked: Some(settings.soft_wrap),
            ..Entry::action("Soft Wrap", "", Some(Action::SoftWrap))
        },
        Entry {
            checked: Some(settings.show_whitespace),
            ..Entry::action("Show Whitespace", "", Some(Action::ShowWhitespace))
        },
        Entry {
            checked: Some(following),
            ..command(Command::FollowTail)
        },
        Entry::SEPARATOR,
        Entry::action(&format!("Font Size: {size} px"), "", None),
        font(
            "Increase Font Size",
            keys("⌘+", "Ctrl+="),
            1,
            size < MAX_FONT_SIZE,
        ),
        font(
            "Decrease Font Size",
            keys("⌘−", "Ctrl+-"),
            -1,
            size > MIN_FONT_SIZE,
        ),
        font(
            "Reset Font Size",
            keys("⌘0", "Ctrl+0"),
            0,
            size != DEFAULT_FONT_SIZE,
        ),
    ];
    let version = format!("Version {}", env!("OTWORZ_VERSION"));
    let help = vec![
        Entry::action("Report an Issue…", "", Some(Action::ReportIssue)),
        Entry::action(&version, "", None),
    ];
    vec![
        Entry::submenu("File", file, SUBMENU_WIDTH),
        Entry::submenu("Edit", edit, SUBMENU_WIDTH),
        Entry::submenu("View", view, SUBMENU_WIDTH),
        Entry::submenu("Help", help, SUBMENU_WIDTH),
    ]
}

/// Which item is chosen at each level. Every one but the last is a submenu, which is open.
/// If the last is a submenu too, it is open, with nothing chosen in it yet.
#[derive(Debug, Default)]
pub struct MainMenu {
    path: Vec<usize>,
}

/// What a key did.
pub enum Key {
    Used,
    Close,
    Choose(Action),
    Unused,
}

impl MainMenu {
    /// The entries at level `k`, if it is open.
    fn level<'a>(&self, root: &'a [Entry], k: usize) -> Option<&'a [Entry]> {
        if k > self.path.len() {
            return None;
        }
        let mut level = root;
        for i in &self.path[..k] {
            match &level.get(*i)?.kind {
                Kind::Submenu(entries, _) => level = entries,
                _ => return None,
            }
        }
        Some(level)
    }

    /// How wide level `k` is drawn: as its item says.
    fn width(&self, root: &[Entry], k: usize) -> f32 {
        let parent = k
            .checked_sub(1)
            .and_then(|p| self.level(root, p)?.get(*self.path.get(p)?));
        match parent.map(|e| &e.kind) {
            Some(Kind::Submenu(_, width)) => *width,
            _ => MENU_WIDTH,
        }
    }

    fn levels<'a>(&self, root: &'a [Entry]) -> impl Iterator<Item = &'a [Entry]> {
        (0..=self.path.len()).map_while(|k| self.level(root, k))
    }

    /// The mouse is on item `i` at level `k`.
    fn point_at(&mut self, root: &[Entry], k: usize, i: usize) -> bool {
        let old = self.path.clone();
        self.path.truncate(k);
        let entry = self.level(root, k).and_then(|level| level.get(i));
        if entry.is_some_and(Entry::can_be_chosen) {
            self.path.push(i);
        }
        self.path != old
    }

    /// A click on item `i` at level `k`.
    fn click(&mut self, root: &[Entry], k: usize, i: usize) -> Option<Action> {
        self.point_at(root, k, i);
        match &self.level(root, k)?.get(i)?.kind {
            Kind::Action(action) => action.clone(),
            _ => None,
        }
    }

    /// After an action that kept the menu open: the chosen item may be off now, as
    /// Increase Font Size at the largest size, and then nothing is chosen at its level.
    fn forget_off(&mut self, root: &[Entry]) {
        let Some(k) = self.path.len().checked_sub(1) else {
            return;
        };
        let chosen = self
            .level(root, k)
            .and_then(|level| level.get(self.path[k]));
        if !chosen.is_some_and(Entry::can_be_chosen) {
            self.path.pop();
        }
    }

    pub fn key(&mut self, root: &[Entry], key: &str) -> Key {
        let last = self.path.len().checked_sub(1);
        let chosen = last.and_then(|k| self.level(root, k)?.get(self.path[k]));
        match key {
            "escape" => Key::Close,
            "down" | "up" => {
                let k = last.unwrap_or(0);
                let Some(level) = self.level(root, k) else {
                    return Key::Used;
                };
                let from = self.path.get(k).copied();
                if let Some(next) = step(level, from, key == "down") {
                    self.path.truncate(k);
                    self.path.push(next);
                }
                Key::Used
            }
            "right" | "enter" => match chosen.map(|e| &e.kind) {
                Some(Kind::Submenu(entries, _)) => {
                    if let Some(first) = step(entries, None, true) {
                        self.path.push(first);
                    }
                    Key::Used
                }
                Some(Kind::Action(Some(action))) if key == "enter" => Key::Choose(action.clone()),
                _ => Key::Used,
            },
            "left" => {
                if self.path.len() > 1 {
                    self.path.pop();
                }
                Key::Used
            }
            _ => Key::Unused,
        }
    }

    /// Where level `k` is: below ☰, and each submenu beside its item, so that its first
    /// row is at the height of that item.
    fn origin(&self, root: &[Entry], k: usize) -> (f32, f32) {
        let (mut x, mut y) = (BURGER_LEFT, TITLE_HEIGHT + GAP);
        for level in 0..k {
            let Some(entries) = self.level(root, level) else {
                break;
            };
            x += self.width(root, level) - 2.;
            y += entries[..self.path[level]]
                .iter()
                .map(Entry::height)
                .sum::<f32>();
        }
        (x, y)
    }
}

/// The next item that can be chosen, round the end.
fn step(level: &[Entry], from: Option<usize>, down: bool) -> Option<usize> {
    let n = level.len();
    (1..=n)
        .map(|d| match (from, down) {
            (None, true) => d - 1,
            (None, false) => n - d,
            (Some(i), true) => (i + d) % n,
            (Some(i), false) => (i + n - d % n) % n,
        })
        .find(|i| level[*i].can_be_chosen())
}

impl Tabs {
    pub(super) fn menu_entries(&self, cx: &gpui::App) -> Vec<Entry> {
        let pane = self.active_pane().map(|pane| pane.read(cx));
        let can = |command| pane.is_some_and(|pane| pane.can(command));
        let settings = Settings::get(cx);
        let following = pane.is_some_and(|pane| pane.is_following());
        entries(
            pane.is_some(),
            following,
            can,
            &crate::recent::list(cx),
            settings,
        )
    }

    pub(super) fn toggle_main_menu(&mut self, cx: &mut Context<Self>) {
        self.main_menu = match self.main_menu {
            Some(_) => None,
            None => Some(MainMenu::default()),
        };
        cx.notify();
    }

    /// The arrow keys, Enter and Escape while the menu is open. Other keys do nothing.
    pub(super) fn main_menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.menu_entries(cx);
        let Some(menu) = &mut self.main_menu else {
            return;
        };
        match menu.key(&root, key) {
            Key::Unused => return,
            Key::Used => {}
            Key::Close => self.main_menu = None,
            Key::Choose(action) => self.choose(action, window, cx),
        }
        cx.notify();
    }

    /// An item of the menu was chosen. The menu closes first unless the action keeps it
    /// open.
    fn choose(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let keep = action.keeps_menu_open();
        if !keep {
            self.main_menu = None;
        }
        self.perform(action, window, cx);
        if keep {
            let root = self.menu_entries(cx);
            if let Some(menu) = &mut self.main_menu {
                menu.forget_off(&root);
            }
        }
        cx.notify();
    }

    /// A curtain over the window that closes the menu, and the menu with its open
    /// submenus above it.
    pub(super) fn render_main_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(menu) = &self.main_menu else {
            return Vec::new();
        };
        let theme = Settings::get(cx).theme(cx);
        let root = self.menu_entries(cx);
        let size = window.viewport_size();
        let curtain = div()
            .id("menu-curtain")
            .w(size.width)
            .h(size.height)
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                this.main_menu = None;
                cx.notify();
            }));
        let mut elements = vec![
            deferred(anchored().position(point(px(0.), px(0.))).child(curtain))
                .with_priority(2)
                .into_any_element(),
        ];
        for (k, level) in menu.levels(&root).enumerate() {
            let rows = level.iter().enumerate().map(|(i, entry)| {
                let id = ("menu-item", k * 1000 + i);
                if let Kind::Separator = entry.kind {
                    let line = div().h(px(1.)).mx_2().bg(rgb(theme.menu_border));
                    return div()
                        .id(id)
                        .h(px(SEPARATOR))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .child(line);
                }
                let active = entry.can_be_chosen();
                let chosen = menu.path.get(k) == Some(&i);
                let arrow = matches!(entry.kind, Kind::Submenu(..)).then_some("›");
                let check = entry.checked.map(|checked| {
                    div()
                        .flex_none()
                        .w(px(CHECK_WIDTH))
                        .when(checked, |d| d.child("✓"))
                });
                div()
                    .id(id)
                    .role(if entry.checked.is_some() {
                        Role::MenuItemCheckBox
                    } else {
                        Role::MenuItem
                    })
                    .aria_label(entry.label.clone())
                    .when(!entry.keys.is_empty(), |d| d.aria_keyshortcuts(entry.keys))
                    .when_some(entry.checked, |d, checked| {
                        d.aria_toggled(if checked {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                    })
                    .h(px(ROW))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .rounded_sm()
                    .whitespace_nowrap()
                    .when(!active, |d| d.text_color(rgb(theme.menu_faint)))
                    .when(chosen, |d| d.bg(rgb(theme.menu_chosen)))
                    .when(active, |d| d.cursor_pointer())
                    .children(check)
                    .child(div().flex_none().child(entry.label.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(theme.menu_faint))
                            .children(entry.detail.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(theme.menu_faint))
                            .child(entry.keys),
                    )
                    .children(arrow.map(|arrow| div().flex_none().child(arrow)))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        let root = this.menu_entries(cx);
                        if let Some(menu) = &mut this.main_menu
                            && menu.point_at(&root, k, i)
                        {
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let root = this.menu_entries(cx);
                        let Some(menu) = &mut this.main_menu else {
                            return;
                        };
                        if let Some(action) = menu.click(&root, k, i) {
                            this.choose(action, window, cx);
                        }
                        cx.notify();
                    }))
            });
            let panel = div()
                .id(("menu-level", k))
                .occlude()
                .w(px(menu.width(&root, k)))
                .p(px(PADDING))
                .flex()
                .flex_col()
                .bg(rgb(theme.menu))
                .border(px(1.))
                .border_color(rgb(theme.menu_border))
                .rounded_md()
                .shadow_md()
                .text_color(rgb(theme.text))
                .text_size(px(13.))
                .children(rows);
            let (x, y) = menu.origin(&root, k);
            elements.push(
                deferred(anchored().position(point(px(x), px(y))).child(panel))
                    .with_priority(3)
                    .into_any_element(),
            );
        }
        elements
    }

    /// The labels of the open levels, for tests: `>` marks the chosen item, `(off)` one
    /// that cannot be chosen, `-` a separator, `✓` the chosen one of a choice.
    #[cfg(test)]
    pub fn main_menu_levels(&self, cx: &gpui::App) -> Vec<Vec<String>> {
        let Some(menu) = &self.main_menu else {
            return Vec::new();
        };
        let root = self.menu_entries(cx);
        let levels = menu.levels(&root).enumerate();
        levels
            .map(|(k, level)| {
                let shown = level.iter().enumerate().map(|(i, entry)| {
                    if let Kind::Separator = entry.kind {
                        return "-".to_owned();
                    }
                    let mark = if menu.path.get(k) == Some(&i) {
                        ">"
                    } else {
                        ""
                    };
                    let off = if entry.can_be_chosen() { "" } else { " (off)" };
                    let keys = if entry.keys.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", entry.keys)
                    };
                    let check = if entry.checked == Some(true) {
                        "✓ "
                    } else {
                        ""
                    };
                    format!("{mark}{check}{}{keys}{off}", entry.label)
                });
                shown.collect()
            })
            .collect()
    }

    /// The middle of the item with this label in the deepest open level that has one, to
    /// click on it.
    #[cfg(test)]
    pub fn main_menu_point(&self, label: &str, cx: &gpui::App) -> Option<(f32, f32)> {
        let menu = self.main_menu.as_ref()?;
        let root = self.menu_entries(cx);
        let levels: Vec<_> = menu.levels(&root).collect();
        let (k, level, i) = levels.iter().enumerate().rev().find_map(|(k, level)| {
            let i = level.iter().position(|e| e.label == label)?;
            Some((k, *level, i))
        })?;
        let (x, y) = menu.origin(&root, k);
        let above: f32 = level[..i].iter().map(Entry::height).sum();
        let width = menu.width(&root, k);
        Some((x + width / 2., y + 1. + PADDING + above + ROW / 2.))
    }
}

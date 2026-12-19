//! A window: the title bar with the main menu, the tab bar and the pane of the active tab.

mod main_menu;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, KeyDownEvent,
    MouseButton, PathPromptOptions, Pixels, Point, Role, ScrollHandle, Subscription, Window,
    anchored, deferred, div, prelude::*, px, rgb, rgba,
};

use self::main_menu::{Action, MainMenu};
pub use self::main_menu::{BURGER_LEFT, BURGER_SIZE, ISSUES};

use crate::args::FileArg;
use crate::instance::Waiter;
use crate::open;
use crate::pane::{After, Pane, PaneEvent, file_name};
use crate::recent;
use crate::session::Resolved;
use crate::settings::{self, DEFAULT_FONT_SIZE, Settings};

pub const TAB_HEIGHT: f32 = 32.;
/// On macOS the window has a title bar of its own, as in Fleet: black, with the name in
/// the middle. Elsewhere the system draws the title, and this is a bar for the main menu
/// below it.
pub const TITLE_HEIGHT: f32 = 34.;
const MAC: bool = cfg!(target_os = "macos");
/// The buttons to close, minimize and zoom: from the left and from the top, in the middle
/// of the title bar.
pub const BUTTONS_AT: (f32, f32) = (12., 10.);
/// Room for those buttons and the main menu on the left, and as much on the right, so the
/// name stays in the middle.
const BUTTONS_WIDTH: f32 = BURGER_LEFT + BURGER_SIZE + 8.;

pub struct Tabs {
    tabs: Vec<Tab>,
    active: usize,
    scroll: ScrollHandle,
    title: String,
    /// The dialog for opening files is on the screen.
    choosing: bool,
    main_menu: Option<MainMenu>,
    /// Context menu opened by right-clicking a tab (FR-UI-13).
    tab_menu: Option<TabMenu>,
    /// For keys in a window without tabs.
    focus: FocusHandle,
    /// A note for a window without tabs, until the next key.
    note: Option<String>,
    _activation: Subscription,
    _appearance: Subscription,
    /// Draws again in a new theme.
    _settings: Subscription,
}

struct Tab {
    pane: Entity<Pane>,
    /// Invocations that wait until this tab is closed.
    waiters: Vec<Arc<Waiter>>,
    _changes: Subscription,
    _events: Subscription,
}

struct TabMenu {
    pane: Entity<Pane>,
    at: Point<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabAction {
    Close,
    CloseOthers,
    CloseRight,
    CopyPath,
}

#[derive(Clone)]
struct DraggedTab(Entity<Pane>);

struct TabGhost(String);

impl Render for TabGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Settings::get(cx).theme(cx);
        div()
            .px_3()
            .py_1()
            .rounded_sm()
            .bg(rgb(theme.tab_active))
            .text_color(rgb(theme.tab_text))
            .text_size(px(13.))
            .border_1()
            .border_color(rgb(theme.menu_border))
            .child(self.0.clone())
    }
}

impl Tabs {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let close = this.update(cx, |this, cx| {
                !this.ask_about_changes(After::CloseWindow, window, cx)
            });
            close.unwrap_or(true)
        });
        crate::theme::set_system_appearance(window.appearance(), cx);
        Self {
            tabs: Vec::new(),
            active: 0,
            scroll: ScrollHandle::new(),
            title: String::new(),
            choosing: false,
            main_menu: None,
            tab_menu: None,
            focus: cx.focus_handle(),
            note: None,
            _settings: cx.observe_global::<Settings>(|_, cx| cx.notify()),
            _appearance: cx.observe_window_appearance(window, |_, window, cx| {
                crate::theme::set_system_appearance(window.appearance(), cx);
                cx.notify();
            }),
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    open::follow_system_motion(cx);
                    open::focused(window, cx);
                    // Another program may have changed the file meanwhile.
                    if let Some(pane) = this.active_pane() {
                        pane.read(cx).check_disk();
                    }
                }
            }),
        }
    }

    /// Adds a tab for each file and shows the first of them.
    pub fn add(
        &mut self,
        files: Vec<FileArg>,
        waiter: Option<&Arc<Waiter>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Entity<Pane>> {
        let first = self.tabs.len();
        for file in files {
            let pane = cx.new(|cx| Pane::new(file, cx));
            self.push(pane, waiter, window, cx);
        }
        self.activate(first, window, cx);
        self.tabs[first..].iter().map(|t| t.pane.clone()).collect()
    }

    fn push(
        &mut self,
        pane: Entity<Pane>,
        waiter: Option<&Arc<Waiter>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tabs.push(Tab {
            // The tab bar shows the pane's name.
            _changes: cx.observe(&pane, |_, _, cx| cx.notify()),
            _events: cx.subscribe_in(&pane, window, Self::on_pane_event),
            waiters: waiter.cloned().into_iter().collect(),
            pane,
        });
    }

    pub fn panes(&self) -> impl Iterator<Item = &Entity<Pane>> {
        self.tabs.iter().map(|t| &t.pane)
    }

    pub fn active_pane(&self) -> Option<&Entity<Pane>> {
        self.tabs.get(self.active).map(|t| &t.pane)
    }

    /// Shows the tab at `index`, or the last one.
    pub fn activate_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(index, window, cx);
    }

    /// Shows the tab at `index`, or the last one.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.active_pane().cloned();
        self.active = index.min(self.tabs.len().saturating_sub(1));
        let Some(pane) = self.active_pane().cloned() else {
            return;
        };
        if let Some(before) = before.filter(|before| *before != pane) {
            before.update(cx, |pane, _| pane.hide_tab());
        }
        pane.update(cx, |pane, cx| {
            pane.show_tab(cx);
            pane.check_disk();
        });
        pane.read(cx).focus_handle().focus(window, cx);
        self.scroll.scroll_to_item(self.active);
        cx.notify();
    }

    /// Shows a tab whose file was asked for again.
    pub fn open_again(
        &mut self,
        pane: &Entity<Pane>,
        found: Resolved,
        waiters: Vec<Arc<Waiter>>,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tabs.iter().position(|t| t.pane == *pane) else {
            return;
        };
        self.tabs[index].waiters.extend(waiters);
        pane.update(cx, |pane, cx| pane.open_again(found, cx));
        if show {
            self.activate(index, window, cx);
        }
    }

    /// Closes a tab, and the window with the last one. Returns who waited for it.
    pub fn close(
        &mut self,
        pane: &Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Arc<Waiter>> {
        let Some(index) = self.tabs.iter().position(|t| t.pane == *pane) else {
            return Vec::new();
        };
        let tab = self.tabs.remove(index);
        if self.tabs.is_empty() {
            window.remove_window();
        } else if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            self.activate(index, window, cx);
        }
        cx.notify();
        tab.waiters
    }

    /// Closes a tab, after asking about its changes.
    fn request_close(&mut self, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        if pane.read(cx).has_changes() {
            self.ask_in(pane, After::CloseTab, window, cx);
        } else {
            self.close(pane, window, cx);
        }
    }

    fn request_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ask_about_changes(After::CloseWindow, window, cx) {
            window.remove_window();
        }
    }

    /// Asks about the first tab with changes. Returns `false` if there is none.
    pub fn ask_about_changes(
        &mut self,
        after: After,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = self.panes().find(|p| p.read(cx).has_changes()).cloned();
        if let Some(pane) = &pane {
            self.ask_in(pane, after, window, cx);
        }
        pane.is_some()
    }

    fn ask_in(
        &mut self,
        pane: &Entity<Pane>,
        after: After,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.iter().position(|t| t.pane == *pane) {
            self.activate(index, window, cx);
        }
        pane.update(cx, |pane, cx| pane.ask_before(after, cx));
    }

    fn on_pane_event(
        &mut self,
        pane: &Entity<Pane>,
        event: &PaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PaneEvent::Proceed(After::Stay) => {}
            PaneEvent::Proceed(After::CloseTab) => drop(self.close(pane, window, cx)),
            PaneEvent::Proceed(After::CloseWindow) => self.request_close_window(window, cx),
            // These look at all windows, also at this one, so it must not be in use.
            PaneEvent::Proceed(After::Quit) => cx.defer(open::quit),
            PaneEvent::Cancelled => cx.defer(open::keep_changes),
            PaneEvent::Open(path) => {
                Self::open_in_tabs(vec![path.clone()], window, cx);
            }
        }
    }

    fn open_in_tabs(paths: Vec<PathBuf>, window: &Window, cx: &mut Context<Self>) {
        if let Some(handle) = window.window_handle().downcast() {
            // Looks at all windows, also at this one, so it must not be in use.
            cx.defer(move |cx| open::open_in(handle, paths, cx));
        }
    }

    /// Cmd+O. Asks with the dialog of the system.
    fn choose_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing {
            return; // the dialog is there already
        }
        self.choosing = true;
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            // No answer at all is the same as "Cancel".
            let answer = answer.await.unwrap_or(Ok(None));
            // Fails only if the window is closed.
            let _ = this.update_in(cx, |this, window, cx| {
                this.files_chosen(answer, window, cx);
            });
        })
        .detach();
    }

    pub fn files_chosen(
        &mut self,
        answer: gpui::Result<Option<Vec<PathBuf>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choosing = false;
        match answer {
            Ok(Some(paths)) => Self::open_in_tabs(paths, window, cx),
            Ok(None) => {}
            Err(e) => self.show_note(format!("cannot ask for a file: {e}"), cx),
        }
    }

    #[cfg(test)]
    pub fn is_choosing(&self) -> bool {
        self.choosing
    }

    /// Until the next key, in the tab the user looks at.
    pub fn show_note(&mut self, note: String, cx: &mut Context<Self>) {
        match self.active_pane() {
            Some(pane) => pane.update(cx, |pane, cx| pane.show_note(note, cx)),
            None => {
                self.note = Some(note);
                cx.notify();
            }
        }
    }

    /// For a window opened without files: keys go to it.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self.active_pane() {
            Some(pane) => pane.read(cx).focus_handle().focus(window, cx),
            None => self.focus.focus(window, cx),
        }
    }

    /// What an item of the main menu, or its key, does.
    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !action.keeps_menu_open() {
            self.main_menu = None;
        }
        match action {
            Action::NewFile => self.new_file(window, cx),
            Action::NewWindow => cx.defer(open::new_window),
            Action::Open => self.choose_files(window, cx),
            Action::OpenRecent(path) => Self::open_in_tabs(vec![path], window, cx),
            Action::ClearRecent => recent::clear(cx),
            Action::CloseTab => {
                if let Some(pane) = self.active_pane().cloned() {
                    self.request_close(&pane, window, cx);
                }
            }
            Action::CloseWindow => self.request_close_window(window, cx),
            Action::Pane(command) => {
                if let Some(pane) = self.active_pane().cloned() {
                    pane.update(cx, |pane, cx| pane.run(command, cx));
                    pane.read(cx).focus_handle().focus(window, cx);
                }
            }
            Action::Theme(name) => settings::change(cx, |s| s.theme = name),
            Action::SoftWrap => settings::change(cx, |s| s.soft_wrap = !s.soft_wrap),
            Action::ShowWhitespace => {
                settings::change(cx, |s| s.show_whitespace = !s.show_whitespace)
            }
            Action::FontSize(by) => Self::change_font_size(by, cx),
            Action::ReportIssue => cx.open_url(ISSUES),
        }
    }

    /// A new tab with an empty document in no file, as in Fleet. Saving it asks where.
    fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.untitled_name(cx);
        let pane = cx.new(|cx| Pane::untitled(name, cx));
        let index = self.tabs.len();
        self.push(pane, None, window, cx);
        self.activate(index, window, cx);
    }

    /// Untitled documents that a crash left in these journals, in new tabs.
    pub fn add_recovered(
        &mut self,
        journals: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self.tabs.len();
        for journal in journals {
            let name = self.untitled_name(cx);
            let pane = cx.new(|cx| Pane::recovered(name, journal, cx));
            self.push(pane, None, window, cx);
        }
        if self.tabs.len() > first {
            self.activate(first, window, cx);
        }
    }

    /// `Untitled`, or `Untitled 2` and so on if that is taken in any window.
    fn untitled_name(&self, cx: &App) -> String {
        let mut taken: Vec<String> = Vec::new();
        let mut note = |pane: &Entity<Pane>| {
            let pane = pane.read(cx);
            if pane.is_untitled() {
                taken.push(pane.name().to_owned());
            }
        };
        self.panes().for_each(&mut note);
        for window in cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<Tabs>())
        {
            // This window is in use, so it cannot be read; its tabs are counted above.
            if let Ok(tabs) = window.read(cx) {
                tabs.panes().for_each(&mut note);
            }
        }
        (1..)
            .map(|n| match n {
                1 => "Untitled".to_owned(),
                n => format!("Untitled {n}"),
            })
            .find(|name| !taken.contains(name))
            .unwrap_or_default()
    }

    fn change_font_size(by: i8, cx: &mut App) {
        settings::change(cx, |s| {
            s.font_size = match by {
                0 => DEFAULT_FONT_SIZE,
                _ => s.font_size.saturating_add_signed(by),
            };
        });
    }

    /// Closes all tabs in `panes`, asking about unsaved changes as needed.
    fn close_many(
        &mut self,
        panes: Vec<Entity<Pane>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for pane in panes {
            self.request_close(&pane, window, cx);
        }
    }

    /// Reorders `pane` to index `to`, keeping the active tab selected (FR-UI-13).
    pub fn move_tab(&mut self, pane: &Entity<Pane>, to: usize, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|t| t.pane == *pane) else {
            return;
        };
        let to = to.min(self.tabs.len().saturating_sub(1));
        if from == to {
            return;
        }
        let active_pane = self.active_pane().cloned();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(active_pane) = active_pane
            && let Some(idx) = self.tabs.iter().position(|t| t.pane == active_pane)
        {
            self.active = idx;
        }
        cx.notify();
    }

    /// Performs a tab context menu action on `pane` (FR-UI-13).
    fn perform_tab_action(
        &mut self,
        pane: Entity<Pane>,
        action: TabAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_menu = None;
        let Some(index) = self.tabs.iter().position(|t| t.pane == pane) else {
            cx.notify();
            return;
        };
        match action {
            TabAction::Close => self.request_close(&pane, window, cx),
            TabAction::CloseOthers => {
                let others: Vec<_> = self
                    .tabs
                    .iter()
                    .filter(|t| t.pane != pane)
                    .map(|t| t.pane.clone())
                    .collect();
                self.activate(index, window, cx);
                self.close_many(others, window, cx);
            }
            TabAction::CloseRight => {
                let right: Vec<_> = self
                    .tabs
                    .iter()
                    .skip(index + 1)
                    .map(|t| t.pane.clone())
                    .collect();
                self.close_many(right, window, cx);
            }
            TabAction::CopyPath => {
                let p = pane.read(cx);
                if !p.is_untitled() {
                    let text = p.path().display().to_string();
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
        }
        cx.notify();
    }

    fn render_tab_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.tab_menu.as_ref()?;
        let index = self.tabs.iter().position(|t| t.pane == menu.pane)?;
        let theme = Settings::get(cx).theme(cx);
        let pane = menu.pane.clone();
        let has_others = self.tabs.len() > 1;
        let has_right = index + 1 < self.tabs.len();
        let has_path = !pane.read(cx).is_untitled();

        let item = |id: &'static str, label: &'static str, action: TabAction, enabled: bool| {
            let pane = pane.clone();
            let color = if enabled {
                theme.text
            } else {
                theme.menu_faint
            };
            let hover = theme.menu_chosen;
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .flex()
                .items_center()
                .rounded_sm()
                .text_size(px(13.))
                .text_color(rgb(color))
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(move |d| d.bg(rgb(hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.perform_tab_action(pane.clone(), action, window, cx);
                            }),
                        )
                })
                .child(label)
        };
        let sep = || div().my_1().mx_2().h(px(1.)).bg(rgb(theme.menu_border));
        let box_el = div()
            .id("tab-menu")
            .w(px(190.))
            .p_1()
            .rounded_md()
            .bg(rgb(theme.menu))
            .border_1()
            .border_color(rgb(theme.menu_border))
            .child(item("tab-close", "Close", TabAction::Close, true))
            .child(item(
                "tab-close-others",
                "Close Others",
                TabAction::CloseOthers,
                has_others,
            ))
            .child(item(
                "tab-close-right",
                "Close to the Right",
                TabAction::CloseRight,
                has_right,
            ))
            .child(sep())
            .child(item(
                "tab-copy-path",
                "Copy Path",
                TabAction::CopyPath,
                has_path,
            ));
        let backdrop = div()
            .id("tab-menu-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.tab_menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.tab_menu = None;
                    cx.notify();
                }),
            )
            .child(anchored().position(menu.at).child(box_el));
        Some(deferred(backdrop).with_priority(2).into_any_element())
    }

    #[cfg(test)]
    pub fn tab_menu_items(&self, cx: &App) -> Vec<String> {
        let Some(menu) = &self.tab_menu else {
            return Vec::new();
        };
        let Some(index) = self.tabs.iter().position(|t| t.pane == menu.pane) else {
            return Vec::new();
        };
        let has_others = self.tabs.len() > 1;
        let has_right = index + 1 < self.tabs.len();
        let has_path = !menu.pane.read(cx).is_untitled();
        let tag = |name: &str, on: bool| {
            if on {
                name.to_owned()
            } else {
                format!("{name} (off)")
            }
        };
        vec![
            tag("Close", true),
            tag("Close Others", has_others),
            tag("Close to the Right", has_right),
            tag("Copy Path", has_path),
        ]
    }

    #[cfg(test)]
    pub fn choose_tab_menu_item(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.tab_menu.as_ref() else {
            return;
        };
        let pane = menu.pane.clone();
        let action = match label {
            "Close" => TabAction::Close,
            "Close Others" => TabAction::CloseOthers,
            "Close to the Right" => TabAction::CloseRight,
            "Copy Path" => TabAction::CopyPath,
            _ => return,
        };
        self.perform_tab_action(pane, action, window, cx);
    }

    #[cfg(test)]
    pub fn open_tab_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(index) {
            self.main_menu = None;
            self.tab_menu = Some(TabMenu {
                pane: tab.pane.clone(),
                at: gpui::point(px(10.), px(TITLE_HEIGHT + TAB_HEIGHT)),
            });
            cx.notify();
        }
    }

    /// The open menu has the keys before the pane sees them.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.note.take().is_some() {
            cx.notify();
        }
        let keystroke = &event.keystroke;
        let plain = !keystroke.modifiers.modified();
        if self.tab_menu.is_some() && plain && keystroke.key == "escape" {
            self.tab_menu = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.main_menu.is_some() && plain {
            // Nothing is typed into the text behind the menu.
            self.main_menu_key(&keystroke.key, window, cx);
            cx.stop_propagation();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let command = modifiers.secondary(cx);
        let count = self.tabs.len().max(1);
        let next = (self.active + 1) % count;
        let previous = (self.active + count - 1) % count;
        match event.keystroke.key.as_str() {
            "q" if command => cx.defer(open::quit),
            "o" if command => self.choose_files(window, cx),
            "n" if command => self.perform(Action::NewWindow, window, cx),
            "t" if command => self.perform(Action::NewFile, window, cx),
            "w" if command && modifiers.shift => self.request_close_window(window, cx),
            "f4" if modifiers.alt && !MAC => self.request_close_window(window, cx),
            "f4" if command && !MAC => match self.active_pane().cloned() {
                Some(pane) => self.request_close(&pane, window, cx),
                None => window.remove_window(),
            },
            "w" if command => match self.active_pane().cloned() {
                Some(pane) => self.request_close(&pane, window, cx),
                None => window.remove_window(),
            },
            "tab" if modifiers.control && modifiers.shift => self.activate(previous, window, cx),
            "tab" if modifiers.control => self.activate(next, window, cx),
            // Shift changes the character on some layouts.
            "[" | "{" if command && modifiers.shift => self.activate(previous, window, cx),
            "]" | "}" if command && modifiers.shift => self.activate(next, window, cx),
            "9" if command => self.activate(usize::MAX, window, cx),
            // As in browsers and most editors. Shift is needed for + on some layouts.
            "=" | "+" if command => Self::change_font_size(1, cx),
            "-" if command => Self::change_font_size(-1, cx),
            "0" if command => Self::change_font_size(0, cx),
            digit @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8") if command => {
                let index = digit.parse::<usize>().map_or(0, |n| n - 1);
                if index < self.tabs.len() {
                    self.activate(index, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// File names, with their directory where two tabs have the same name.
    pub fn labels(&self, cx: &App) -> Vec<String> {
        let mut uses: HashMap<&str, usize> = HashMap::new();
        for tab in &self.tabs {
            *uses.entry(tab.pane.read(cx).name()).or_default() += 1;
        }
        let label = |tab: &Tab| {
            let pane = tab.pane.read(cx);
            let directory = pane.path().parent().filter(|_| uses[pane.name()] > 1);
            let dot = if pane.is_modified() { "● " } else { "" };
            match directory.map(Path::new) {
                Some(dir) => format!("{dot}{} ({})", pane.name(), file_name(dir)),
                None => format!("{dot}{}", pane.name()),
            }
        };
        self.tabs.iter().map(label).collect()
    }

    /// On macOS it moves the window, and a double click does what the system is set to do
    /// then (zoom or minimize).
    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = Settings::get(cx).theme(cx);
        let hover = theme.bar_hover_alpha;
        let burger = div()
            .id("burger")
            .role(Role::Button)
            .aria_label("Menu")
            .aria_expanded(self.main_menu.is_some())
            .absolute()
            .top(px((TITLE_HEIGHT - BURGER_SIZE) / 2.))
            .left(px(BURGER_LEFT))
            .size(px(BURGER_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_size(px(15.))
            .when(self.main_menu.is_some(), |d| d.bg(rgba(hover)))
            .hover(move |d| d.bg(rgba(hover)))
            .child("\u{2630}")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_main_menu(cx);
                }),
            );
        div()
            .id("title")
            .relative()
            .h(px(TITLE_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .px(px(BUTTONS_WIDTH))
            .bg(rgb(theme.bar))
            .text_color(rgb(theme.bar_text))
            .text_size(px(13.))
            .when(MAC, |d| {
                d.child(div().min_w_0().truncate().child(self.title.clone()))
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    })
            })
            .child(burger)
    }

    /// A window without tabs: what can be opened.
    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = Settings::get(cx).theme(cx);
        let hover = theme.tab_hover;
        let link = |id: &'static str, label: String, keys: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .aria_keyshortcuts(keys)
                .flex()
                .gap_4()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .hover(move |d| d.bg(rgb(hover)))
                .child(label)
                .child(div().text_color(rgb(theme.line_number)).child(keys))
        };
        let mac = cfg!(target_os = "macos");
        let recent = recent::list(cx)
            .into_iter()
            .take(8)
            .enumerate()
            .map(|(i, path)| {
                let folder = path.parent().map(|f| f.display().to_string());
                let shown = path.clone();
                div()
                    .id(("recent", i))
                    .role(Role::Button)
                    .aria_label(file_name(&shown))
                    .flex()
                    .gap_3()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |d| d.bg(rgb(hover)))
                    .child(file_name(&shown))
                    .child(
                        div()
                            .max_w(px(360.))
                            .truncate()
                            .text_color(rgb(theme.line_number))
                            .children(folder),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.perform(Action::OpenRecent(path.clone()), window, cx);
                    }))
            });
        let recent: Vec<_> = recent.collect();
        div()
            .id("empty")
            .track_focus(&self.focus)
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(rgb(theme.text))
            .text_size(px(14.))
            .child(
                div()
                    .pb_2()
                    .text_color(rgb(theme.line_number))
                    .child("No file is open"),
            )
            .child(
                link(
                    "open",
                    "Open…".to_owned(),
                    if mac { "⌘O" } else { "Ctrl+O" },
                )
                .on_click(cx.listener(|this, _, window, cx| this.choose_files(window, cx))),
            )
            .child(
                link(
                    "new-file",
                    "New File".to_owned(),
                    if mac { "⌘T" } else { "Ctrl+T" },
                )
                .on_click(cx.listener(|this, _, window, cx| this.new_file(window, cx))),
            )
            .when(!recent.is_empty(), |d| {
                d.child(
                    div()
                        .pt_4()
                        .text_color(rgb(theme.line_number))
                        .child("Recent"),
                )
                .children(recent)
            })
            .children(
                self.note
                    .clone()
                    .map(|note| div().pt_4().text_color(rgb(theme.find_problem)).child(note)),
            )
    }

    fn render_bar(&self, labels: Vec<String>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = Settings::get(cx).theme(cx);
        let tabs = self
            .tabs
            .iter()
            .zip(labels)
            .enumerate()
            .map(|(i, (tab, label))| {
                let active = i == self.active;
                let (pane, to_close) = (tab.pane.clone(), tab.pane.clone());
                let close = div()
                    .id(("close", i))
                    .role(Role::Button)
                    .aria_label(format!("Close {label}"))
                    .flex_none()
                    .size(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .hover(|d| d.bg(rgb(theme.tab_hover)))
                    .child("×")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Otherwise the click would also select the tab.
                        cx.stop_propagation();
                        this.request_close(&to_close, window, cx);
                    }));
                let middle = tab.pane.clone();
                let right = tab.pane.clone();
                let drag_pane = tab.pane.clone();
                let drag_label = label.clone();
                let tab_label = label.clone();
                div()
                    .id(("tab", i))
                    .role(Role::Tab)
                    .aria_label(tab_label)
                    .aria_selected(active)
                    .flex_none()
                    .h_full()
                    .max_w(px(280.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_3()
                    .pr_1()
                    .border_t_2()
                    .border_color(rgb(if active {
                        theme.tab_line
                    } else {
                        theme.tab_bar
                    }))
                    .text_color(rgb(if active {
                        theme.tab_text
                    } else {
                        theme.tab_dim
                    }))
                    .when(active, |d| d.bg(rgb(theme.tab_active)))
                    .child(div().truncate().child(label))
                    .child(close)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tab_menu = None;
                        if let Some(i) = this.tabs.iter().position(|t| t.pane == pane) {
                            this.activate(i, window, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            this.tab_menu = None;
                            this.request_close(&middle, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.main_menu = None;
                            this.tab_menu = Some(TabMenu {
                                pane: right.clone(),
                                at: event.position,
                            });
                            cx.notify();
                        }),
                    )
                    .on_drag(DraggedTab(drag_pane), move |_, _, _, cx| {
                        cx.new(|_| TabGhost(drag_label.clone()))
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                        this.move_tab(&dragged.0, i, cx);
                    }))
            });
        div()
            .id("tabs")
            .role(Role::TabList)
            .aria_label("Open files")
            .h(px(TAB_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .overflow_x_scroll()
            .track_scroll(&self.scroll)
            .bg(rgb(theme.tab_bar))
            .text_size(px(13.))
            .children(tabs)
    }
}

impl Render for Tabs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = self.labels(cx);
        let title = labels.get(self.active).map_or("Otworz", String::as_str);
        if title != self.title {
            window.set_window_title(title);
            self.title = title.to_owned();
        }
        let pane = self.active_pane().cloned();
        // A single file needs no tab bar.
        let with_bar = self.tabs.len() > 1;
        if let Some(pane) = &pane {
            let top = TITLE_HEIGHT + if with_bar { TAB_HEIGHT } else { 0. };
            pane.update(cx, |pane, _| pane.set_top(top));
        }
        let menu = self.render_main_menu(window, cx);
        let tab_menu = self.render_tab_menu(cx);
        let empty = pane.is_none().then(|| self.render_empty(cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(Settings::get(cx).theme(cx).background))
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .on_drop(cx.listener(|_this, paths: &ExternalPaths, window, cx| {
                let paths = paths.paths().to_vec();
                if !paths.is_empty() {
                    Self::open_in_tabs(paths, window, cx);
                }
            }))
            .child(self.render_title(cx))
            .when(with_bar, |d| d.child(self.render_bar(labels, cx)))
            .children(pane.map(|pane| div().flex_1().overflow_hidden().child(pane)))
            .children(empty)
            .children(menu)
            .children(tab_menu)
    }
}

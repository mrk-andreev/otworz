//! Tabs and windows, off-screen and with real files.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use gpui::{AnyWindowHandle, HeadlessAppContext, Keystroke};

use super::*;

struct Ui {
    cx: HeadlessAppContext,
    dir: PathBuf,
}

impl Drop for Ui {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Ui {
    /// Starts without windows, in a directory with files `a`, `b`, `c` and `sub/a`.
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Relaxed);
        let dir = std::env::temp_dir().join(format!("otworz-tabs-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for name in ["a", "b", "c", "sub/a"] {
            let lines: String = (1..=500).map(|i| format!("{name} line {i}\n")).collect();
            std::fs::write(dir.join(name), lines).unwrap();
        }
        otworz_storage::mark_ui_thread(); // NFR-RES-1, as in the app
        let cx = HeadlessAppContext::with_platform(
            crate::pane::tests::text_system(),
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        cx.allow_parking(); // files are read on real threads
        Self { cx, dir }
    }

    fn open(&mut self, files: &[&str]) {
        self.open_in(files, false);
    }

    /// Like `--wait`. Returns whether the wait has ended.
    fn open_and_wait(&mut self, files: &[&str]) -> impl FnMut() -> bool + use<> {
        let (waiter, ended) = Waiter::for_test();
        self.run(files, false, Box::new(|| Some(waiter)));
        ended
    }

    fn open_in(&mut self, files: &[&str], new_window: bool) {
        self.run(files, new_window, Box::new(|| None));
    }

    fn run(&mut self, files: &[&str], new_window: bool, opened: Opened) {
        let command = OpenCommand {
            cwd: self.dir.clone(),
            files: files.iter().map(Into::into).collect(),
            new_window,
            wait: false,
        };
        self.cx.update(|cx| {
            cx.spawn(async move |cx| open(command, opened, cx).await)
                .detach();
        });
        self.settle();
    }

    /// Waits until every file is looked up and the active ones are on the screen.
    fn settle(&mut self) {
        loop {
            self.cx.run_until_parked();
            let ready = self.cx.update(|cx| {
                let tabs = windows(cx).into_iter().map(|w| w.read(cx).unwrap());
                tabs.into_iter().all(|tabs| {
                    tabs.active_pane().unwrap().read(cx).is_settled()
                        && tabs.panes().all(|p| p.read(cx).looked_up)
                })
            });
            if ready {
                return;
            }
            std::thread::yield_now();
        }
    }

    /// Tab labels of every window. The active tab is in brackets.
    fn tabs(&mut self) -> Vec<String> {
        self.cx.update(|cx| {
            let describe = |window: WindowHandle<Tabs>| {
                let tabs = window.read(cx).unwrap();
                let active = tabs.active_pane().unwrap();
                let names = tabs.labels(cx).into_iter().zip(tabs.panes());
                let names = names.map(|(name, pane)| {
                    if pane == active {
                        format!("[{name}]")
                    } else {
                        name
                    }
                });
                names.collect::<Vec<_>>().join(" ")
            };
            windows(cx).into_iter().map(describe).collect()
        })
    }

    fn active<R>(&mut self, window: usize, f: impl FnOnce(&mut Pane) -> R) -> R {
        self.cx.update(|cx| {
            let pane = windows(cx)[window].read(cx).unwrap().active_pane().cloned();
            pane.unwrap().update(cx, |pane, _| f(pane))
        })
    }

    fn key(&mut self, window: usize, key: &'static str) {
        self.press(window, key);
        self.settle();
    }

    /// For keys that close the last window.
    fn press(&mut self, window: usize, key: &'static str) {
        let window: AnyWindowHandle = self.cx.update(|cx| windows(cx)[window].into());
        let key = Keystroke::parse(crate::pane::tests::on_this_os(key)).unwrap();
        self.cx
            .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
            .unwrap();
        self.cx.run_until_parked();
    }

    fn screenshot(&mut self, name: &str) {
        let Some(dir) = std::env::var_os("OTWORZ_SHOTS") else {
            return;
        };
        let window: AnyWindowHandle = self.cx.update(|cx| windows(cx)[0].into());
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let image = self.cx.capture_screenshot(window).unwrap();
        image.save(PathBuf::from(dir).join(name)).unwrap();
    }
}

/// In the order they were opened.
fn windows(cx: &App) -> Vec<WindowHandle<Tabs>> {
    let mut windows: Vec<_> = cx.windows().iter().filter_map(|w| w.downcast()).collect();
    windows.sort_by_key(|w| w.window_id().as_u64());
    windows
}

// covers: FR-OPEN-7, FR-UI-1
#[test]
fn files_open_as_tabs_in_the_same_window() {
    let mut ui = Ui::new();
    ui.open(&["a", "b"]);
    assert_eq!(ui.tabs(), ["[a] b"]);
    ui.open(&["c:250"]);
    assert_eq!(ui.tabs(), ["a b [c]"]);
    assert_eq!(ui.active(0, |p| p.marked_line()), Some("250".to_owned()));
    ui.open(&["sub/a"]);
    let parent = ui.dir.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(ui.tabs(), [format!("a ({parent}) b c [a (sub)]")]);
    ui.screenshot("tabs.png");
}

// covers: FR-OPEN-6
#[test]
fn a_file_that_is_open_is_shown_instead_of_opened_twice() {
    let mut ui = Ui::new();
    std::os::unix::fs::symlink(ui.dir.join("a"), ui.dir.join("link")).unwrap();
    ui.open(&["a", "b", "a"]);
    assert_eq!(ui.tabs(), ["[a] b"]);
    ui.open(&["b"]);
    assert_eq!(ui.tabs(), ["a [b]"]);
    ui.open(&["link:300"]);
    assert_eq!(ui.tabs(), ["[a] b"]);
    assert_eq!(ui.active(0, |p| p.marked_line()), Some("300".to_owned()));
    // Also when it is open in another window.
    ui.open_in(&["c"], true);
    assert_eq!(ui.tabs(), ["[a] b", "[c]"]);
    ui.open(&["b"]);
    assert_eq!(ui.tabs(), ["a [b]", "[c]"]);
    ui.open_in(&["c"], true);
    assert_eq!(ui.tabs(), ["a [b]", "[c]"], "no empty window is left");
}

// covers: FR-OPEN-7
#[test]
fn files_go_to_the_window_used_last() {
    let mut ui = Ui::new();
    ui.open(&["a"]);
    ui.open_in(&["b"], true);
    ui.open(&["c"]);
    assert_eq!(ui.tabs(), ["[a]", "b [c]"]);
    ui.key(1, "shift-cmd-w");
    assert_eq!(ui.tabs(), ["[a]"]);
    ui.open(&["b"]);
    assert_eq!(ui.tabs(), ["a [b]"]);
}

// covers: FR-UI-1
#[test]
fn keys_switch_and_close_tabs() {
    let mut ui = Ui::new();
    ui.open(&["a", "b", "c"]);
    ui.key(0, "ctrl-tab");
    assert_eq!(ui.tabs(), ["a [b] c"]);
    ui.key(0, "ctrl-shift-tab");
    ui.key(0, "ctrl-shift-tab");
    assert_eq!(ui.tabs(), ["a b [c]"]);
    ui.key(0, "cmd-1");
    assert_eq!(ui.tabs(), ["[a] b c"]);
    ui.key(0, "cmd-9");
    assert_eq!(ui.tabs(), ["a b [c]"]);
    ui.key(0, "cmd-2");
    // Each tab keeps its own place, also after it was hidden.
    ui.key(0, "cmd-down");
    let place = ui.active(0, |p| p.first_row());
    ui.key(0, "cmd-f"); // the tab keys work from the find bar too
    ui.key(0, "cmd-1");
    assert_eq!(ui.active(0, |p| p.first_row()), "a line 1");
    ui.key(0, "cmd-2");
    ui.key(0, "escape");
    assert_eq!(ui.active(0, |p| p.first_row()), place);

    ui.key(0, "cmd-w");
    assert_eq!(ui.tabs(), ["a [c]"]);
    ui.key(0, "cmd-w");
    assert_eq!(ui.tabs(), ["[a]"]);
    let window: AnyWindowHandle = ui.cx.update(|cx| windows(cx)[0].into());
    let key = Keystroke::parse(crate::pane::tests::on_this_os("cmd-w")).unwrap();
    ui.cx
        .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
        .unwrap();
    ui.cx.run_until_parked();
    assert!(ui.tabs().is_empty());
}

/// A thousand files must not mean thousands of threads.
#[test]
fn a_tab_opens_its_file_when_it_is_first_shown() {
    let mut ui = Ui::new();
    ui.open(&["a", "b", "c"]);
    let opened = |ui: &mut Ui| {
        ui.cx.update(|cx| {
            let tabs = windows(cx)[0].read(cx).unwrap();
            tabs.panes()
                .map(|p| p.read(cx).has_session())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(opened(&mut ui), [true, false, false]);
    ui.key(0, "cmd-3");
    assert_eq!(opened(&mut ui), [true, false, true]);
    assert_eq!(ui.active(0, |p| p.first_row()), "c line 1");
}

// covers: FR-SAVE-6
#[test]
fn a_changed_file_is_reported_and_reloaded_on_request() {
    let mut ui = Ui::new();
    ui.open(&["a", "b"]);
    ui.open(&["a:400"]);
    assert!(!ui.active(0, |p| p.status()).contains("changed on disk"));
    let place = ui.active(0, |p| p.first_row());
    let mut text = std::fs::read_to_string(ui.dir.join("a")).unwrap();
    text.push_str("new last line");
    std::fs::write(ui.dir.join("a"), text).unwrap();

    ui.open(&["a"]);
    let status = ui.active(0, |p| p.status());
    assert!(
        status.contains("changed on disk") && status.contains("501 lines"),
        "{status}"
    );
    // F5 since ADR-0028: Cmd+R and Ctrl+R open Replace.
    assert!(status.contains("(F5 to reload)"), "{status}");
    ui.key(0, "f5");
    let status = ui.active(0, |p| p.status());
    assert!(!status.contains("changed on disk"), "{status}");
    assert_eq!(ui.active(0, |p| p.first_row()), place, "same place");
    ui.key(0, "cmd-down");
    assert_eq!(ui.active(0, |p| p.last_row_text()), "new last line");
}

// covers: FR-OPEN-7
#[test]
fn waiting_ends_when_all_its_tabs_are_closed() {
    let mut ui = Ui::new();
    ui.open(&["a"]);
    // One new tab, and one that is open already.
    let mut ended = ui.open_and_wait(&["b", "a"]);
    assert_eq!(ui.tabs(), ["a [b]"]);
    ui.key(0, "cmd-w");
    assert!(!ended());
    ui.open(&["c"]);
    ui.key(0, "cmd-1");
    ui.key(0, "cmd-w");
    assert!(ended());
    assert_eq!(ui.tabs(), ["[c]"], "other tabs stay");

    let mut ended = ui.open_and_wait(&["a"]);
    ui.open_in(&["b"], true);
    ui.key(0, "shift-cmd-w");
    ui.cx.run_until_parked();
    assert!(ended(), "closing the window closes its tabs");

    let mut ended = ui.open_and_wait(&["a"]);
    assert!(!ended());
    ui.cx.update(release_waiters);
    assert!(ended(), "quitting");
}

// covers: FR-SAVE-1
#[test]
fn closing_and_quitting_ask_about_changes() {
    let mut ui = Ui::new();
    ui.open(&["a", "b", "c"]);
    ui.key(0, "enter");
    assert_eq!(ui.tabs(), ["[● a] b c"]);
    ui.key(0, "cmd-w");
    ui.screenshot("close.png");
    ui.key(0, "escape");
    assert_eq!(ui.tabs(), ["[● a] b c"], "cancelled");
    ui.key(0, "cmd-w");
    ui.key(0, "enter");
    assert_eq!(ui.tabs(), ["[b] c"], "saved and closed");
    let saved = std::fs::read_to_string(ui.dir.join("a")).unwrap();
    assert!(saved.starts_with("\na line 1\n"));

    // Every tab is asked about, and cancelling takes back earlier answers.
    ui.key(0, "enter");
    ui.key(0, "cmd-2");
    ui.key(0, "enter");
    ui.key(0, "shift-cmd-w");
    assert_eq!(ui.tabs(), ["[● b] ● c"]);
    ui.key(0, "right");
    ui.key(0, "enter"); // do not save b
    assert_eq!(ui.tabs(), ["● b [● c]"]);
    ui.key(0, "escape");
    ui.key(0, "shift-cmd-w");
    assert_eq!(ui.tabs(), ["[● b] ● c"], "asks again");
    ui.key(0, "right");
    ui.key(0, "enter");
    ui.key(0, "right");
    ui.press(0, "enter");
    assert!(ui.tabs().is_empty());
    let b = std::fs::read_to_string(ui.dir.join("b")).unwrap();
    assert!(b.starts_with("b line 1\n"), "not saved");
}

// covers: FR-SAVE-1
#[test]
fn quitting_asks_in_every_window() {
    let mut ui = Ui::new();
    ui.open(&["a"]);
    ui.open_in(&["b"], true);
    ui.key(1, "enter");
    ui.key(0, "cmd-q");
    let asked = ui.active(1, |p| p.has_question());
    assert!(asked && !ui.active(0, |p| p.has_question()));
    ui.key(1, "escape");
    assert_eq!(ui.tabs(), ["[a]", "[● b]"]);
}

// covers: FR-OPEN-8
#[test]
fn files_are_chosen_in_the_dialog_of_the_system() {
    let mut ui = Ui::new();
    ui.open(&["a"]);
    let choose = |ui: &mut Ui, answer: gpui::Result<Option<Vec<PathBuf>>>| {
        ui.key(0, "cmd-o");
        ui.cx.update(|cx| {
            let window = windows(cx)[0];
            assert!(window.read(cx).unwrap().is_choosing());
            let chosen = window.update(cx, |tabs, window, cx| {
                tabs.files_chosen(answer, window, cx);
                tabs.is_choosing()
            });
            assert!(!chosen.unwrap());
        });
        ui.settle();
    };
    choose(&mut ui, Ok(None));
    assert_eq!(ui.tabs(), ["[a]"]);
    let paths = ["b", "c"].map(|name| ui.dir.join(name));
    choose(&mut ui, Ok(Some(paths.into())));
    assert_eq!(ui.tabs(), ["a [b] c"]);
    let path = ui.dir.join("a");
    choose(&mut ui, Ok(Some(vec![path])));
    assert_eq!(ui.tabs(), ["[a] b c"], "it is open already");
    choose(&mut ui, Err(std::io::Error::other("no portal").into()));
    let status = ui.active(0, |p| p.status());
    assert!(
        status.contains("cannot ask for a file: no portal"),
        "{status}"
    );
}

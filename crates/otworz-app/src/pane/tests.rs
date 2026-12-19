//! Drives the real window off-screen: real files, threads, fonts and GPU rendering, but
//! nothing appears on the desktop. Set `OTWORZ_SHOTS=dir` to save screenshots.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui::{
    AnyWindowHandle, HeadlessAppContext, Keystroke, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PlatformInput, WindowHandle, size,
};

use otworz_storage::IoCtx;
use otworz_storage::save::{Conflict, Expected, SaveError};

use otworz_editor::{Charset, Class};

use super::bar::{CLOSE, MATCH_CASE, NEXT, PREVIOUS, REGEX, REPLACE, REPLACE_ALL, WHOLE_WORD};
use super::menu::Place;
use super::*;
use crate::session::{SaveHow, Saved};
use crate::settings::{DEFAULT_FONT_SIZE, MIN_FONT_SIZE};
use crate::tabs::{TITLE_HEIGHT, Tabs};
use crate::theme::{DARK, Look, ThemeName};

/// A benchmark that drives the same window (NFR-PERF-4, NFR-PERF-5).
mod frames;
/// Dead keys and input methods.
mod input;
mod lexer;

/// In the default settings, which tests have unless they change them.
const LINE_HEIGHT: f32 = 18.;
const CHAR_WIDTH: f32 = 8.;

/// The text system of this OS, for off-screen windows with real text.
pub fn text_system() -> Arc<dyn gpui::PlatformTextSystem> {
    #[cfg(target_os = "macos")]
    return Arc::new(gpui_platform_apple::AppleTextSystem::new());
    #[cfg(target_os = "linux")]
    return Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new(FONT));
}

/// A key of macOS, as the tests write them, as it is pressed on this system: Ctrl for
/// Cmd, and the keys of the platform where macOS has its own (docs/testing.md §4).
/// `'static`, as GPUI parses only those: the few new ones live until the tests end.
pub fn on_this_os(key: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        return key;
    }
    match key {
        "cmd-up" => "ctrl-home",
        // Ctrl+Right moves by word elsewhere.
        "cmd-right" => "end",
        "cmd-left" => "home",
        "cmd-down" | "cmd-end" => "ctrl-end",
        "shift-cmd-left" => "shift-home",
        "cmd-g" => "f3",
        "shift-cmd-g" => "shift-f3",
        _ if key.contains("cmd-") => key.replace("cmd-", "ctrl-").leak(),
        _ => key,
    }
}

/// The key of a menu item as macOS writes it, so that one expectation fits every
/// system. Each label of the other systems has exactly one of macOS, so a wrong one
/// still fails.
pub fn as_on_mac(label: String) -> String {
    if cfg!(target_os = "macos") {
        return label;
    }
    const OTHER_TO_MAC: [(&str, &str); 11] = [
        (" Ctrl+Alt+Up", " ⌥⌘↑"),
        (" Ctrl+Alt+Down", " ⌥⌘↓"),
        (" Alt+Up", " ⌥↑"),
        (" Alt+Down", " ⌥↓"),
        (" Ctrl+Shift+", " ⇧⌘"),
        (" Ctrl+Y", " ⇧⌘Z"),
        (" Shift+F3", " ⇧⌘G"),
        (" F3", " ⌘G"),
        (" Ctrl+=", " ⌘+"),
        (" Ctrl+-", " ⌘−"),
        (" Ctrl+", " ⌘"),
    ];
    for (other, mac) in OTHER_TO_MAC {
        if let Some(at) = label.find(other) {
            return format!("{}{mac}{}", &label[..at], &label[at + other.len()..]);
        }
    }
    label
}

/// What tests of other modules look at.
impl Pane {
    /// Everything asked for is on the screen and all lines are counted.
    pub fn is_settled(&self) -> bool {
        match &self.state {
            State::Opening => false,
            State::Failed(_) => true,
            State::Open {
                index, navigator, ..
            } => {
                let searched = self.finder.search.as_ref();
                index.is_complete()
                    && self.menu_is_ready()
                    && self.lines_exact
                    && matches!(self.lines, Count::Exact(_))
                    && self.saving.is_none()
                    && !navigator.is_waiting()
                    && self.session.as_ref().is_none_or(Session::is_quiet)
                    && self.finder.waiting.is_none()
                    && self.going_to.is_none()
                    && searched.is_none_or(|s| s.matches.is_complete())
                    && self.finder.replacing.is_none()
                    && !self.finder.replace_next
            }
        }
    }

    fn details_text(&self) -> String {
        let texts: Vec<_> = self.details().into_iter().map(|(_, text)| text).collect();
        texts.join("  ·  ")
    }

    pub fn has_question(&self) -> bool {
        self.question.is_some()
    }

    pub fn has_session(&self) -> bool {
        self.session.is_some()
    }

    pub fn first_row(&self) -> String {
        self.rows[0].text.to_string()
    }

    pub fn last_row_text(&self) -> String {
        self.rows[self.rows.len() - 1].text.to_string()
    }

    pub fn marked_line(&self) -> Option<String> {
        let row = self.rows.iter().find(|r| r.mark.is_some())?;
        Some(row.number.to_string())
    }
}

struct Ui {
    cx: HeadlessAppContext,
    window: WindowHandle<Tabs>,
    _dir: Option<TempDir>,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Ui {
    /// Writes `bytes` to a file called `name` and opens it.
    fn with_file(name: &str, bytes: &[u8]) -> Self {
        Self::with_file_at(name, bytes, "")
    }

    /// The same with `suffix` after the path on the command line.
    fn with_file_at(name: &str, bytes: &[u8], suffix: &str) -> Self {
        // Tests run at the same time, some of them with the same name.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = format!("otworz-{}-{number}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let mut arg = path.into_os_string();
        arg.push(suffix);
        let mut ui = Self::open(arg);
        ui._dir = Some(TempDir(dir));
        ui
    }

    fn open(path: impl Into<std::ffi::OsString>) -> Self {
        // The window runs on this thread, so blocking here fails the test (NFR-RES-1).
        otworz_storage::mark_ui_thread();
        let file = FileArg::from(path.into());
        let mut cx = HeadlessAppContext::with_platform(
            text_system(),
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        cx.allow_parking(); // files are read on real threads
        let window = cx
            .open_window(size(px(1000.), px(600.)), |window, cx| {
                cx.new(|cx| {
                    let mut tabs = Tabs::new(window, cx);
                    tabs.add(vec![file], None, window, cx);
                    tabs
                })
            })
            .unwrap();
        let mut ui = Self {
            cx,
            window,
            _dir: None,
        };
        ui.settle();
        ui
    }

    fn view<R>(&mut self, f: impl FnOnce(&mut Pane) -> R) -> R {
        let window = self.window;
        self.cx.update(|cx| {
            let pane = window.read(cx).unwrap().active_pane().unwrap().clone();
            pane.update(cx, |pane, _| f(pane))
        })
    }

    /// Waits until everything asked for is on screen and all lines are counted.
    fn settle(&mut self) {
        loop {
            self.cx.run_until_parked();
            let window = self.window;
            let done = self.cx.update(|cx| {
                // A window without tabs has nothing to wait for.
                let pane = window.read(cx).unwrap().active_pane().cloned();
                pane.is_none_or(|pane| pane.read(cx).is_settled())
            });
            if done {
                return;
            }
            std::thread::yield_now();
        }
    }

    /// Tests are written with the keys of macOS; see [`on_this_os`].
    fn key(&mut self, key: &'static str) {
        let window: AnyWindowHandle = self.window.into();
        let key = Keystroke::parse(on_this_os(key)).unwrap();
        self.cx
            .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
            .unwrap();
        self.settle();
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let window: AnyWindowHandle = self.window.into();
            let key = Keystroke {
                key: c.to_lowercase().to_string(),
                key_char: Some(c.to_string()),
                ..Keystroke::default()
            };
            self.cx
                .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
                .unwrap();
        }
        self.settle();
    }

    fn path(&self) -> std::path::PathBuf {
        let dir = &self._dir.as_ref().unwrap().0;
        let mut files = std::fs::read_dir(dir).unwrap();
        // Some tests delete the file.
        let file = files.next().map(|f| f.unwrap().path());
        file.unwrap_or_else(|| dir.join("note.txt"))
    }

    /// Where the text starts, below the title bar.
    fn top(&mut self) -> f32 {
        self.view(|v| v.top)
    }

    /// Sends mouse events at `(column, row)` places of the text.
    fn mouse(&mut self, events: &[(&str, (u32, u32), usize)]) {
        let (gutter, top) = (self.view(|v| v.gutter), self.top());
        let window: AnyWindowHandle = self.window.into();
        for (kind, (column, row), click_count) in events {
            let x = gutter + px(*column as f32 * 7.83 + 1.);
            let position = gpui::point(x, px(top + (*row as f32 + 0.5) * LINE_HEIGHT));
            let button = MouseButton::Left;
            let event = match *kind {
                "down" => PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    click_count: *click_count,
                    ..Default::default()
                }),
                "move" => PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(button),
                    ..Default::default()
                }),
                _ => PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    ..Default::default()
                }),
            };
            self.cx
                .update_window(window, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(event, cx);
                })
                .unwrap();
            self.settle();
        }
    }

    fn drag(&mut self, from: (u32, u32), to: (u32, u32)) {
        self.mouse(&[("down", from, 1), ("move", to, 1), ("up", to, 1)]);
    }

    fn double_click(&mut self, at: (u32, u32)) {
        self.mouse(&[
            ("down", at, 1),
            ("up", at, 1),
            ("down", at, 2),
            ("up", at, 2),
        ]);
    }

    fn click_at(&mut self, x: f32, y: f32) {
        let window: AnyWindowHandle = self.window.into();
        let position = gpui::point(px(x), px(y));
        let button = MouseButton::Left;
        let down = PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            click_count: 1,
            ..Default::default()
        });
        let up = PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            click_count: 1,
            ..Default::default()
        });
        let to = PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        });
        for event in [to, down, up] {
            self.cx
                .update_window(window, |_, window, cx| {
                    window.draw(cx).clear(cx); // clicks go to what is on the screen
                    window.dispatch_event(event, cx);
                })
                .unwrap();
        }
        self.settle();
    }

    /// Clicks on a part of the status bar.
    fn menu(&mut self, place: Place) {
        let window = self.window;
        self.cx.update(|cx| {
            let pane = window.read(cx).unwrap().active_pane().unwrap().clone();
            pane.update(cx, |pane, cx| pane.toggle_menu(place, cx));
        });
        self.settle();
    }

    fn items(&mut self) -> Vec<String> {
        self.view(|v| v.menu_items())
            .into_iter()
            .map(as_on_mac)
            .collect()
    }

    fn message(&mut self) -> String {
        self.view(|v| v.bar_message().0)
    }

    /// Line number and text of the marked row, and the marked part of it.
    fn marked(&mut self) -> (String, String) {
        self.view(|v| {
            let row = v.rows.iter().find(|r| r.mark.is_some()).unwrap();
            let mark = row.mark.clone().unwrap();
            (row.number.to_string(), row.text[mark].to_owned())
        })
    }

    fn row(&mut self, i: usize) -> (String, String) {
        self.view(|v| (v.rows[i].number.to_string(), v.rows[i].text.to_string()))
    }

    fn last_row(&mut self) -> (String, String) {
        let last = self.view(|v| v.rows.len() - 1);
        self.row(last)
    }

    /// The rows of pixels on the screen. `name` is that of the screenshot.
    /// The screen once nothing moves anymore.
    fn image(&mut self, name: &str) -> Vec<Vec<[u8; 4]>> {
        self.frame("");
        self.frame_after(200, name)
    }

    /// The screen `milliseconds` later.
    fn frame_after(&mut self, milliseconds: u64, name: &str) -> Vec<Vec<[u8; 4]>> {
        self.cx.advance_clock(Duration::from_millis(milliseconds));
        self.frame(name)
    }

    /// The next frame. Saved as a screenshot only if it has a name.
    fn frame(&mut self, name: &str) -> Vec<Vec<[u8; 4]>> {
        let image = self.capture(name);
        let rows = image.rows().map(|row| row.map(|p| p.0).collect());
        rows.collect()
    }

    fn capture(&mut self, name: &str) -> image::RgbaImage {
        let window: AnyWindowHandle = self.window.into();
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let image = self.cx.capture_screenshot(window).unwrap();
        if let Some(dir) = std::env::var_os("OTWORZ_SHOTS").filter(|_| !name.is_empty()) {
            image.save(Path::new(&dir).join(name)).unwrap();
        }
        image
    }

    /// Compares the screen, once nothing moves, with its baseline for this system
    /// (docs/testing.md §4.4): at most 2 apart in each channel of each pixel.
    /// `UPDATE_SCREENSHOTS=1` writes the baseline instead. A system without baselines
    /// is not compared.
    ///
    /// The status bar is left out: it shows the path of the file, which is in a new
    /// temporary directory every time.
    fn assert_screenshot(&mut self, name: &str) {
        self.frame("");
        self.cx.advance_clock(Duration::from_millis(200));
        let mut actual = self.capture("");
        let scale = actual.width() / 1000;
        let kept = actual.height() - (STATUS_HEIGHT as u32) * scale;
        actual = image::imageops::crop_imm(&actual, 0, 0, actual.width(), kept).to_image();
        let system = screenshot_system();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/ui/__screenshots__")
            .join(&system);
        let baseline = dir.join(format!("{name}@{scale}x.png"));
        if std::env::var_os("UPDATE_SCREENSHOTS").is_some() {
            std::fs::create_dir_all(&dir).unwrap();
            actual.save(&baseline).unwrap();
            return;
        }
        if !dir.is_dir() {
            eprintln!(
                "{name}: not compared, no baselines for {system}; UPDATE_SCREENSHOTS=1 makes them"
            );
            return;
        }
        let expected = image::open(&baseline)
            .unwrap_or_else(|e| {
                panic!(
                    "no baseline {}: {e}; run with UPDATE_SCREENSHOTS=1 to make it",
                    baseline.display()
                )
            })
            .to_rgba8();
        let mut diff = image::RgbaImage::new(actual.width(), actual.height());
        let mut differing = 0;
        let same_size = expected.dimensions() == actual.dimensions();
        if same_size {
            for (x, y, a) in actual.enumerate_pixels() {
                let e = expected.get_pixel(x, y);
                let far = a.0.iter().zip(e.0).any(|(a, e)| a.abs_diff(e) > 2);
                if far {
                    differing += 1;
                    diff.put_pixel(x, y, image::Rgba([0xff, 0, 0xff, 0xff]));
                }
            }
        }
        if !same_size || differing > 0 {
            let trace = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/ui-traces")
                .join(name);
            std::fs::create_dir_all(&trace).unwrap();
            expected.save(trace.join("expected.png")).unwrap();
            actual.save(trace.join("actual.png")).unwrap();
            diff.save(trace.join("diff.png")).unwrap();
            panic!(
                "{name}: {differing} pixels differ (sizes {:?} and {:?}); see {}",
                expected.dimensions(),
                actual.dimensions(),
                trace.display()
            );
        }
    }

    fn resize(&mut self, width: f32, height: f32) {
        let window: AnyWindowHandle = self.window.into();
        self.cx
            .update_window(window, |_, window, cx| {
                window.resize(size(px(width), px(height)));
                window.bounds_changed(cx); // as the system does
            })
            .unwrap();
        self.settle();
    }

    /// Number of pixels in the text area that are clearly brighter than the background.
    fn text_pixels(&mut self, name: &str) -> usize {
        let rows = self.image(name);
        let text = rows[..rows.len() * 9 / 10].iter();
        let text = text.flat_map(|row| &row[..row.len() * 9 / 10]);
        text.filter(|p| p[0] > 0xa0).count()
    }
}

fn pair(number: u64, text: &str) -> (String, String) {
    (number.to_string(), text.to_owned())
}

const JAVA: &str = "public class Main {\n\tpublic static void main(String[] args) {\n\t\tSystem.out.println(\"Привет\");\n\t}\n}\n";

// covers: FR-OPEN-1, FR-OPEN-3
#[test]
fn shows_the_content_of_a_file() {
    let mut ui = Ui::with_file("Main.java", JAVA.as_bytes());
    assert_eq!(ui.row(0), pair(1, "public class Main {"));
    assert_eq!(
        ui.row(2),
        pair(3, "        System.out.println(\"Привет\");")
    );
    assert_eq!(ui.last_row(), pair(6, ""));
    let status = ui.view(|v| v.status());
    assert!(
        status.starts_with("Main.java") && status.contains("6 lines"),
        "{status}"
    );
    // The text really is painted. GPUI can be built in a way that draws none.
    let drawn = ui.text_pixels("main-java.png");
    let blank = Ui::with_file("empty.txt", b"").text_pixels("empty.png");
    assert!(drawn > blank + 1000, "{drawn} against {blank} pixels");
}

// covers: FR-VIEW-2
#[test]
fn keys_move_through_the_file() {
    let text: String = (1..=50_000).map(|i| format!("row {i}\n")).collect();
    let mut ui = Ui::with_file("rows.txt", text.as_bytes());
    let caret = |ui: &mut Ui| {
        ui.view(|v| {
            let row = v.rows.iter().position(|r| r.caret.is_some()).unwrap();
            (v.rows[row].number.to_string(), row)
        })
    };
    ui.key("down");
    assert_eq!(caret(&mut ui), ("2".to_owned(), 1));
    assert_eq!(ui.row(0), pair(1, "row 1"), "the caret moves, not the text");
    let visible = ui.view(|v| match &v.state {
        State::Open { navigator, .. } => navigator.visible(),
        _ => unreachable!(),
    });
    ui.key("pagedown");
    ui.key("pagedown");
    let at = 2 * visible;
    assert_eq!(
        caret(&mut ui),
        (at.to_string(), visible - 1),
        "at the bottom"
    );
    ui.key("pageup");
    assert_eq!(caret(&mut ui), ((visible + 1).to_string(), 0), "at the top");
    ui.key("cmd-down");
    assert_eq!(ui.last_row(), pair(50_001, ""));
    ui.text_pixels("end.png");
    let top = ui.row(0);
    ui.key("pagedown"); // already at the bottom
    assert_eq!(ui.row(0), top);
    ui.key("cmd-up");
    assert_eq!(ui.row(0), pair(1, "row 1"));
}

/// Soft wrap is on from the start, rows fit the window, the caret goes down through
/// them, and View › Soft Wrap turns it off and on (ADR-0033).
// covers: FR-VIEW-6, FR-UI-12
#[test]
fn long_lines_wrap_and_view_turns_it_off() {
    let words = "Just open a file. Any file. Any size. ".repeat(40);
    let text = format!("{words}\nshort\n");
    let mut ui = Ui::with_file("prose.txt", text.as_bytes());
    let rows = |ui: &mut Ui| {
        ui.view(|v| {
            let rows = v.rows.iter();
            rows.map(|r| (r.number.to_string(), r.text.to_string()))
                .collect::<Vec<_>>()
        })
    };
    let wrapped = rows(&mut ui);
    let short = wrapped.iter().position(|r| r.1 == "short").unwrap();
    assert!(short > 10, "the first line takes many rows: {wrapped:?}");
    assert_eq!(wrapped[0].0, "1");
    assert!(
        wrapped[1..short].iter().all(|r| r.0.is_empty()),
        "no sign: {wrapped:?}"
    );
    assert_eq!(wrapped[short].0, "2");
    let columns = (1000. / CHAR_WIDTH) as usize;
    for (_, row) in &wrapped {
        assert!(row.chars().count() < columns, "{row:?} fits in {columns}");
        assert!(
            row.is_empty() || !row.starts_with(' '),
            "between words: {row:?}"
        );
    }
    assert_eq!(wrapped[..short].concat_text(), words);
    // A narrower window wraps them again.
    ui.resize(500., 600.);
    ui.redraw();
    let narrow = rows(&mut ui);
    let narrow_short = narrow.iter().position(|r| r.1 == "short").unwrap();
    assert!(narrow_short > short, "{narrow:?}");
    let columns = (500. / CHAR_WIDTH) as usize;
    assert!(
        narrow.iter().all(|r| r.1.chars().count() < columns),
        "{narrow:?}"
    );
    assert_eq!(narrow[..narrow_short].concat_text(), words);
    ui.resize(1000., 600.);
    ui.redraw();
    assert_eq!(rows(&mut ui), wrapped);

    let caret_row = |ui: &mut Ui| ui.view(|v| v.rows.iter().position(|r| r.caret.is_some()));
    ui.key("down");
    assert_eq!(
        caret_row(&mut ui),
        Some(1),
        "down goes to the next row of the line"
    );
    assert_eq!(ui.view(|v| v.left), 0.);

    ui.burger();
    ui.point_at("View");
    assert_eq!(ui.main_menu()[1][1], "✓ Soft Wrap");
    ui.choose(&["Soft Wrap"]);
    ui.redraw();
    assert!(!ui.settings().soft_wrap);
    // The line is cut every 512 bytes, as it was before soft wrap, and scrolls sideways.
    let cut = rows(&mut ui);
    assert_eq!(cut[1].0, "⋯");
    assert_eq!(cut.iter().position(|r| r.1 == "short"), Some(3));
    ui.key("end");
    assert!(ui.view(|v| v.left) > 0.);

    ui.burger();
    ui.point_at("View");
    assert_eq!(ui.main_menu()[1][1], "Soft Wrap");
    ui.choose(&["Soft Wrap"]);
    ui.redraw();
    assert!(ui.settings().soft_wrap);
    assert_eq!(rows(&mut ui).len(), wrapped.len());
    assert_eq!(ui.view(|v| v.left), 0., "rows fit again");
}

/// Wrapped rows use the width of the window, measured with the font itself, and a
/// sideways movement of the fingers does not move them while they fit.
// covers: FR-VIEW-6
#[test]
fn wrapped_rows_reach_the_right_edge_and_stay_in_place() {
    let digits = "0123456789".repeat(300);
    let mut ui = Ui::with_file("digits.txt", digits.as_bytes());
    let measure = |ui: &mut Ui| {
        let window: AnyWindowHandle = ui.window.into();
        let tabs = ui.window;
        let pane = ui
            .cx
            .update(|cx| tabs.read(cx).unwrap().active_pane().unwrap().clone());
        ui.cx
            .update_window(window, |_, window, cx| {
                let pane = pane.read(cx);
                let width = |text: &str| {
                    let text = SharedString::from(text.to_owned());
                    f32::from(super::edit::shape(&text, pane.metrics, window).width)
                };
                let widest = pane.rows.iter().map(|r| width(&r.text)).fold(0., f32::max);
                let room = f32::from(window.viewport_size().width - pane.gutter) - 12.;
                (widest, room, width(&"0".repeat(100)) / 100.)
            })
            .unwrap()
    };
    let (widest, room, advance) = measure(&mut ui);
    assert!(widest <= room, "{widest} fits in {room}");
    assert!(
        widest > room - advance - 2.,
        "{widest} reaches the edge of {room}"
    );
    ui.resize(613., 600.);
    ui.redraw();
    let (widest, room, advance) = measure(&mut ui);
    assert!(
        widest <= room && widest > room - advance - 2.,
        "{widest} in {room}"
    );

    let window: AnyWindowHandle = ui.window.into();
    for _ in 0..5 {
        let event = PlatformInput::Scroll(gpui::ScrollEvent {
            position: gpui::point(px(300.), px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(-30.), px(0.))),
            ..Default::default()
        });
        ui.cx
            .update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(event, cx);
            })
            .unwrap();
    }
    ui.settle();
    assert_eq!(ui.view(|v| v.left), 0., "nothing to scroll sideways to");
}

trait ConcatText {
    fn concat_text(&self) -> String;
}

impl ConcatText for [(String, String)] {
    fn concat_text(&self) -> String {
        self.iter().map(|r| r.1.as_str()).collect()
    }
}

// covers: FR-VIEW-4, FR-VIEW-5
#[test]
fn shows_invalid_bytes_and_long_lines() {
    let mut bytes = b"bad \xff byte\r\nlong: ".to_vec();
    bytes.extend(b"0123456789".repeat(200));
    bytes.extend(b"\nend");
    let mut ui = Ui::with_file("odd.bin", &bytes);
    // Long lines are cut into rows and scroll sideways when they do not wrap.
    ui.soft_wrap(false);
    assert_eq!(ui.row(0), pair(1, "bad ⟨FF⟩ byte"));
    assert_eq!(ui.row(2).0, "⋯");
    assert_eq!(ui.last_row(), pair(3, "end"));
    ui.key("down");
    ui.key("down");
    ui.key("end");
    assert!(ui.view(|v| v.left) > 0., "the caret stays visible");
    ui.key("home");
    assert!(ui.view(|v| v.left) == 0.);
    ui.text_pixels("odd.png");
}

// covers: FR-OPEN-5
#[test]
fn explains_why_a_file_cannot_be_opened() {
    let mut ui = Ui::open(std::env::temp_dir());
    assert!(ui.view(|v| v.status()).contains("directory"));
    let mut ui = Ui::open("/no/such/file.txt");
    let status = ui.view(|v| v.status());
    assert!(
        status.starts_with("file.txt") && status.contains("No such file"),
        "{status}"
    );
}

#[test]
fn sizes_are_readable() {
    assert_eq!(format_bytes(999), "999 B");
    assert_eq!(format_bytes(1_000), "1.0 kB");
    assert_eq!(format_bytes(999_999), "1.0 MB");
    assert_eq!(format_bytes(1 << 40), "1.1 TB");
}

fn numbered_rows() -> String {
    (1..=50_000).map(|i| format!("row {i}\n")).collect()
}

// covers: FR-OPEN-1, FR-VIEW-7
#[test]
fn opens_at_a_line_and_column() {
    let text = numbered_rows();
    let mut ui = Ui::with_file_at("rows.txt", text.as_bytes(), ":30000:5");
    assert_eq!(ui.marked(), pair(30_000, "3"));
    assert!(ui.view(|v| v.status()).starts_with("rows.txt"));
    ui.text_pixels("at-line.png");

    ui.key("ctrl-g");
    ui.type_text("42");
    ui.key("enter");
    assert_eq!(ui.marked(), pair(42, ""));
    assert!(ui.view(|v| v.bar.is_none()));

    ui.key("ctrl-g");
    ui.type_text("@6"); // "row 1" and its newline
    ui.key("enter");
    assert_eq!(ui.marked(), pair(2, "r"));

    ui.key("ctrl-g");
    ui.type_text("12x");
    ui.key("enter");
    assert_eq!(ui.message(), "not a position");
    ui.key("escape");

    ui.key("ctrl-g");
    ui.type_text("99999");
    ui.key("enter");
    assert_eq!(ui.marked(), pair(50_001, ""));
    let status = ui.view(|v| v.status());
    assert!(status.contains("line 99999 does not exist"), "{status}");
}

// covers: FR-OPEN-1
#[test]
fn a_name_that_ends_like_a_position_is_still_a_name() {
    let mut ui = Ui::with_file("odd:7", b"content");
    assert_eq!(ui.row(0), pair(1, "content"));
    assert!(ui.view(|v| v.status()).starts_with("odd:7"));
}

// covers: FR-FIND-1, FR-FIND-3
#[test]
fn finds_text_while_typing_and_steps_through_matches() {
    let text = numbered_rows();
    let mut ui = Ui::with_file("rows.txt", text.as_bytes());
    ui.key("cmd-f");
    ui.type_text("ROW 4999");
    // 4999 and 49990 to 49999.
    assert_eq!(ui.marked(), pair(4_999, "row 4999"));
    assert_eq!(ui.message(), "1/11");
    ui.text_pixels("find.png");
    ui.key("enter");
    assert_eq!(ui.marked(), pair(49_990, "row 4999"));
    ui.key("shift-enter");
    ui.key("shift-enter");
    assert_eq!(ui.marked(), pair(49_999, "row 4999"));
    assert_eq!(ui.message(), "11/11");
    ui.text_pixels("find-many.png");
    ui.key("enter");
    assert_eq!(ui.message(), "1/11");

    ui.key("alt-cmd-c");
    assert_eq!(ui.message(), "no matches");
    ui.key("alt-cmd-c");
    assert_eq!(ui.message(), "1/11");

    // The search can be repeated after the bar is closed.
    ui.key("escape");
    assert!(ui.view(|v| v.bar.is_none() && v.rows.iter().all(|r| r.matches.is_empty())));
    ui.key("cmd-up");
    ui.key("cmd-g");
    assert_eq!(ui.marked(), pair(4_999, "row 4999"));
    ui.key("cmd-g");
    assert_eq!(ui.marked(), pair(49_990, "row 4999"));
}

#[test]
fn a_match_far_to_the_right_scrolls_into_view() {
    let line = format!("{}needle{}", "x".repeat(400), "y".repeat(50));
    let mut ui = Ui::with_file("wide.txt", line.as_bytes());
    ui.soft_wrap(false);
    ui.key("cmd-f");
    ui.type_text("needle");
    let (left, x) = ui.view(|v| (v.left, 400. * CHAR_WIDTH));
    assert!(left > 0. && x > left && x < left + 900., "{left}");
    ui.text_pixels("wide.png");
}

// covers: FR-VIEW-7
#[test]
fn going_to_a_line_that_is_not_counted_yet_waits_and_can_be_cancelled() {
    let mut ui = Ui::with_file("rows.txt", numbered_rows().as_bytes());
    ui.view(|v| {
        let State::Open { index, size, .. } = &mut v.state else {
            unreachable!()
        };
        let counted = std::mem::replace(index, Arc::new(LineIndex::new(*size)));
        let lines = std::mem::replace(&mut v.lines, Count::Estimate(0));
        let line = |line| Position::Line { line, column: None };
        v.go_to(line(700));
        assert!(v.status().contains("going to line 700"), "{}", v.status());
        v.cancel();
        assert!(!v.status().contains("going to"), "{}", v.status());

        v.go_to(line(700));
        let State::Open { index, .. } = &mut v.state else {
            unreachable!()
        };
        *index = counted; // counting has got there
        v.lines = lines;
        v.continue_going();
    });
    ui.settle();
    assert_eq!(ui.marked(), pair(700, ""));
}

/// How `text` is drawn in the first row that contains it.
fn look_of(ui: &mut Ui, text: &str) -> Option<Look> {
    ui.view(|v| {
        let find = |r: &ShownRow| r.text.find(text).map(|at| (at, r.colors.clone()));
        let (at, colors) = v.rows.iter().find_map(find).unwrap();
        let paint = colors.iter().find(|(range, _)| range.contains(&at));
        paint.and_then(|(_, paint)| DARK.paint(*paint))
    })
}

/// The colour of `text` in the first row that contains it.
fn color_of(ui: &mut Ui, text: &str) -> Option<u32> {
    look_of(ui, text).and_then(|look| look.color)
}

fn color(class: Class) -> Option<u32> {
    DARK.look(class).and_then(|look| look.color)
}

const SHOP_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <title>Orders &amp; returns</title>
  <style>
    /* Two columns on wide screens */
    @media (min-width: 60em) { .orders { columns: 2; } }
    .orders > li:hover, #total { color: #c33; margin: 0 1.5em !important; }
  </style>
  <script type="module">
    import { load } from "./orders.js";
    const pattern = /^(\d+)\/[a-z"]+$/i; // "12/open"
    for (const order of await load(`/api/${user.id}?max=${50}`)) {
      if (!pattern.test(order.key)) throw new Error('Bad key: ' + order.key);
      document.body.append(order.total / 100, "</b>");
    }
  </script>
</head>
<body class="shop">
  <!-- Filled by the script above -->
  <ul class="orders" hidden></ul>
  <p id=total>Total: 0 < 1</p>
</body>
</html>
"##;

const DEPLOY_SH: &str = r##"#!/usr/bin/env bash
set -euo pipefail

TARGET="${1:-staging}"   # where to deploy
VERSION=$(git describe --tags)

log() { echo "[$(date "+%H:%M")] $*"; }

for host in web-1 web-2; do
  if [[ $TARGET == production && $host != "web-1" ]]; then
    log "Skipping $host"
    continue
  fi
  ssh "$host" 'sudo systemctl restart shop' || exit 1
done

cat <<EOF > release.txt
It's version $VERSION for $TARGET
EOF
case $TARGET in staging) echo done;; esac
"##;

const SHOP_CS: &str = r##"#nullable enable
using System.Text;

namespace Shop.Orders;

/// <summary>One order of a customer.</summary>
public sealed record Order(int Id, decimal Total)
{
    private const string Folder = @"C:\orders\";
    public string Path => $"{Folder}{Id:D8}.json";

    [Obsolete("Use Path")]
    public async Task<bool> SaveAsync(string? text = null)
    {
        var value = 0xFF + 1_000.5m;
        foreach (var part in text?.Split(',') ?? [])
            if (part is "x" or "\"") return false;
        return true; /* saved */
    }
}
"##;

const SHOP_CPP: &str = r##"#pragma once
#include <vector>
#include "order.h"
#define SQUARE(x) ((x) * (x)) // used \
                              // below

namespace shop {

template <typename T>
class Basket final : public Base<T> {
public:
    explicit Basket(std::size_t n) : items_(n) {}
    [[nodiscard]] auto total() const noexcept -> double {
        double sum = 0.0;
        for (const auto& item : items_) sum += item.price * 1'000;
        return sum > 1e-9 ? sum : static_cast<double>(0xFFu);
    }
    const char* query = R"sql(SELECT "a" FROM b WHERE c = ')')sql";
private:
    std::vector<T> items_; /* never empty */
    char quote = '\'';
};

} // namespace shop
"##;

const SHOP_SQL: &str = r##"-- Orders of the last month
CREATE TABLE IF NOT EXISTS orders (
    id          BIGINT PRIMARY KEY,
    customer    VARCHAR(80) NOT NULL DEFAULT 'it''s me',
    total       DECIMAL(10, 2) CHECK (total >= 0.00),
    "created at" TIMESTAMP
);

/* The biggest customers */
select o.customer, count(*) as n, sum(o.total) / 100
from orders o
left join returns r on r.order_id = o.id
where o.total > 1.5e3 and r.id is null
group by o.customer
having count(*) > 3
order by n desc limit 10;
"##;

const SHOP_TS: &str = r##"import type { Order } from './order';

export interface Basket<T extends Order = Order> {
  readonly items: T[];
  type?: 'open' | 'closed';
}

@Injectable()
export class Shop {
  private readonly total: number = 0;

  constructor(private api: Api) {}

  async load(id: string): Promise<Basket | undefined> {
    const url = `/shop/${encodeURIComponent(id)}/${{ a: `${1}` }.a}`;
    const parts = url.split(/[/"]+/g).length / 2;
    if (parts > 1_000) return undefined; // too many
    return (await this.api.get(url)) as Basket;
  }
}
"##;

const SHOP_JAVA: &str = r##"package shop.orders;

import java.util.List;

/** One order of a customer. */
@Entity
public final class Order implements Comparable<Order> {
    private static final long LIMIT = 10_000L;
    record Line(String name, int count) {}

    @Override
    public int compareTo(Order other) {
        char quote = '\'';
        var text = """
            {"name": "\""" one "}
            """;
        for (Line line : lines) {
            if (line.count() > 0x1F || line == null) return -1; // too many
        }
        return Long.compare(this.total, other.total / 2);
    }
}
"##;

// covers: FR-SYN-1
#[test]
fn colours_the_languages_of_the_mvp() {
    // A name, the text, the language, and the start of a keyword and of a string.
    for (name, text, language, keyword, string) in [
        ("shop.html", SHOP_HTML, "HTML", "const pattern", "/^(\\d+)"),
        ("deploy.sh", DEPLOY_SH, "Shell", "for host", "It's version"),
        ("Order.cs", SHOP_CS, "C#", "public sealed", "\"C:"),
        ("basket.hpp", SHOP_CPP, "C++", "template", "R\"sql("),
        ("orders.sql", SHOP_SQL, "SQL", "select o", "'it''s me'"),
        ("shop.ts", SHOP_TS, "TypeScript", "interface", "`/shop/"),
        ("Order.java", SHOP_JAVA, "Java", "package", "{\"name\""),
    ] {
        let mut ui = Ui::with_file(name, text.as_bytes());
        assert!(ui.view(|v| v.status()).ends_with(language), "{name}");
        ui.text_pixels(&format!("{name}.png"));
        assert_eq!(color_of(&mut ui, keyword), color(Class::Keyword), "{name}");
        assert_eq!(color_of(&mut ui, string), color(Class::String), "{name}");
    }
}

// covers: FR-SYN-1
#[test]
fn prose_is_drawn_bold_and_in_italics() {
    let text = "# Otworz\n\nOpens **any** file, *any* size. See [the docs](https://a).\n\n```sh\notworz big.log\n```\n";
    let mut ui = Ui::with_file("README.md", text.as_bytes());
    assert!(ui.view(|v| v.status()).ends_with("Markdown"));
    ui.text_pixels("markdown.png");
    let heading = look_of(&mut ui, "# Otworz").unwrap();
    assert!(heading.bold && heading.color == color(Class::Heading));
    let strong = look_of(&mut ui, "**any**").unwrap();
    assert!(strong.bold && !strong.italic && strong.color.is_none());
    let emphasis = look_of(&mut ui, "*any* size").unwrap();
    assert!(emphasis.italic && !emphasis.bold);
    assert_eq!(color_of(&mut ui, "[the docs]"), color(Class::Link));
    assert_eq!(color_of(&mut ui, "otworz big"), color(Class::String));
    assert_eq!(look_of(&mut ui, "Opens"), None);
}

// covers: FR-SYN-1
#[test]
fn colours_python() {
    let text = "#!/usr/bin/env python3\n\"\"\"Counts words.\n\nNot a \\\"\"\" end, and # no comment.\n\"\"\"\nimport sys\nfrom collections import Counter\n\nLIMIT = 0x10 + 1e-3\n\n\nclass Words(Counter):\n    def add(self, line: str) -> None:  # one line\n        for word in line.split(\"\\t\"):\n            self[word] += 1\n\n\nif __name__ == '__main__':\n    print(f\"{sys.argv[1]!r}\", None, True)\n";
    let mut ui = Ui::with_file("words", text.as_bytes());
    assert!(ui.view(|v| v.status()).ends_with("Python"));
    ui.text_pixels("python.png");
    let keyword = color(Class::Keyword);
    assert_eq!(color_of(&mut ui, "import sys"), keyword);
    assert_eq!(color_of(&mut ui, "add"), color(Class::Definition));
    assert_eq!(color_of(&mut ui, "no comment"), color(Class::String));
    assert_eq!(color_of(&mut ui, "Counter\n".trim()), None);
}

// covers: FR-SYN-1, FR-FIND-2
#[test]
fn colours_tables_and_json() {
    let mut table = String::from("id;name;address;amount;date;state;note\n");
    for i in 1..30 {
        table +=
            &format!("{i};\"user; {i}\";\"{i} Main St\nSpringfield\";{i}.50;2026-12-{i:02};ok;-\n");
    }
    let mut ui = Ui::with_file("table.csv", table.as_bytes());
    assert!(ui.view(|v| v.status()).ends_with("CSV"));
    assert_eq!(color_of(&mut ui, "Springfield"), color(Class::Column(2)));
    ui.key("cmd-f");
    ui.type_text("user; 1");
    ui.text_pixels("csv.png");

    let mut json = String::from("{\n  \"bad\": \"").into_bytes();
    json.extend(b"a\xffb\",\n  \"list\": [1, -2.5e3, true, null, \"x: y\"]\n}\n");
    let mut ui = Ui::with_file("data.json", &json);
    ui.text_pixels("json.png");
    assert_eq!(color_of(&mut ui, "\"list\""), color(Class::Key));
    assert_eq!(color_of(&mut ui, "\"x: y\""), color(Class::String));
    assert_eq!(color_of(&mut ui, "⟨FF⟩"), Some(DARK.invalid));
    assert_eq!(color_of(&mut ui, "b\","), color(Class::String));
}

fn on_disk(ui: &Ui) -> Vec<u8> {
    std::fs::read(ui.path()).unwrap()
}

fn question(ui: &mut Ui) -> Option<String> {
    ui.view(|v| v.question.as_ref().map(|q| q.text.clone()))
}

// covers: FR-EDIT-1, FR-EDIT-2, FR-SAVE-1, FR-ENC-1
#[test]
fn typing_undoing_and_saving() {
    let mut ui = Ui::with_file("note.txt", b"one\r\n\xff two\r\n");
    ui.key("cmd-down");
    ui.type_text("Hi ж");
    ui.key("enter");
    ui.key("tab");
    ui.type_text("x");
    assert_eq!(ui.last_row(), pair(4, "    x"));
    assert!(ui.view(|v| v.status()).starts_with("note.txt (edited)"));
    ui.key("shift-cmd-left");
    ui.key("cmd-x");
    assert_eq!(ui.last_row(), pair(4, ""));
    ui.key("cmd-v");
    ui.key("cmd-v");
    assert_eq!(ui.last_row(), pair(4, "    x   x"));
    ui.key("cmd-z");
    ui.key("shift-up");
    ui.text_pixels("editing.png");
    ui.key("cmd-s");
    let saved = b"one\r\n\xff two\r\nHi \xd0\xb6\r\n\tx";
    assert_eq!(on_disk(&ui), saved);
    let status = ui.view(|v| v.status());
    assert!(
        status.starts_with("note.txt  ") && status.contains("  ·  saved  ·  "),
        "{status}"
    );
    // Undo goes back beyond the save.
    for _ in 0..9 {
        ui.key("cmd-z");
    }
    assert!(ui.view(|v| v.modified));
    ui.key("cmd-s");
    assert_eq!(on_disk(&ui), b"one\r\n\xff two\r\n");
    ui.key("shift-cmd-z");
    assert_eq!(ui.row(2), pair(3, "Hi "));
}

// covers: FR-EDIT-1
#[test]
fn the_mouse_places_the_caret_and_selects() {
    let mut ui = Ui::with_file("note.txt", "first line\n\tжж two_2 x\nlast".as_bytes());
    let selected = |ui: &mut Ui| {
        ui.view(|v| {
            let rows = v.rows.iter().filter(|r| !r.selected.is_empty());
            rows.map(|r| r.text[r.selected.clone()].to_owned())
                .collect::<Vec<_>>()
        })
    };
    ui.drag((6, 0), (4, 1));
    assert_eq!(selected(&mut ui), ["line", "    "]);
    ui.drag((99, 0), (99, 0));
    ui.type_text("!");
    assert_eq!(ui.row(0), pair(1, "first line!"));
    ui.double_click((9, 1));
    assert_eq!(selected(&mut ui), ["two_2"]);
    ui.drag((2, 9), (2, 9)); // below the last row
    ui.type_text(".");
    assert_eq!(ui.last_row(), pair(3, "last."));
}

impl Ui {
    /// A right click at a `(column, row)` place of the text. Returns the point.
    fn right_click(&mut self, (column, row): (u32, u32)) -> (f32, f32) {
        let gutter = f32::from(self.view(|v| v.gutter));
        let top = self.top();
        let x = gutter + column as f32 * 7.83 + 1.;
        let y = top + (row as f32 + 0.5) * LINE_HEIGHT;
        self.right_click_at(x, y);
        (x, y)
    }

    fn right_click_at(&mut self, x: f32, y: f32) {
        let window: AnyWindowHandle = self.window.into();
        let position = gpui::point(px(x), px(y));
        let button = MouseButton::Right;
        let down = PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            click_count: 1,
            ..Default::default()
        });
        let up = PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            click_count: 1,
            ..Default::default()
        });
        for event in [down, up] {
            self.cx
                .update_window(window, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(event, cx);
                })
                .unwrap();
        }
        self.settle();
    }

    /// The text in the find or go-to bar, if it is open.
    fn bar_text(&mut self) -> Option<String> {
        self.view(|v| v.bar.as_ref().map(|bar| bar.field.text().to_owned()))
    }

    /// A point in the field of the find bar.
    fn in_bar(&mut self) -> (f32, f32) {
        (200., 600. - STATUS_HEIGHT - BAR_HEIGHT / 2.)
    }

    /// Clicks on a button of the find bar.
    fn click_button(&mut self, label: &str) {
        let order = [PREVIOUS, NEXT, MATCH_CASE, WHOLE_WORD, REGEX, CLOSE];
        let i = order.iter().position(|b| *b == label).unwrap();
        let parts = self.view(|v| v.bar_parts.borrow().clone());
        // After the field and the message.
        let center = parts[2 + i].center();
        self.click_at(f32::from(center.x), f32::from(center.y));
    }

    /// Clicks on a button of the replace row.
    fn click_replace_button(&mut self, label: &str) {
        let i = [REPLACE, REPLACE_ALL]
            .iter()
            .position(|b| *b == label)
            .unwrap();
        let parts = self.view(|v| v.replace_parts.borrow().clone());
        let center = parts[2 + i].center();
        self.click_at(f32::from(center.x), f32::from(center.y));
    }

    fn replace_message(&mut self) -> String {
        self.view(|v| v.replace_message().0)
    }

    fn replace_text(&mut self) -> Option<String> {
        self.view(|v| {
            let bar = v.bar.as_ref()?;
            bar.replace.as_ref().map(|r| r.text().to_owned())
        })
    }

    /// Two fingers on a touchpad, over the text, moving by `pixels` upwards.
    fn swipe(&mut self, phase: gpui::TouchPhase, pixels: f32) {
        let window: AnyWindowHandle = self.window.into();
        let event = PlatformInput::Scroll(gpui::ScrollEvent {
            position: gpui::point(px(300.), px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-pixels))),
            touch_phase: phase,
            ..Default::default()
        });
        self.cx
            .update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(event, cx);
            })
            .unwrap();
        self.settle();
    }

    fn clipboard(&mut self) -> Option<String> {
        self.cx
            .update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }
}

// covers: FR-FIND-1
#[test]
fn find_looks_for_the_selected_text() {
    let mut ui = Ui::with_file("note.txt", b"a needle\nb needle\nc pin");
    ui.double_click((3, 0));
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some("needle"));
    assert_eq!(ui.message(), "1/2");
    assert_eq!(ui.clipboard(), None, "the clipboard is not used");

    // The bar holds one line, so more than one keeps what it has, selected.
    ui.drag((0, 1), (1, 2));
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some("needle"));
    ui.type_text("pin");
    assert_eq!(ui.bar_text().as_deref(), Some("pin"));

    // Without a selection, the bar has the last text, and a selection replaces it again.
    ui.key("escape");
    ui.mouse(&[("down", (2, 1), 1), ("up", (2, 1), 1)]);
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some("pin"));
    ui.double_click((0, 1));
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some("b"));
}

// covers: FR-FIND-1, FR-UI-8, FR-UI-12
#[test]
fn the_find_bar_has_the_keys_and_the_edit_commands_until_the_text_is_clicked() {
    let mut ui = Ui::with_file("note.txt", b"one two\nthree");
    ui.double_click((5, 0));
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some("two"));

    // Keys change the field, never the text.
    ui.key("cmd-c");
    assert_eq!(ui.clipboard().as_deref(), Some("two"));
    ui.key("cmd-x");
    assert_eq!(ui.bar_text().as_deref(), Some(""));
    ui.key("cmd-v");
    ui.key("cmd-v");
    assert_eq!(ui.bar_text().as_deref(), Some("twotwo"));
    for key in ["cmd-x", "cmd-c", "cmd-z", "tab"] {
        ui.key(key);
    }
    assert_eq!(ui.bar_text().as_deref(), Some("twotwo"));
    assert_eq!(ui.row(0), pair(1, "one two"));
    assert_eq!(ui.clipboard().as_deref(), Some("two"));

    // So do the items of the Edit menu, which are on as they apply to the field.
    ui.burger();
    ui.point_at("Edit");
    assert_eq!(
        ui.main_menu()[1][..5],
        strings(&[
            "Undo ⌘Z (off)",
            "Redo ⇧⌘Z (off)",
            "-",
            "Cut ⌘X (off)",
            "Copy ⌘C (off)"
        ])
    );
    ui.key("escape");
    ui.key("cmd-a");
    ui.burger();
    ui.choose(&["Edit", "Cut"]);
    assert_eq!(ui.bar_text().as_deref(), Some(""));
    assert_eq!(ui.clipboard().as_deref(), Some("twotwo"));
    ui.burger();
    ui.choose(&["Edit", "Paste"]);
    assert_eq!(ui.bar_text().as_deref(), Some("twotwo"));

    // And those of a right click on the bar.
    let (x, y) = ui.in_bar();
    ui.right_click_at(x, y);
    assert_eq!(ui.items()[..2], strings(&["Cut ⌘X (off)", "Copy ⌘C (off)"]));
    ui.key("s"); // Select All
    ui.key("enter");
    ui.right_click_at(x, y);
    ui.key("down"); // Cut
    ui.key("enter");
    assert_eq!(ui.bar_text().as_deref(), Some(""));
    ui.right_click_at(x, y);
    ui.key("p");
    ui.key("enter");
    assert_eq!(ui.bar_text().as_deref(), Some("twotwo"));
    assert_eq!(ui.row(0), pair(1, "one two"));

    // A click on the text gives the keys back to it, and the bar stays.
    ui.mouse(&[("down", (0, 1), 1), ("up", (0, 1), 1)]);
    ui.type_text("x");
    ui.key("cmd-z");
    ui.type_text("y");
    assert_eq!(ui.row(1), pair(2, "ythree"));
    assert_eq!(ui.bar_text().as_deref(), Some("twotwo"));
    // A click on the bar takes them again.
    ui.click_at(x, y);
    ui.type_text("!");
    assert_eq!(ui.bar_text().as_deref(), Some("twotwo!"));
    assert_eq!(ui.row(1), pair(2, "ythree"));
}

// covers: FR-FIND-1, FR-FIND-2
#[test]
fn the_buttons_of_the_find_bar_step_toggle_and_close() {
    let mut ui = Ui::with_file("note.txt", b"row 1\nRow 22\nrow 333\nrow x.y");
    ui.key("cmd-f");
    ui.type_text("row");
    assert_eq!(ui.message(), "1/4");
    ui.click_button(NEXT);
    ui.click_button(NEXT);
    assert_eq!(ui.marked(), pair(3, "row"));
    assert_eq!(ui.message(), "3/4");
    ui.click_button(PREVIOUS);
    assert_eq!(ui.marked(), pair(2, "Row"));
    ui.click_button(MATCH_CASE);
    assert_eq!(ui.marked(), pair(3, "row"));
    assert_eq!(ui.message(), "2/3");

    // A regex: the text is one now, and the matches are its own.
    ui.key("cmd-a");
    ui.type_text(r"\d{2,}");
    assert_eq!(ui.message(), "no matches");
    if cfg!(target_os = "macos") {
        ui.key("cmd-up"); // the field has no use for it, so the caret goes to the start
    } else {
        // Ctrl+Home is the start of the field there, as in other editors.
        ui.view(|v| {
            v.perform(otworz_editor::Action::Move {
                motion: otworz_editor::Motion::DocumentStart,
                extend: false,
            })
        });
        ui.settle();
    }
    ui.click_button(REGEX);
    assert_eq!(ui.message(), "1/2");
    assert_eq!(ui.marked(), pair(2, "22"));
    ui.key("enter");
    assert_eq!(ui.marked(), pair(3, "333"));
    ui.type_text("(");
    assert_eq!(ui.message(), "not a regex: unclosed group");
    ui.image("find-problem.png");
    ui.key("backspace");
    ui.type_text("z");
    assert_eq!(ui.message(), "no matches of at most 1 MiB");
    // The keys do the same. Selected text is looked for as it is.
    ui.key("alt-cmd-r");
    assert_eq!(ui.message(), "no matches");
    ui.key("alt-cmd-r");
    ui.key("escape");
    ui.double_click((4, 3));
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some("x"));
    ui.drag((4, 3), (7, 3));
    ui.key("cmd-f");
    assert_eq!(ui.bar_text().as_deref(), Some(r"x\.y"));
    assert_eq!(ui.message(), "1/1");

    ui.click_button(CLOSE);
    assert_eq!(ui.bar_text(), None);
    assert!(ui.view(|v| v.rows.iter().all(|r| r.matches.is_empty())));
    ui.type_text("!");
    assert_eq!(
        ui.row(3),
        pair(4, "row !"),
        "the keys are for the text again"
    );
}

// covers: FR-FIND-1, FR-UI-12
#[test]
fn shift_and_arrows_select_in_the_find_bar() {
    let mut ui = Ui::with_file("note.txt", b"one two");
    ui.key("cmd-f");
    ui.type_text("one two");
    ui.key("shift-left");
    ui.key("shift-left");
    ui.key("shift-left");
    ui.image("find-selection.png");
    assert_eq!(
        ui.view(|v| v.bar.as_ref().unwrap().field.selected_text().to_owned()),
        "two"
    );
    // Copy and Cut take the selection only, and the menus know there is one.
    ui.key("cmd-c");
    assert_eq!(ui.clipboard().as_deref(), Some("two"));
    ui.burger();
    ui.point_at("Edit");
    assert_eq!(ui.main_menu()[1][3..5], strings(&["Cut ⌘X", "Copy ⌘C"]));
    ui.key("escape");
    ui.key("cmd-x");
    assert_eq!(ui.bar_text().as_deref(), Some("one "));
    assert_eq!(ui.row(0), pair(1, "one two"), "the text is not changed");
}

// covers: FR-FIND-4, FR-FIND-2
#[test]
fn replace_steps_through_the_matches_and_replace_all_is_one_undo() {
    let mut ui = Ui::with_file("note.txt", b"key=1\nkey=22\nkey=333\nkey=x\n");
    ui.key("cmd-r");
    assert_eq!(ui.replace_text().as_deref(), Some(""));
    // Nothing to find yet, so the keys go to the first field.
    ui.key("alt-cmd-r");
    ui.type_text(r"key=(\d+)");
    assert_eq!(ui.message(), "1/3");
    ui.key("tab");
    ui.type_text("$1=key");
    assert_eq!(
        ui.bar_text().as_deref(),
        Some(r"key=(\d+)"),
        "typed into the other one"
    );
    ui.image("replace.png");
    // Enter replaces the marked match, then marks the next.
    ui.key("enter");
    assert_eq!(ui.row(0), pair(1, "1=key"));
    assert_eq!(ui.marked(), pair(2, "key=22"));
    assert_eq!(ui.message(), "1/2");
    ui.click_replace_button(REPLACE);
    assert_eq!(ui.row(1), pair(2, "22=key"));
    assert_eq!(ui.marked(), pair(3, "key=333"));
    // A group that the regex does not have.
    ui.type_text("$2");
    ui.key("enter");
    assert_eq!(ui.replace_message(), "the regex has no group “2”");
    assert_eq!(ui.row(2), pair(3, "key=333"), "nothing replaced");
    ui.key("backspace");
    ui.key("backspace");

    // All of them, in the background, as one step to undo.
    ui.view(|v| v.unfocus_bar());
    ui.key("cmd-z");
    ui.key("cmd-z");
    assert_eq!(ui.row(0), pair(1, "key=1"));
    ui.click_replace_button(REPLACE_ALL);
    assert_eq!(ui.replace_message(), "3 matches replaced");
    let rows: Vec<_> = (0..4).map(|i| ui.row(i).1).collect();
    assert_eq!(rows, ["1=key", "22=key", "333=key", "key=x"]);
    assert!(ui.view(|v| v.modified));
    assert_eq!(ui.message(), "no matches of at most 1 MiB");
    // The click on the button gave the bar the keys.
    ui.view(|v| v.unfocus_bar());
    ui.key("cmd-z");
    assert_eq!(ui.row(2), pair(3, "key=333"));
    ui.key("cmd-shift-z");
    assert_eq!(ui.row(2), pair(3, "333=key"));
    // The keys, from the first field too.
    ui.key("cmd-z");
    let (x, y) = ui.in_bar();
    ui.click_at(x, y - BAR_HEIGHT);
    ui.key("cmd-enter");
    assert_eq!(ui.row(1), pair(2, "22=key"));

    // Find alone hides the replace row; reloading is F5 now.
    ui.key("cmd-f");
    assert_eq!(ui.replace_text(), None);
    ui.key("cmd-r");
    assert_eq!(ui.replace_text().as_deref(), Some("$1=key"), "kept");
    ui.key("escape");
    ui.key("f5");
    assert_eq!(
        question(&mut ui).unwrap(),
        "Reload note.txt and lose your changes?"
    );
}

// covers: FR-FIND-2, FR-ENC-4
#[test]
fn a_regex_finds_words_in_a_one_byte_charset() {
    // "мир, Мир, мирный" in Windows-1251, chosen in the status bar's menu of charsets.
    let bytes = b"\xec\xe8\xf0, \xcc\xe8\xf0, \xec\xe8\xf0\xed\xfb\xe9";
    let mut ui = Ui::with_file("note.txt", bytes);
    ui.view(|v| v.set_charset(Charset::Windows1251));
    ui.settle();
    ui.key("cmd-f");
    ui.key("alt-cmd-r");
    ui.type_text(r"\bмир\b");
    assert_eq!(ui.message(), "1/2");
    ui.key("enter");
    assert_eq!(ui.marked(), pair(1, "Мир"));
}

// covers: FR-UI-8, FR-EDIT-1
#[test]
fn a_right_click_opens_a_menu_to_cut_copy_and_paste() {
    let mut ui = Ui::with_file("note.txt", b"one two\nthree");
    let (cut, copy, paste, all) = ("Cut ⌘X", "Copy ⌘C", "Paste ⌘V", "Select All ⌘A");
    let off = |item: &str| format!("{item} (off)");

    // Inside the selection: it stays, for Cut and Copy. Nothing is chosen yet.
    ui.double_click((5, 0));
    ui.right_click((6, 0));
    assert_eq!(ui.items(), [cut, copy, paste, "-", all]);
    ui.image("text-menu.png");
    ui.key("down");
    ui.key("down");
    assert_eq!(ui.items()[1], format!(">{copy}"));
    ui.key("enter");
    assert_eq!(ui.items(), [""; 0]);
    assert_eq!(ui.clipboard().as_deref(), Some("two"));

    // Outside: the caret goes there, and there is nothing to cut or copy.
    let (x, y) = ui.right_click((0, 1));
    assert_eq!(
        ui.items(),
        [off(cut), off(copy), paste.into(), "-".into(), all.into()]
    );
    ui.key("down");
    assert_eq!(ui.items()[2], format!(">{paste}"), "skips what is off");
    // A click on Paste: below the border, the padding and two items.
    ui.click_at(x + 40., y + 2. + 1. + 4. + 24. * 2.5);
    assert_eq!(ui.items(), [""; 0]);
    assert_eq!(ui.row(1), pair(2, "twothree"));

    // Escape and a click elsewhere close it, and change nothing.
    ui.right_click((1, 1));
    ui.key("escape");
    assert_eq!(ui.items(), [""; 0]);
    ui.right_click((1, 1));
    ui.click_at(600., 300.);
    assert_eq!(ui.items(), [""; 0]);
    ui.right_click((1, 1));
    ui.key("s"); // Select All, by its letter
    ui.key("enter");
    ui.right_click((2, 0));
    assert_eq!(ui.items()[0], cut, "inside the selection of everything");
    ui.key("x");
    assert_eq!(ui.items()[0], cut, "a letter of no item does nothing");
    ui.key("escape");
    assert_eq!(ui.row(0), pair(1, "one two"));
}

// covers: FR-UI-8
#[test]
fn a_two_finger_click_on_a_touchpad_keeps_the_menu_open() {
    use gpui::TouchPhase::{Ended, Moved, Started};
    let mut ui = Ui::with_file("numbers.txt", numbered_rows().as_bytes());
    // The fingers touch, click, move a little and leave.
    ui.swipe(Started, 0.);
    ui.right_click((1, 2));
    ui.swipe(Moved, 0.);
    ui.swipe(Moved, 60.);
    ui.swipe(Ended, 0.);
    assert_eq!(ui.items().len(), 5, "still open");
    assert_eq!(ui.row(0).0, "1", "the text stays under its menu");
    ui.key("escape");
    ui.swipe(Moved, 60.);
    assert_ne!(ui.row(0).0, "1", "scrolls again without the menu");
}

// covers: FR-UI-9
#[test]
fn the_bars_are_black_and_the_name_is_in_the_middle() {
    let mut ui = Ui::with_file("note.txt", b"one");
    let image = ui.image("bars.png");
    let scale = image[0].len() as f32 / 1000.;
    let at = |x: f32, y: f32| {
        let p = image[(y * scale) as usize][(x * scale) as usize];
        u32::from_be_bytes([0, p[0], p[1], p[2]])
    };
    let title = crate::tabs::TITLE_HEIGHT;
    assert_eq!(ui.top(), title);
    assert_eq!(at(900., title / 2.), 0x000000, "title bar");
    assert_eq!(at(990., 600. - STATUS_HEIGHT / 2.), 0x000000, "status bar");
    // Elsewhere the title bar of the system shows the name (FR-UI-9).
    if !cfg!(target_os = "macos") {
        return;
    }
    // The letters of the name, from the first to the last, right of ☰.
    let row = &image[(title / 2. * scale) as usize];
    let burger = ((crate::tabs::BURGER_LEFT + crate::tabs::BURGER_SIZE) * scale) as usize;
    let lit: Vec<_> = (burger..row.len()).filter(|x| row[*x][0] > 0x60).collect();
    let (first, last) = (lit[0] as f32 / scale, lit[lit.len() - 1] as f32 / scale);
    assert!(last - first > 20., "{first}..{last}");
    assert!(((first + last) / 2. - 500.).abs() < 4., "{first}..{last}");
}

impl Ui {
    fn settings(&mut self) -> Settings {
        self.cx.update(|cx| Settings::get(cx))
    }

    /// As View › Soft Wrap would leave it. The pane asks for rows that wrap, or not,
    /// when it is drawn next.
    fn soft_wrap(&mut self, on: bool) {
        self.cx
            .update(|cx| crate::settings::change(cx, |s| s.soft_wrap = on));
        self.redraw();
    }

    /// Draws the window, and waits for what that asked for.
    fn redraw(&mut self) {
        let window: AnyWindowHandle = self.window.into();
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        self.settle();
    }

    /// The colour at a point of the window.
    fn pixel(&mut self, x: f32, y: f32) -> u32 {
        let image = self.image("pixel.png");
        let scale = image[0].len() as f32 / 1000.;
        let p = image[(y * scale) as usize][(x * scale) as usize];
        u32::from_be_bytes([0, p[0], p[1], p[2]])
    }
}

// covers: FR-UI-10, FR-UI-12
#[test]
fn view_changes_the_theme_and_a_light_theme_turns_everything_light() {
    let mut ui = Ui::with_file("Shop.java", SHOP_JAVA.as_bytes());
    ui.burger();
    ui.point_at("View");
    let font = format!("Font Size: {DEFAULT_FONT_SIZE} px (off)");
    assert_eq!(
        ui.main_menu()[1],
        strings(&[
            "Theme",
            "✓ Soft Wrap",
            "Show Whitespace",
            "Follow Tail",
            "-",
            &font,
            "Increase Font Size ⌘+",
            "Decrease Font Size ⌘−",
            "Reset Font Size ⌘0 (off)",
        ])
    );
    ui.point_at("Theme");
    assert_eq!(ui.main_menu()[2], strings(&["✓ Dark", "Light", "System"]));
    ui.image("view-themes-dark.png");
    assert_eq!(ui.settings().theme, ThemeName::Dark);

    ui.choose(&["Light"]);
    assert_eq!(ui.settings().theme, ThemeName::Light);
    assert!(ui.main_menu().is_empty(), "closed as any menu");
    assert_eq!(
        color_of(&mut ui, "package"),
        color(Class::Keyword),
        "kept classes"
    );
    // The text, the title bar and the status bar.
    let theme = &crate::theme::LIGHT;
    assert_eq!(ui.pixel(400., 300.), theme.background);
    assert_eq!(ui.pixel(300., TITLE_HEIGHT / 2.), theme.bar);
    assert_eq!(ui.pixel(990., 600. - 1.5), theme.bar, "below the letters");
    ui.burger();
    ui.choose(&["View", "Theme"]);
    assert_eq!(ui.main_menu()[2], strings(&["Dark", "✓ Light", "System"]));
    ui.image("view-themes-light.png");

    ui.choose(&["Dark"]);
    assert_eq!(ui.pixel(400., 300.), DARK.background);
}

// covers: FR-UI-10, FR-UI-12
#[test]
fn the_font_size_changes_with_the_menu_and_the_keys() {
    let text: String = (1..=100).map(|n| format!("line {n}\n")).collect();
    let mut ui = Ui::with_file("lines.txt", text.as_bytes());
    let visible = |ui: &mut Ui| ui.view(|v| v.rows.len());
    let before = visible(&mut ui);
    // The menu stays open for the next step, and shows the size it has now.
    ui.burger();
    ui.choose(&["View", "Increase Font Size"]);
    ui.choose(&["Increase Font Size"]);
    assert_eq!(ui.settings().font_size, DEFAULT_FONT_SIZE + 2);
    let font = format!("Font Size: {} px (off)", DEFAULT_FONT_SIZE + 2);
    assert_eq!(ui.main_menu()[1][5], font);
    assert_eq!(ui.main_menu()[1][6], ">Increase Font Size ⌘+");
    ui.key("escape");
    assert!(ui.main_menu().is_empty());
    assert_eq!(ui.view(|v| v.metrics), Metrics::new(DEFAULT_FONT_SIZE + 2));
    ui.image("font-larger.png");
    assert!(visible(&mut ui) < before, "fewer, larger rows");
    // A click goes to the row under it at the new size.
    let line_height = Metrics::new(DEFAULT_FONT_SIZE + 2).line_height;
    let top = ui.top();
    ui.click_at(200., top + 4.5 * line_height);
    let caret_row = ui.view(|v| v.rows.iter().position(|r| r.caret.is_some()));
    assert_eq!(caret_row, Some(4));
    // The menu shows the size, and the default can be had again.
    ui.burger();
    ui.point_at("View");
    assert_eq!(ui.main_menu()[1][5], font);
    ui.choose(&["Reset Font Size"]);
    assert_eq!(ui.settings().font_size, DEFAULT_FONT_SIZE);
    assert_eq!(visible(&mut ui), before);
    // Reset is off now, so it is no longer chosen, but the menu is still open.
    assert_eq!(ui.main_menu()[1][8], "Reset Font Size ⌘0 (off)");
    assert!(ui.main_menu()[1].iter().all(|item| !item.starts_with('>')));
    ui.key("escape");

    ui.key("cmd-=");
    ui.key("cmd-0");
    assert_eq!(ui.settings().font_size, DEFAULT_FONT_SIZE);
    ui.key("cmd--");
    assert_eq!(ui.settings().font_size, DEFAULT_FONT_SIZE - 1);
    ui.key("cmd-=");
    ui.key("cmd-=");
    assert_eq!(ui.settings().font_size, DEFAULT_FONT_SIZE + 1);
    assert_eq!(ui.row(0).1, "line 1", "the text did not change");

    // At the least size, smaller is off.
    for _ in 0..40 {
        ui.key("cmd--");
    }
    assert_eq!(ui.settings().font_size, MIN_FONT_SIZE);
    ui.burger();
    ui.point_at("View");
    assert_eq!(ui.main_menu()[1][7], "Decrease Font Size ⌘− (off)");
    // Enter keeps the menu open too. Down passes Soft Wrap, Show Whitespace and Follow Tail.
    ui.key("right");
    ui.key("down");
    ui.key("down");
    ui.key("down");
    ui.key("down");
    assert_eq!(ui.main_menu()[1][6], ">Increase Font Size ⌘+");
    ui.key("enter");
    assert_eq!(ui.settings().font_size, MIN_FONT_SIZE + 1);
    assert_eq!(ui.main_menu()[1][6], ">Increase Font Size ⌘+");
    // Any other item closes it, as before.
    ui.choose(&["Theme", "Light"]);
    assert!(ui.main_menu().is_empty());
}

// covers: FR-UI-3, FR-UI-10
#[test]
fn settings_are_saved_and_problems_are_shown() {
    let mut ui = Ui::with_file("note.txt", b"one");
    let folder = ui._dir.as_ref().unwrap().0.clone();
    let path = folder.join("settings").join("settings.toml");
    ui.cx.update(|cx| {
        crate::user_data::start(cx);
        crate::settings::start(Some(path.clone()), cx);
    });
    ui.burger();
    ui.choose(&["View", "Theme", "Light"]);
    ui.burger();
    ui.choose(&["View", "Increase Font Size"]);
    let flushed = ui.cx.update(crate::settings::flush);
    ui.cx.run_until_parked();
    drop(flushed);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(Settings::parse(&text), ui.settings(), "{text}");

    // Settings cannot go where a folder is.
    let mut ui = Ui::with_file("note.txt", b"one");
    let folder = ui._dir.as_ref().unwrap().0.clone();
    ui.cx.update(|cx| {
        crate::user_data::start(cx);
        crate::settings::start(Some(folder), cx);
    });
    ui.key("cmd-=");
    let flushed = ui.cx.update(crate::settings::flush);
    ui.cx.run_until_parked();
    drop(flushed);
    ui.settle();
    let note = ui.view(|v| v.note.clone()).unwrap_or_default();
    assert!(note.starts_with("cannot save the settings"), "{note}");
}

// covers: FR-SAVE-3, FR-SAVE-6
#[test]
fn a_file_changed_by_another_program_is_not_overwritten_silently() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.type_text("my ");
    std::fs::write(ui.path(), "one and more").unwrap();
    ui.key("cmd-s");
    assert!(
        question(&mut ui)
            .unwrap()
            .contains("Another program changed note.txt")
    );
    ui.text_pixels("conflict.png");
    ui.type_text("ignored");
    ui.key("escape");
    assert_eq!(on_disk(&ui), b"one and more");
    assert_eq!(ui.row(0), pair(1, "my one"));

    ui.key("cmd-s");
    ui.key("right");
    ui.key("enter");
    assert_eq!(on_disk(&ui), b"my one");
    assert_eq!(ui.row(0), pair(1, "my one"));
    assert!(!ui.view(|v| v.modified));
    ui.type_text("again ");
    ui.key("cmd-s");
    assert_eq!(
        on_disk(&ui),
        b"again my one",
        "the next save is a normal one"
    );

    let path = ui.path();
    std::fs::remove_file(&path).unwrap();
    ui.type_text("x");
    ui.key("cmd-s");
    assert!(question(&mut ui).unwrap().contains("deleted"));
    std::fs::write(&path, "came back").unwrap();
    ui.key("right");
    ui.key("enter");
    assert!(
        question(&mut ui)
            .unwrap()
            .contains("Another program changed")
    );
    assert_eq!(on_disk(&ui), b"came back");
    ui.key("escape");
    std::fs::remove_file(&path).unwrap();
    ui.key("cmd-s");
    ui.key("right");
    ui.key("enter");
    assert_eq!(on_disk(&ui), b"again xmy one");
}

// covers: FR-SAVE-6
#[test]
fn reloading_asks_before_it_drops_changes() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.type_text("my ");
    ui.key("f5");
    ui.key("enter");
    assert_eq!(ui.row(0), pair(1, "my one"), "the safe answer is the first");
    ui.key("f5");
    ui.key("tab");
    ui.key("enter");
    assert_eq!(ui.row(0), pair(1, "one"));
}

// covers: FR-EDIT-6, FR-FIND-1
#[test]
fn finding_after_editing_looks_at_the_edited_text() {
    let text = numbered_rows();
    let mut ui = Ui::with_file("rows.txt", text.as_bytes());
    ui.type_text("needle\u{20}");
    ui.key("cmd-down");
    ui.type_text("needle");
    ui.key("cmd-f");
    ui.type_text("needle");
    assert_eq!(ui.message(), "1/2");
    ui.key("enter");
    assert_eq!(ui.marked(), pair(50_001, "needle"));
    // The match is selected, so typing replaces it.
    ui.key("escape");
    ui.type_text("x");
    assert_eq!(ui.last_row(), pair(50_001, "x"));
}

// covers: FR-EDIT-1
#[test]
fn the_caret_is_painted_in_its_row() {
    let mut ui = Ui::with_file("note.txt", b"first\nsecond");
    ui.key("down");
    ui.key("end");
    let image = ui.image("caret.png");
    let gutter = f32::from(ui.view(|v| v.gutter));
    let top = ui.top();
    let scale = image[0].len() as f32 / 1000.;
    // Right of the text, where nothing else is drawn.
    let from = ((gutter + 5.5 * CHAR_WIDTH) * scale) as usize;
    let rows = [0., 1., 2.].map(|row| {
        let y = ((top + (row + 0.5) * LINE_HEIGHT) * scale) as usize;
        (from..from + (2. * CHAR_WIDTH * scale) as usize)
            .filter(|x| {
                let p = image[y][*x];
                u32::from_be_bytes([0, p[0], p[1], p[2]]) == DARK.caret
            })
            .count()
    });
    assert!(rows[1] > 0 && rows[0] == 0 && rows[2] == 0, "{rows:?}");
}

// covers: FR-SAVE-5
#[test]
fn too_little_free_space_is_a_question() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.type_text("my ");
    // As if the disk were nearly full.
    let window = ui.window;
    ui.cx.update(|cx| {
        let pane = window.read(cx).unwrap().active_pane().unwrap().clone();
        pane.update(cx, |pane, cx| {
            let how = SaveHow::Replace {
                expected: Expected::File(pane.stamp.clone().unwrap()),
                check_space: true,
            };
            let conflict = Conflict::NoSpace {
                needed: 5_000_000_000,
                available: 1_000_000,
                exists: true,
            };
            let saved = Saved {
                path: pane.file.path.clone(),
                how,
                result: Err(SaveError::Conflict(conflict)),
                reopen: false,
            };
            pane.receive_saved(saved, cx);
        });
    });
    let text = question(&mut ui).unwrap();
    assert!(
        text.contains("needs 5.0 GB") && text.contains("only 1.0 MB"),
        "{text}"
    );
    ui.text_pixels("no-space.png");
    ui.key("right"); // Try anyway
    ui.key("enter");
    assert_eq!(on_disk(&ui), b"my one");
    assert!(!ui.view(|v| v.modified));
}

// covers: FR-VIEW-8, NFR-RES-4
#[test]
fn a_part_of_the_file_not_read_yet_is_drawn_as_placeholders() {
    let mut ui = Ui::with_file("rows.txt", numbered_rows().as_bytes());
    let window: AnyWindowHandle = ui.window.into();
    // Draws a frame, as the screen does, then lets `milliseconds` pass.
    let pass = |ui: &mut Ui, milliseconds: u64| {
        ui.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        for _ in 0..milliseconds / 50 {
            ui.cx.advance_clock(Duration::from_millis(50));
            ui.cx.run_until_parked();
        }
    };
    let press = |ui: &mut Ui, key: &'static str| {
        let key = Keystroke::parse(on_this_os(key)).unwrap();
        ui.cx
            .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
            .unwrap();
    };
    let placeholders = |ui: &mut Ui| ui.view(|v| v.placeholders);
    assert_eq!(ui.row(0), pair(1, "row 1"));

    // A screen that arrives in time is shown without placeholders.
    ui.key("cmd-down");
    assert!(!placeholders(&mut ui));
    ui.key("cmd-up");

    let guard = ui.view(|v| v.session.as_ref().unwrap().stall());
    press(&mut ui, "down");
    pass(&mut ui, 1_000);
    assert!(!placeholders(&mut ui), "the caret stays on this screen");
    assert_eq!(ui.row(0), pair(1, "row 1"), "what is loaded stays");

    press(&mut ui, "cmd-down");
    pass(&mut ui, 200);
    assert!(!placeholders(&mut ui), "too early: it would only flicker");
    pass(&mut ui, 100);
    assert!(
        placeholders(&mut ui),
        "the old rows are not the end of the file"
    );
    let shot = ui.capture("placeholders.png");
    assert!(shot.width() > 0, "drawn without waiting for the storage");

    drop(guard);
    ui.settle();
    assert!(!placeholders(&mut ui));
    assert_eq!(ui.last_row(), pair(50_001, ""));
}

// covers: NFR-RES-4
#[test]
fn a_storage_that_does_not_answer_is_reported() {
    let mut ui = Ui::with_file("note.txt", b"one\ntwo");
    let stalled = |ui: &mut Ui| ui.view(|v| v.status().contains("does not answer"));
    let window: AnyWindowHandle = ui.window.into();
    let pass = |ui: &mut Ui, milliseconds| {
        // Drawing starts the watch, as it does on the screen.
        ui.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        for _ in 0..milliseconds / 250 {
            ui.cx.advance_clock(Duration::from_millis(250));
            ui.cx.run_until_parked();
        }
    };
    pass(&mut ui, 5_000);
    assert!(!stalled(&mut ui), "nothing was asked for");

    let guard = ui.view(|v| v.session.as_ref().unwrap().stall());
    let key = Keystroke::parse("down").unwrap();
    ui.cx
        .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
        .unwrap();
    pass(&mut ui, 1_500);
    assert!(!stalled(&mut ui), "too early");
    pass(&mut ui, 500);
    assert!(stalled(&mut ui));
    assert_eq!(ui.row(0), pair(1, "one"), "what is loaded stays");

    drop(guard);
    ui.settle();
    while stalled(&mut ui) {
        pass(&mut ui, 250);
    }
    assert!(
        ui.view(|v| v.rows[1].caret.is_some()),
        "the key was not lost"
    );
}

// covers: FR-UI-2, FR-VIEW-3
#[test]
fn the_status_bar_describes_the_caret_and_the_file() {
    let mut ui = Ui::with_file("note.txt", "one\r\nżółw \r\n".as_bytes());
    let right = |ui: &mut Ui| ui.view(|v| v.details_text());
    assert_eq!(right(&mut ui), "1:1  ·  UTF-8  ·  CRLF");
    ui.key("down");
    ui.key("right");
    assert_eq!(right(&mut ui), "2:2  ·  UTF-8  ·  CRLF");
    ui.type_text("ab");
    assert_eq!(right(&mut ui), "2:4  ·  UTF-8  ·  CRLF");
    ui.key("cmd-z");
    assert_eq!(right(&mut ui), "2:2  ·  UTF-8  ·  CRLF");

    // The caret stays where it is while the text moves, and the numbers with it.
    let text: String = (1..=50_000).map(|i| format!("row {i}\n")).collect();
    let mut ui = Ui::with_file_at("rows.txt", text.as_bytes(), ":40000:3");
    assert_eq!(right(&mut ui), "40000:3  ·  UTF-8  ·  LF");
    ui.view(|v| v.navigate(|n| Some(n.jump(0))));
    ui.settle();
    assert_eq!(ui.row(0), pair(1, "row 1"));
    assert_eq!(right(&mut ui), "40000:3  ·  UTF-8  ·  LF");

    let mut ui = Ui::with_file("old.csv", b"\xff\xfea\0,\0");
    assert_eq!(right(&mut ui), "1:1  ·  UTF-16 LE  ·  LF  ·  CSV");
}

// covers: FR-UI-2
#[test]
fn messages_win_over_details_in_a_narrow_window() {
    let mut ui = Ui::with_file("Main.java", JAVA.as_bytes());
    // So many pixels of one end of the status bar.
    let bar = |ui: &mut Ui, name: &str, right: bool, width: usize| {
        let rows = ui.image(name);
        let bar = &rows[rows.len() - 2 * STATUS_HEIGHT as usize..];
        let part = |row: &Vec<[u8; 4]>| {
            let from = if right { row.len() - width } else { 0 };
            row[from..from + width].to_vec()
        };
        bar.iter().map(part).collect::<Vec<_>>()
    };
    let wide = bar(&mut ui, "status.png", true, 340);
    ui.view(|v| v.note = Some("a message that is long enough to need more room".to_owned()));
    assert!(
        bar(&mut ui, "status-message.png", true, 340) == wide,
        "there is room for both"
    );
    // No room for the size and the folders, then not for all details either.
    ui.resize(620., 300.);
    let message = bar(&mut ui, "status-medium.png", false, 880);
    ui.resize(560., 300.);
    assert!(bar(&mut ui, "status-narrow.png", false, 880) == message);
}

// covers: FR-VIEW-2
#[test]
fn the_scrollbar_reaches_the_bottom_with_the_text() {
    for lines in [40, 5_000] {
        let text: String = (1..lines).map(|i| format!("row {i}\n")).collect();
        let mut ui = Ui::with_file("rows.txt", text.as_bytes());
        const HEIGHT: f32 = 500.;
        let thumb = |ui: &mut Ui| ui.view(|v| v.thumb(HEIGHT).unwrap());
        let (top, length) = thumb(&mut ui);
        assert_eq!(top, 0.);
        // As with the wheel, and further than there is.
        for _ in 0..lines {
            ui.view(|v| v.navigate(|n| n.scroll(3)));
        }
        ui.settle();
        assert_eq!(ui.last_row(), pair(lines, ""));
        let (top, same) = thumb(&mut ui);
        assert!(
            (top + length - HEIGHT).abs() < 0.01,
            "{lines} lines: {top} + {length}"
        );
        assert!((same - length).abs() < 0.01);
        assert!(ui.view(|v| v.status()).contains("100%"));
        ui.text_pixels(if lines == 40 {
            "bottom.png"
        } else {
            "bottom-long.png"
        });
    }
    let mut ui = Ui::with_file("short.txt", b"one");
    assert!(ui.view(|v| v.thumb(500.)).is_none());
    assert!(!ui.view(|v| v.status()).contains('%'));
}

// covers: NFR-REL-4
#[test]
fn a_bug_in_a_background_job_does_not_lose_changes() {
    let mut ui = Ui::with_file("code.py", b"x = 1\ny = 2\n");
    let plant = |ui: &mut Ui, jobs: &[&'static str]| {
        ui.view(|v| v.session.as_ref().unwrap().plant_bugs(jobs));
    };
    ui.type_text("a");
    ui.key("down");
    ui.type_text("b");

    // Drawing fails once: it works without colours.
    plant(&mut ui, &["show"]);
    ui.key("down");
    assert_eq!(ui.row(1), pair(2, "yb = 2"));
    assert!(ui.view(|v| v.language.is_none()));

    // Editing fails before and after the change: it is as if the key was not pressed.
    for job in ["act", "after act"] {
        plant(&mut ui, &[job]);
        ui.type_text("c");
        let status = ui.view(|v| v.status());
        assert!(status.contains("not done: internal error"), "{status}");
        assert_eq!(ui.last_row(), pair(3, ""));
    }
    ui.type_text("d");
    assert_eq!(ui.last_row(), pair(3, "d"));

    // The status bar cannot be filled in: it keeps the last position. The next key helps.
    let position = |ui: &mut Ui| ui.view(|v| v.details.map(|d| d.caret.line));
    assert_eq!(position(&mut ui), Some(Count::Exact(3)));
    plant(&mut ui, &["describe"]);
    let up = Keystroke::parse("up").unwrap();
    let window: AnyWindowHandle = ui.window.into();
    ui.cx
        .update_window(window, |_, window, cx| window.dispatch_keystroke(up, cx))
        .unwrap();
    ui.key("down");
    assert_eq!(position(&mut ui), Some(Count::Exact(3)));

    // Searching fails, and works the next time.
    plant(&mut ui, &["search"]);
    ui.key("cmd-f");
    ui.type_text("y");
    ui.key("escape");

    // Drawing does not work at all: the text can still be saved.
    plant(&mut ui, &["show", "show"]);
    ui.key("up");
    assert!(ui.view(|v| v.status()).contains("internal error"));
    plant(&mut ui, &["save"]);
    ui.key("cmd-s");
    let status = ui.view(|v| v.status());
    assert!(
        status.contains("not saved, code.py is unchanged"),
        "{status}"
    );
    assert_eq!(on_disk(&ui), b"x = 1\ny = 2\n");
    ui.key("cmd-s");
    assert_eq!(on_disk(&ui), b"ax = 1\nyb = 2\nd");

    // Undo still knows every step.
    for _ in 0..6 {
        ui.key("cmd-z");
    }
    assert_eq!(ui.row(0), pair(1, "x = 1"));
    assert_eq!(ui.row(1), pair(2, "y = 2"));
}

// covers: FR-ENC-1, FR-ENC-4, FR-ENC-7
#[test]
fn the_encoding_is_detected_and_can_be_changed() {
    // "Привет" and "мир" in Windows-1251.
    let bytes = b"\xcf\xf0\xe8\xe2\xe5\xf2\n\xec\xe8\xf0\n";
    let mut ui = Ui::with_file("old.txt", bytes);
    assert_eq!(ui.row(0), pair(1, "Привет"));
    let detected = "1:1  ·  Windows-1251 (detected)  ·  LF";
    assert_eq!(ui.view(|v| v.details_text()), detected);
    assert!(!ui.view(|v| v.is_modified()), "the file is not converted");
    ui.image("detected.png");

    // The user knows better.
    ui.menu(Place::Charset);
    assert!(ui.items().contains(&">Windows-1251".to_owned()));
    ui.image("encodings.png");
    ui.key("home");
    ui.key("enter");
    assert_eq!(ui.items(), [""; 0]);
    assert_eq!(ui.row(1), pair(2, "⟨EC⟩⟨E8⟩⟨F0⟩"));
    assert_eq!(ui.view(|v| v.details_text()), "1:1  ·  not UTF-8  ·  LF");
    ui.key("f5");
    assert_eq!(ui.row(1), pair(2, "⟨EC⟩⟨E8⟩⟨F0⟩"), "the choice stays");
    ui.menu(Place::Charset);
    for _ in 0..3 {
        ui.type_text("w");
    }
    ui.key("enter");
    assert_eq!(ui.view(|v| v.details_text()), "1:1  ·  Windows-1251  ·  LF");

    // Typing, finding and saving use it, too.
    ui.type_text("ж");
    ui.type_text("世");
    let status = ui.view(|v| v.status());
    assert!(status.contains("Windows-1251 has no “世”"), "{status}");
    ui.key("cmd-f");
    ui.type_text("МИР");
    assert_eq!(ui.marked(), pair(2, "мир"));
    ui.key("escape");
    ui.key("cmd-s");
    assert_eq!(on_disk(&ui), [b"\xe6", &bytes[..]].concat());
    ui.key("f5");
    assert_eq!(ui.row(0), pair(1, "жПривет"));
}

// covers: FR-ENC-7
#[test]
fn what_is_detected_can_be_different_after_a_reload() {
    let mut ui = Ui::with_file("note.txt", b"\xcf\xf0\xe8\xe2\xe5\xf2\n");
    assert_eq!(ui.row(0), pair(1, "Привет"));
    std::fs::write(ui.path(), "Привет, мир\n").unwrap();
    ui.key("f5");
    assert_eq!(ui.row(0), pair(1, "Привет, мир"));
    assert_eq!(ui.view(|v| v.details_text()), "1:1  ·  UTF-8  ·  LF");
}

// covers: FR-UI-6
#[test]
fn the_path_leads_to_other_files() {
    let mut ui = Ui::with_file("Main.java", JAVA.as_bytes());
    let file = ui.path();
    let dir = file.parent().unwrap().to_owned();
    std::fs::create_dir(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/Other.java"), "class Other {}\n").unwrap();
    std::fs::write(dir.join("README.md"), "read me\n").unwrap();
    let place = Place::Path {
        current: file,
        folder: dir,
    };
    ui.menu(place.clone());
    assert_eq!(ui.items(), ["src", ">Main.java", "README.md"]);
    ui.key("up");
    ui.key("right");
    assert_eq!(
        ui.items(),
        [">src", "  Other.java", "Main.java", "README.md"]
    );
    ui.image("path-menu.png");
    ui.key("left");
    assert_eq!(ui.items(), [">src", "Main.java", "README.md"]);
    ui.key("enter");
    ui.key("down");
    assert_eq!(
        ui.items(),
        ["src", "  >Other.java", "Main.java", "README.md"]
    );

    // A second click on the same place closes it.
    ui.menu(place.clone());
    assert_eq!(ui.items(), [""; 0]);
    ui.menu(place);
    ui.type_text("r");
    ui.key("enter");
    assert_eq!(ui.row(0), pair(1, "read me"), "in a new tab");
}

// covers: FR-UI-6
#[test]
fn clicks_reach_the_path_and_its_menu() {
    let mut ui = Ui::with_file("Main.java", JAVA.as_bytes());
    let dir = ui.path().parent().unwrap().to_owned();
    std::fs::write(dir.join("a.txt"), "first\n").unwrap();
    ui.resize(420., 400.);
    // The name is the only part that fits, after "…/".
    ui.click_at(60., 400. - STATUS_HEIGHT / 2.);
    assert_eq!(ui.items(), ["a.txt", ">Main.java"]);
    ui.image("path-narrow.png");
    // Outside.
    ui.click_at(380., 100.);
    assert_eq!(ui.items(), [""; 0]);
    ui.click_at(60., 400. - STATUS_HEIGHT / 2.);
    // The upper one of two rows.
    ui.click_at(80., 400. - STATUS_HEIGHT - 24. * 1.5 - 8.);
    assert_eq!(ui.row(0), pair(1, "first"));
}

impl Ui {
    /// The part of the status bar that has the keys.
    fn status_focus(&mut self) -> Option<Place> {
        self.view(|v| v.status_focus.clone())
    }
}

// covers: NFR-A11Y-3, FR-UI-6
#[test]
fn f6_reaches_the_path_and_its_menus_by_key() {
    let mut ui = Ui::with_file("Main.java", JAVA.as_bytes());
    let file = ui.path();
    let dir = file.parent().unwrap().to_owned();
    std::fs::write(dir.join("README.md"), "read me\n").unwrap();
    let name = Place::Path {
        current: file.clone(),
        folder: dir.clone(),
    };
    ui.key("f6");
    assert_eq!(
        ui.status_focus(),
        Some(name.clone()),
        "the name of the file"
    );
    ui.key("enter");
    assert_eq!(ui.items(), [">Main.java", "README.md"]);
    ui.key("escape");
    assert_eq!(ui.items(), [""; 0]);
    assert_eq!(
        ui.status_focus(),
        Some(name.clone()),
        "Esc closes the menu only"
    );

    // The folder before it lists the folder above.
    ui.key("left");
    let folder = Place::Path {
        current: dir.clone(),
        folder: dir.parent().unwrap().to_owned(),
    };
    assert_eq!(ui.status_focus(), Some(folder));
    ui.key("right");
    ui.key("down");
    ui.key("down");
    ui.key("enter");
    assert_eq!(ui.status_focus(), None, "a choice goes back to the text");
    assert_eq!(ui.row(0), pair(1, "read me"), "in a new tab");
}

// covers: NFR-A11Y-3, FR-ENC-4
#[test]
fn f6_reaches_the_encoding_by_key() {
    let bytes = b"\xcf\xf0\xe8\xe2\xe5\xf2\n";
    let mut ui = Ui::with_file("old.txt", bytes);
    ui.key("f6");
    // Past the end it stays at the last part.
    for _ in 0..3 {
        ui.key("right");
    }
    assert_eq!(ui.status_focus(), Some(Place::Charset));
    ui.key("space");
    assert!(ui.items().contains(&">Windows-1251".to_owned()));
    ui.key("home");
    ui.key("enter");
    assert_eq!(ui.view(|v| v.details_text()), "1:1  ·  not UTF-8  ·  LF");
    assert_eq!(ui.status_focus(), None);
}

// covers: NFR-A11Y-3
#[test]
fn keys_other_than_those_of_the_status_bar_go_back_to_the_text() {
    let mut ui = Ui::with_file("note.txt", b"one\n");
    ui.key("f6");
    ui.type_text("x");
    assert_eq!(ui.status_focus(), None);
    assert_eq!(ui.row(0), pair(1, "xone"), "typed where the caret was");
    ui.key("f6");
    ui.key("f6");
    assert_eq!(ui.status_focus(), None, "F6 again goes back");
    ui.key("f6");
    ui.key("cmd-z");
    assert_eq!(ui.status_focus(), None);
    assert_eq!(ui.row(0), pair(1, "one"), "and commands work as always");

    // An untitled document has no folder, but an encoding.
    ui.key("cmd-t");
    ui.key("f6");
    assert_eq!(ui.status_focus(), Some(Place::Charset));
}

impl Ui {
    /// Where the caret is painted in the next frame: pixels from the start of the text,
    /// rows, and opacity.
    fn painted_caret(&mut self) -> Option<(f32, f32, f32)> {
        self.frame("");
        self.view(|v| v.caret.painted)
            .map(|((x, row), _, opacity)| (x, row, opacity))
    }

    fn painted_caret_after(&mut self, milliseconds: u64) -> Option<(f32, f32, f32)> {
        self.cx.advance_clock(Duration::from_millis(milliseconds));
        self.painted_caret()
    }

    /// Frames that were asked for, after delivering them.
    fn next_frames(&mut self) -> usize {
        let window: AnyWindowHandle = self.window.into();
        self.cx
            .update_window(window, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap()
    }
}

// covers: FR-UI-7
#[test]
fn the_caret_glides_to_its_place_and_then_rests() {
    let mut ui = Ui::with_file("note.txt", b"first\nsecond line");
    ui.painted_caret();
    ui.next_frames();
    ui.painted_caret_after(300);
    assert_eq!(
        ui.next_frames(),
        0,
        "nothing moves, so no frames are asked for"
    );

    ui.key("down");
    ui.key("end");
    let start = ui.painted_caret().unwrap();
    assert_eq!((start.0, start.1), (0., 0.), "{start:?}");
    let mut last = start;
    for _ in 0..7 {
        assert!(ui.next_frames() > 0);
        let next = ui.painted_caret_after(16).unwrap();
        assert!(next.0 > last.0 && next.1 > last.1, "{last:?} {next:?}");
        assert_eq!(next.2, 1., "visible while it moves");
        last = next;
    }
    let end = ui.painted_caret_after(16).unwrap();
    assert!(end.0 > last.0 && end.1 == 1., "{end:?}");
    ui.next_frames();
    assert_eq!(ui.painted_caret_after(16).unwrap(), end);
    assert_eq!(ui.next_frames(), 0);
}

// covers: FR-UI-7
#[test]
fn a_key_during_a_glide_continues_from_there() {
    let mut ui = Ui::with_file("note.txt", b"");
    ui.painted_caret();
    ui.type_text("a");
    ui.painted_caret();
    let before = ui.painted_caret_after(50).unwrap();
    ui.type_text("b");
    let after = ui.painted_caret().unwrap();
    assert!(before.0 > 0. && before == after, "{before:?} {after:?}");
    let end = ui.painted_caret_after(120).unwrap();
    assert!(end.0 > 2. * 7., "{end:?}");
}

// covers: FR-UI-7
#[test]
fn the_painted_caret_stays_with_its_text_while_scrolling() {
    let text: String = (0..500).map(|i| format!("line {i}\n")).collect();
    let mut ui = Ui::with_file("note.txt", text.as_bytes());
    for _ in 0..5 {
        ui.key("down");
    }
    ui.painted_caret();
    let before = ui.painted_caret_after(200).unwrap();
    assert_eq!(before.1, 5.);
    ui.view(|v| v.navigate(|n| n.scroll(2)));
    ui.settle();
    assert_eq!(ui.painted_caret().unwrap().1, 3., "it does not glide");

    // Out of the screen and to another part of the file: no way to glide.
    ui.key("pagedown");
    ui.painted_caret_after(200);
    ui.key(if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-end"
    });
    let there = ui.painted_caret().unwrap();
    assert_eq!(ui.painted_caret_after(200).unwrap(), there);
}

// covers: FR-UI-7
#[test]
fn typed_characters_fade_in() {
    let mut ui = Ui::with_file("note.txt", b"one two");
    ui.painted_caret();
    ui.key("end");
    ui.frame("typed-0-before.png");
    let before = ui.frame_after(200, "");
    ui.type_text(" MMM");
    let names = ["typed-1.png", "typed-2.png", "typed-3.png", "typed-4.png"];
    let first = ui.frame(names[0]);
    let mut images = vec![first];
    images.extend(names[1..].iter().map(|name| ui.frame_after(60, name)));
    let gutter = f32::from(ui.view(|v| v.gutter));
    let scale = before[0].len() as f32 / 1000.;
    // Between the place where the caret starts and the one where it stops.
    let from = ((gutter + 8.2 * 7.83) * scale) as usize;
    let to = ((gutter + 10.6 * 7.83) * scale) as usize;
    let top = (ui.top() * scale) as usize;
    let row = top + (LINE_HEIGHT * scale) as usize;
    let brightest = |image: &Vec<Vec<[u8; 4]>>| {
        let pixels = image[top..row].iter().flat_map(|row| &row[from..to]);
        pixels.map(|p| p[0]).max().unwrap()
    };
    let ours: Vec<u8> = images.iter().map(&brightest).collect();
    let [first, .., last] = ours[..] else {
        unreachable!()
    };
    // Readable at once, and soon like all other text.
    assert!(first > 0x1e + 25, "{ours:?}");
    assert!(first < last - 60 && last > 0xb0, "{ours:?}");
    let appearing = ui.view(|v| v.caret.is_fading());
    assert!(!appearing);
}

// covers: FR-UI-7
#[test]
fn only_typed_characters_fade_in() {
    let mut ui = Ui::with_file("note.txt", b"one two\nthree");
    ui.painted_caret();
    for (key, fades) in [
        ("x", true),
        ("backspace", false),
        (
            if cfg!(target_os = "macos") {
                "cmd-z"
            } else {
                "ctrl-z"
            },
            false,
        ),
        ("enter", false),
        ("down", false),
    ] {
        if key == "x" {
            ui.type_text(key);
        } else {
            ui.key(key);
        }
        assert_eq!(ui.view(|v| v.caret.is_fading()), fades, "{key}");
        ui.painted_caret();
    }
}

// covers: FR-UI-7
#[test]
fn the_caret_blinks_softly_and_stays_visible_while_typing() {
    let mut ui = Ui::with_file("note.txt", b"text");
    let window: AnyWindowHandle = ui.window.into();
    ui.cx
        .update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    ui.settle();
    ui.painted_caret();
    let mut opacities = Vec::new();
    for _ in 0..30 {
        opacities.push(ui.painted_caret_after(50).unwrap().2);
    }
    assert!(opacities[..9].iter().all(|o| *o == 1.), "{opacities:?}");
    assert!(opacities[13..19].iter().all(|o| *o == 0.), "{opacities:?}");
    assert!(opacities[23..29].iter().all(|o| *o == 1.), "{opacities:?}");
    let soft = opacities.iter().filter(|o| **o > 0. && **o < 1.).count();
    assert!(soft >= 3, "{opacities:?}");
    for _ in 0..20 {
        ui.type_text("a");
        assert_eq!(ui.painted_caret_after(100).unwrap().2, 1.);
    }
}

// covers: FR-UI-7
#[test]
fn nothing_glides_or_fades_for_users_who_want_less_motion() {
    let mut ui = Ui::with_file("note.txt", b"first\nsecond");
    ui.cx.update(|cx| cx.set_reduce_motion(true));
    ui.painted_caret();
    ui.next_frames();
    ui.key("down");
    ui.type_text("abc");
    let at_once = ui.painted_caret().unwrap();
    assert!(at_once.0 > 20. && at_once.1 == 1., "{at_once:?}");
    assert_eq!(ui.next_frames(), 0);
    assert!(!ui.view(|v| v.caret.is_fading()));
    assert_eq!(ui.painted_caret_after(200).unwrap(), at_once);
}

// covers: FR-UI-7
#[test]
fn each_edit_makes_the_caret_pulse_and_it_is_soon_at_its_place() {
    let mut ui = Ui::with_file("note.txt", b"");
    ui.painted_caret();
    let grown = |ui: &mut Ui| ui.view(|v| v.caret.painted).unwrap().1;
    // Pixels in the colour of the caret, between the title bar and the status bar, whose
    // grey letters have such pixels too.
    let top = ui.top();
    let caret = |image: Vec<Vec<[u8; 4]>>| {
        let [_, r, g, b] = DARK.caret.to_be_bytes();
        let near = |p: &&[u8; 4]| {
            let close = |a: u8, b: u8| a.abs_diff(b) <= 2;
            close(p[0], r) && close(p[1], g) && close(p[2], b)
        };
        let scale = image.len() as f32 / 600.;
        let text = (top * scale) as usize..((600. - STATUS_HEIGHT) * scale) as usize;
        image[text].iter().flatten().filter(near).count()
    };
    ui.type_text("a");
    let mut sizes = vec![caret(ui.frame("pulse-0.png"))];
    let mut growth = vec![grown(&mut ui)];
    let mut places = Vec::new();
    for i in 1..=12 {
        ui.cx.advance_clock(Duration::from_millis(30));
        sizes.push(caret(ui.frame(&format!("pulse-{i}.png"))));
        places.push(ui.view(|v| v.caret.painted).unwrap().0.0);
        growth.push(grown(&mut ui));
    }
    // At its place after a few frames: it never lags behind the text.
    let place = places[11];
    assert!(place > 6. && places[1] == place, "{places:?}");
    let most = growth.iter().copied().fold(0., f32::max);
    assert!(
        most > 0.9 && growth[0] == 0. && growth[12] == 0.,
        "{growth:?}"
    );
    // It really is painted larger for a moment.
    let largest = sizes.iter().copied().max().unwrap_or(0);
    assert!(sizes[12] > 0 && largest >= 2 * sizes[12], "{sizes:?}");
    ui.next_frames();
    ui.painted_caret_after(16);
    assert_eq!(ui.next_frames(), 0, "nothing moves anymore");

    // Moving does not pulse.
    ui.key("left");
    for _ in 0..12 {
        ui.painted_caret_after(30);
        assert_eq!(grown(&mut ui), 0.);
    }
}

impl Ui {
    fn burger(&mut self) {
        let x = crate::tabs::BURGER_LEFT + crate::tabs::BURGER_SIZE / 2.;
        self.click_at(x, TITLE_HEIGHT / 2.);
    }

    /// The open levels of the main menu.
    fn main_menu(&mut self) -> Vec<Vec<String>> {
        let window = self.window;
        let levels = self
            .cx
            .update(|cx| window.read(cx).unwrap().main_menu_levels(cx));
        let mac = |level: Vec<String>| level.into_iter().map(as_on_mac).collect();
        levels.into_iter().map(mac).collect()
    }

    /// Where the item with this label is, in the last open level.
    fn main_menu_item(&mut self, label: &str) -> (f32, f32) {
        let window = self.window;
        let point = self
            .cx
            .update(|cx| window.read(cx).unwrap().main_menu_point(label, cx));
        point.unwrap_or_else(|| panic!("no {label} in {:?}", self.main_menu()))
    }

    /// Rests the mouse on an item, which opens its submenu.
    fn point_at(&mut self, label: &str) {
        let (x, y) = self.main_menu_item(label);
        let window: AnyWindowHandle = self.window.into();
        let event = PlatformInput::MouseMove(MouseMoveEvent {
            position: gpui::point(px(x), px(y)),
            ..Default::default()
        });
        self.cx
            .update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(event, cx);
            })
            .unwrap();
        self.settle();
    }

    /// Clicks on items one after the other: File, then New Window.
    fn choose(&mut self, labels: &[&str]) {
        let (last, path) = labels.split_last().unwrap();
        for label in path {
            self.point_at(label);
        }
        let (x, y) = self.main_menu_item(last);
        self.click_at(x, y);
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

// covers: FR-UI-12
#[test]
fn the_main_menu_has_file_edit_view_and_help() {
    let mut ui = Ui::with_file("note.txt", b"one");
    assert!(ui.main_menu().is_empty());
    ui.burger();
    assert_eq!(ui.main_menu(), [strings(&["File", "Edit", "View", "Help"])]);
    ui.point_at("File");
    let file = &ui.main_menu()[1];
    assert_eq!(
        *file,
        strings(&[
            "New File ⌘T",
            "New Window ⌘N",
            "-",
            "Open… ⌘O",
            "Open Recent",
            "-",
            "Save File ⌘S",
            "Save As… ⇧⌘S",
            "-",
            "Close Tab ⌘W",
            "Close Window ⇧⌘W",
        ])
    );
    assert_eq!(ui.main_menu()[0][0], ">File");
    // The file just opened is the first of the recent ones.
    ui.point_at("Open Recent");
    let recent = ui.main_menu()[2].clone();
    assert_eq!(recent, strings(&["note.txt", "-", "Clear Recently Opened"]));
    ui.image("main-menu-recent.png");
    // Back to the top level, which closes the submenus.
    ui.point_at("Edit");
    let levels = ui.main_menu();
    assert_eq!(levels.len(), 2);
    assert_eq!(
        levels[1],
        strings(&[
            "Undo ⌘Z (off)",
            "Redo ⇧⌘Z (off)",
            "-",
            "Cut ⌘X",
            "Copy ⌘C",
            "Paste ⌘V",
            "-",
            "Duplicate Line ⌘D",
            "Delete Line ⇧⌘K",
            "Move Line Up ⌥↑",
            "Move Line Down ⌥↓",
            "Toggle Line Comment ⌘/",
            "-",
            "Selection",
            "Convert",
            "-",
            "Find ⌘F",
            "Replace ⌘R",
            "Find Next ⌘G",
            "Find Previous ⇧⌘G",
        ]),
        "nothing to undo or redo; Cut and Copy take the whole line when nothing is selected"
    );
    ui.point_at("Help");
    let version = format!("Version {} (off)", env!("OTWORZ_VERSION"));
    assert_eq!(ui.main_menu()[1], strings(&["Report an Issue…", &version]));
    // An item that is off does nothing.
    let (x, y) = ui.main_menu_item(&format!("Version {}", env!("OTWORZ_VERSION")));
    ui.click_at(x, y);
    assert_eq!(ui.main_menu().len(), 2, "still open");
    ui.image("main-menu-help.png");
    assert_eq!(
        crate::tabs::ISSUES,
        "https://github.com/mrk-andreev/otworz/issues/new"
    );
}

// covers: FR-UI-12, FR-EDIT-4
#[test]
fn edit_items_do_what_their_keys_do() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.type_text("x");
    assert_eq!(ui.row(0).1, "xone");
    ui.burger();
    ui.point_at("Edit");
    assert_eq!(
        ui.main_menu()[1][..2],
        strings(&["Undo ⌘Z", "Redo ⇧⌘Z (off)"])
    );
    ui.choose(&["Edit", "Undo"]);
    assert!(ui.main_menu().is_empty(), "closed after the click");
    assert_eq!(ui.row(0).1, "one");
    ui.burger();
    ui.point_at("Edit");
    assert_eq!(
        ui.main_menu()[1][..2],
        strings(&["Undo ⌘Z (off)", "Redo ⇧⌘Z"])
    );
    ui.choose(&["Edit", "Redo"]);
    assert_eq!(ui.row(0).1, "xone");
    // Keys go to the text again. Cut and Copy are on with a selection.
    ui.key("cmd-a");
    ui.burger();
    ui.point_at("Edit");
    assert_eq!(ui.main_menu()[1][3..5], strings(&["Cut ⌘X", "Copy ⌘C"]));
    ui.choose(&["Edit", "Copy"]);
    assert_eq!(ui.clipboard().as_deref(), Some("xone"));
    ui.burger();
    ui.choose(&["Edit", "Cut"]);
    assert_eq!(ui.row(0).1, "");
    ui.burger();
    ui.point_at("Edit");
    assert_eq!(
        ui.main_menu()[1][3..5],
        strings(&["Cut ⌘X (off)", "Copy ⌘C (off)"])
    );
    ui.key("escape");
    ui.burger();
    ui.choose(&["Edit", "Paste"]);
    assert_eq!(ui.row(0).1, "xone");
    ui.burger();
    ui.choose(&["Edit", "Find"]);
    assert!(ui.view(|v| v.bar.is_some()), "the find bar is open");
    ui.type_text("on");
    assert_eq!(ui.marked(), ("1".to_owned(), "on".to_owned()));
}

// covers: FR-UI-12, FR-FIND-1
#[test]
fn find_next_and_previous_are_in_the_menu() {
    let mut ui = Ui::with_file("note.txt", b"a one\nb one\nc one");
    // Nothing was searched for yet, so it asks what to find.
    ui.burger();
    ui.choose(&["Edit", "Find Next"]);
    assert!(ui.view(|v| v.bar.is_some()), "the find bar is open");
    ui.type_text("one");
    assert_eq!(ui.marked().0, "1");
    ui.burger();
    ui.choose(&["Edit", "Find Next"]);
    assert_eq!(ui.marked().0, "2");
    ui.burger();
    ui.choose(&["Edit", "Find Next"]);
    assert_eq!(ui.marked().0, "3");
    ui.burger();
    ui.choose(&["Edit", "Find Previous"]);
    assert_eq!(ui.marked().0, "2");
}

// covers: FR-UI-12
#[test]
fn the_main_menu_works_with_the_keys() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.type_text("x");
    ui.burger();
    ui.key("down");
    assert_eq!(ui.main_menu()[0][0], ">File");
    // A submenu opens as soon as its item is chosen.
    assert_eq!(ui.main_menu().len(), 2);
    ui.key("down");
    ui.key("right");
    let levels = ui.main_menu();
    assert_eq!(levels[0][1], ">Edit");
    assert_eq!(levels[1][0], ">Undo ⌘Z");
    // Round the end, past the separator.
    ui.key("up");
    assert_eq!(
        ui.main_menu()[1].last().map(String::as_str),
        Some(">Find Previous ⇧⌘G")
    );
    ui.key("left");
    ui.key("up");
    assert_eq!(ui.main_menu()[0][0], ">File");
    ui.key("down");
    ui.key("right");
    ui.key("enter");
    assert!(ui.main_menu().is_empty());
    assert_eq!(ui.row(0).1, "one", "undone");
    // Escape closes it, and the text does not see the keys meanwhile.
    ui.burger();
    ui.key("down");
    ui.type_text("z");
    ui.key("escape");
    assert!(ui.main_menu().is_empty());
    assert_eq!(ui.row(0).1, "one");
}

// covers: FR-UI-12
#[test]
fn a_click_beside_the_main_menu_closes_it_and_does_nothing_else() {
    let mut ui = Ui::with_file("note.txt", b"one\ntwo");
    ui.burger();
    ui.point_at("File");
    // On the text, which would move the caret to the last row.
    ui.click_at(400., 300.);
    assert!(ui.main_menu().is_empty());
    let caret_row = ui.view(|v| v.rows.iter().position(|r| r.caret.is_some()));
    assert_eq!(caret_row, Some(0), "the click only closed the menu");
    ui.burger();
    assert_eq!(ui.main_menu().len(), 1);
    // ☰ closes it again.
    ui.burger();
    assert!(ui.main_menu().is_empty());
}

// covers: FR-UI-12
#[test]
fn recent_files_can_be_cleared() {
    let mut ui = Ui::with_file("note.txt", b"one");
    let path = ui.path();
    assert_eq!(ui.cx.update(|cx| crate::recent::list(cx)), [path]);
    ui.burger();
    ui.choose(&["File", "Open Recent", "Clear Recently Opened"]);
    assert!(ui.cx.update(|cx| crate::recent::list(cx)).is_empty());
    ui.burger();
    ui.point_at("File");
    ui.point_at("Open Recent");
    assert_eq!(
        ui.main_menu()[2],
        strings(&["No recent files (off)", "-", "Clear Recently Opened (off)"])
    );
}

// covers: FR-UI-1, FR-UI-12
#[test]
fn keys_open_a_new_window_and_a_new_tab() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.key("cmd-n");
    assert_eq!(ui.cx.update(|cx| cx.windows()).len(), 2);
    // From the find bar too, which has no use for them.
    ui.key("cmd-f");
    ui.key("cmd-t");
    let window = ui.window;
    let labels = ui.cx.update(|cx| window.read(cx).unwrap().labels(cx));
    assert_eq!(labels, ["note.txt", "Untitled"]);
    assert_eq!(ui.cx.update(|cx| cx.windows()).len(), 2);
}

// covers: FR-UI-12
#[test]
fn a_new_window_has_no_tabs_and_new_file_asks_for_a_name() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.burger();
    ui.choose(&["File", "New Window"]);
    let windows = ui.cx.update(|cx| cx.windows());
    assert_eq!(windows.len(), 2);
    let empty: WindowHandle<Tabs> = windows
        .into_iter()
        .filter_map(|w| w.downcast())
        .find(|w| *w != ui.window)
        .unwrap();
    let panes = ui.cx.update(|cx| empty.read(cx).unwrap().panes().count());
    assert_eq!(panes, 0);
    let mut other = Ui {
        cx: ui.cx,
        window: empty,
        _dir: None,
    };
    other.frame("empty-window.png");
    // Without a file, only what needs none is on.
    other.burger();
    other.point_at("File");
    let file = other.main_menu()[1].clone();
    assert!(file.contains(&"Save File ⌘S (off)".to_owned()), "{file:?}");
    assert!(file.contains(&"Close Tab ⌘W (off)".to_owned()), "{file:?}");
    assert!(file.contains(&"New File ⌘T".to_owned()), "{file:?}");
    other.point_at("Edit");
    assert!(
        other.main_menu()[1]
            .iter()
            .all(|i| i == "-" || i.ends_with("(off)"))
    );
    other.key("escape");
    // New File puts a tab into the empty window.
    other.key("cmd-t");
    let names = other.cx.update(|cx| empty.read(cx).unwrap().labels(cx));
    assert_eq!(names, ["Untitled"]);
}

// covers: FR-UI-12, FR-SAVE-1
#[test]
fn a_new_file_is_an_untitled_tab_until_it_is_saved() {
    let mut ui = Ui::with_file("note.txt", b"one");
    ui.burger();
    ui.choose(&["File", "New File"]);
    ui.key("cmd-t");
    let labels = |ui: &mut Ui| {
        let window = ui.window;
        ui.cx.update(|cx| window.read(cx).unwrap().labels(cx))
    };
    assert_eq!(labels(&mut ui), ["note.txt", "Untitled", "Untitled 2"]);
    assert_eq!(ui.row(0).1, "");
    // Nothing to lose, so it closes without a question; its name is free again.
    ui.key("cmd-w");
    assert_eq!(labels(&mut ui), ["note.txt", "Untitled"]);
    assert!(ui.view(|v| v.is_untitled()));
    ui.type_text("class A {}");
    assert_eq!(ui.row(0).1, "class A {}");
    assert_eq!(labels(&mut ui)[1], "● Untitled");
    // It is in no file that could have changed, or be read again.
    ui.key("f5");
    assert_eq!(ui.row(0).1, "class A {}");
    ui.key("cmd-w");
    assert_eq!(question(&mut ui).unwrap(), "Save changes to Untitled?");
    ui.key("escape");
    // Saving asks where with the dialog of the system, which tests cannot answer, so
    // this saves as if the user had chosen a name.
    let path = ui.path().with_file_name("A.java");
    let window = ui.window;
    ui.cx.update(|cx| {
        let pane = window.read(cx).unwrap().active_pane().unwrap().clone();
        pane.update(cx, |pane, cx| {
            let how = SaveHow::Replace {
                expected: Expected::Anything,
                check_space: true,
            };
            pane.start_save(path.clone(), how, cx);
        });
    });
    ui.settle();
    assert_eq!(std::fs::read(&path).unwrap(), b"class A {}");
    assert!(!ui.view(|v| v.is_untitled() || v.modified));
    assert_eq!(labels(&mut ui), ["note.txt", "A.java"]);
    assert_eq!(ui.cx.update(|cx| crate::recent::list(cx))[0], path);
    // The name tells the language now.
    assert_eq!(ui.view(|v| v.language), Some(otworz_editor::Language::Java));
    assert_eq!(look_of(&mut ui, "class"), DARK.look(Class::Keyword));
    // From now on it is a file like any other, and Undo still knows the typing.
    ui.key("cmd-end");
    ui.type_text(" // x");
    ui.key("cmd-s");
    assert_eq!(std::fs::read(&path).unwrap(), b"class A {} // x");
    // A word at a time.
    ui.key("cmd-z");
    assert_eq!(ui.row(0).1, "class A {} // ");
}

// Key layouts against baselines (docs/testing.md §4.4). Behaviour is asserted in the
// tests above; these catch changes in how it looks.

// covers: FR-SYN-1, FR-UI-12
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "no Linux baseline yet: make it with UPDATE_SCREENSHOTS=1 on the CI image"
)]
fn screenshot_of_java_in_the_dark_theme() {
    let mut ui = Ui::with_file("Shop.java", SHOP_JAVA.as_bytes());
    ui.assert_screenshot("java-dark");
}

// covers: FR-VIEW-4, FR-VIEW-5
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "no Linux baseline yet: make it with UPDATE_SCREENSHOTS=1 on the CI image"
)]
fn screenshot_of_invalid_bytes_and_a_long_line() {
    let mut bytes = b"bad \xff byte\r\ncontrol \x01\x1b here\nlong: ".to_vec();
    bytes.extend(b"0123456789".repeat(200));
    bytes.extend(b"\nend");
    let mut ui = Ui::with_file("odd.bin", &bytes);
    ui.assert_screenshot("invalid-and-long");
}

// covers: FR-UI-10, FR-UI-12
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "no Linux baseline yet: make it with UPDATE_SCREENSHOTS=1 on the CI image"
)]
fn screenshot_of_the_view_menu_in_the_light_theme() {
    let mut ui = Ui::with_file("notes.md", b"# Notes\n\nSome *text* and `code`.\n");
    ui.burger();
    ui.point_at("View");
    ui.point_at("Theme");
    ui.choose(&["Light"]);
    ui.burger();
    ui.point_at("View");
    ui.point_at("Theme");
    ui.assert_screenshot("view-menu-light");
}

/// Whose baselines a screenshot is compared with. The system font draws text a little
/// differently in each major version of macOS and on each kind of processor.
#[cfg(target_os = "macos")]
fn screenshot_system() -> String {
    let version = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .unwrap()
        .stdout;
    let version = String::from_utf8_lossy(&version);
    let major = version.trim().split('.').next().unwrap_or_default();
    format!("macos-{major}-{}", std::env::consts::ARCH)
}

#[cfg(not(target_os = "macos"))]
fn screenshot_system() -> String {
    std::env::consts::OS.to_owned()
}

/// Runs `work` where blocking is allowed: the test thread is the UI thread.
fn on_io_thread<R: Send>(work: impl FnOnce(&IoCtx) -> R + Send) -> R {
    std::thread::scope(|s| {
        s.spawn(|| work(&IoCtx::for_background_thread()))
            .join()
            .unwrap()
    })
}

/// Leftover journals in this process's folder, by what they are about.
fn leftover_journals() -> Vec<otworz_editor::journal::Found> {
    on_io_thread(crate::session::leftover_journals)
}

fn has_leftover(path: &std::path::Path) -> bool {
    let wanted = otworz_editor::journal::Name::File(path.to_owned());
    leftover_journals().iter().any(|f| f.name == wanted)
}

// covers: FR-SAVE-7, NFR-REL-4
#[test]
fn unsaved_changes_come_back_after_a_crash() {
    let mut ui = Ui::with_file("crash.txt", b"hello\n");
    ui.type_text("dear ");
    let path = ui.path();
    assert!(!has_leftover(&path), "its tab holds the journal");
    // The tab dies with the process.
    ui.view(|v| v.session.take().unwrap().crash());
    assert!(has_leftover(&path));

    let mut again = Ui::open(path.clone().into_os_string());
    assert_eq!(again.row(0).1, "dear hello");
    assert!(again.view(|v| v.modified), "not saved yet");
    let note = again.view(|v| v.note.clone()).unwrap_or_default();
    assert!(note.ends_with("are back"), "{note}");
    assert!(!has_leftover(&path), "the new tab took it over");
    again.type_text("my ");
    again.view(|v| v.session.take().unwrap().crash());

    let mut third = Ui::open(path.clone().into_os_string());
    // The caret is not kept: it starts at the top.
    assert_eq!(
        third.row(0).1,
        "my dear hello",
        "what came back, and what followed"
    );
    third.key("cmd-s");
    assert_eq!(std::fs::read(&path).unwrap(), b"my dear hello\n");
    third.type_text("oh ");
    // Undone to what is saved: nothing to keep.
    third.key("cmd-z");
    assert!(!third.view(|v| v.modified));
    third.view(|v| v.session.take().unwrap().crash());
    assert!(!has_leftover(&path));
    drop(ui);
}

// covers: FR-SAVE-7
#[test]
fn changes_are_kept_but_not_applied_when_the_file_changed() {
    let mut ui = Ui::with_file("changed.txt", b"one\n");
    ui.type_text("1");
    let path = ui.path();
    ui.view(|v| v.session.take().unwrap().crash());
    std::fs::write(&path, b"two\n").unwrap();
    // Not opened at start: only when the user opens it.
    let left = on_io_thread(crate::session::left_behind);
    assert!(!left.contains(&crate::session::LeftBehind::File(path.clone())));

    let mut again = Ui::open(path.clone().into_os_string());
    assert_eq!(again.row(0).1, "two");
    assert!(!again.view(|v| v.modified));
    let note = again.view(|v| v.note.clone()).unwrap_or_default();
    assert!(note.contains("the file has changed since"), "{note}");
    drop(again);
    let found = leftover_journals();
    let wanted = otworz_editor::journal::Name::File(path);
    let kept = found.into_iter().find(|f| f.name == wanted).expect("kept");
    on_io_thread(|io| kept.leftover.remove(io)).unwrap();
    drop(ui);
}

// covers: FR-SAVE-7
#[test]
fn an_untitled_document_comes_back_in_a_tab_of_its_own() {
    let mut ui = Ui::with_file("other.txt", b"x");
    ui.key("cmd-t");
    ui.type_text("draft");
    assert!(ui.view(|v| v.is_untitled()));
    let before: Vec<_> = leftover_journals()
        .iter()
        .map(|f| f.leftover.path().to_owned())
        .collect();
    ui.view(|v| v.session.take().unwrap().crash());
    let left = on_io_thread(crate::session::left_behind);
    let journal = left
        .into_iter()
        .find_map(|l| match l {
            crate::session::LeftBehind::Untitled(j) if !before.contains(&j) => Some(j),
            _ => None,
        })
        .expect("listed for the start");

    let window = ui.window;
    ui.cx
        .update(|cx| {
            window.update(cx, |tabs, window, cx| {
                tabs.add_recovered(vec![journal.clone()], window, cx);
            })
        })
        .unwrap();
    ui.settle();
    assert!(ui.view(|v| v.is_untitled() && v.modified));
    assert_eq!(ui.row(0).1, "draft");
    // Given up: closing without saving removes the journal.
    let closing = ui.view(|v| v.session.take().unwrap().close());
    futures::executor::block_on(closing).unwrap();
    assert!(!journal.exists());
}

// covers: FR-EDIT-7, FR-EDIT-8
#[test]
fn enter_keeps_indentation_and_tab_indents_and_outdents() {
    let mut ui = Ui::with_file("code.py", b"    one\n    two\n");
    ui.key("cmd-right");
    ui.key("enter");
    assert_eq!(ui.row(1).1, "    ");
    ui.type_text("mid");
    assert_eq!(ui.row(1).1, "    mid");

    // Settings control tab width and indent_with_spaces.
    ui.cx.update(|cx| {
        crate::settings::change(cx, |s| {
            s.tab_width = 2;
            s.indent_with_spaces = true;
        });
    });
    ui.settle();
    ui.key("cmd-a");
    ui.key("tab");
    assert_eq!(ui.row(0).1, "      one");
    assert_eq!(ui.row(1).1, "      mid");
    assert_eq!(ui.row(2).1, "      two");
    ui.key("shift-tab");
    assert_eq!(ui.row(0).1, "    one");
    assert_eq!(ui.row(1).1, "    mid");
    assert_eq!(ui.row(2).1, "    two");
}

// covers: FR-EDIT-9
#[test]
fn line_operations_work_from_keys_and_edit_menu() {
    let mut ui = Ui::with_file("script.py", b"a = 1\nb = 2\n");
    ui.key("cmd-d");
    assert_eq!(ui.row(0).1, "a = 1");
    assert_eq!(ui.row(1).1, "a = 1");
    assert_eq!(ui.row(2).1, "b = 2");

    ui.key("alt-down");
    assert_eq!(ui.row(1).1, "b = 2");
    assert_eq!(ui.row(2).1, "a = 1");

    ui.key("cmd-/");
    assert_eq!(ui.row(2).1, "# a = 1");
    ui.key("cmd-/");
    assert_eq!(ui.row(2).1, "a = 1");

    ui.key("cmd-shift-k");
    assert_eq!(ui.row(0).1, "a = 1");
    assert_eq!(ui.row(1).1, "b = 2");
}

// covers: FR-EDIT-10
#[test]
fn copy_cut_and_paste_whole_lines_without_selection() {
    let mut ui = Ui::with_file("lines.txt", b"first\nsecond\n");
    ui.key("right");
    ui.key("cmd-c");
    assert_eq!(ui.clipboard().as_deref(), Some("first\n"));
    ui.key("down");
    ui.key("cmd-v");
    assert_eq!(ui.row(0).1, "first");
    assert_eq!(ui.row(1).1, "first");
    assert_eq!(ui.row(2).1, "second");

    ui.key("cmd-x");
    assert_eq!(ui.clipboard().as_deref(), Some("second\n"));
    assert_eq!(ui.row(0).1, "first");
    assert_eq!(ui.row(1).1, "first");
    assert_eq!(ui.row(2).1, "");
}

// covers: FR-EDIT-11
#[test]
fn triple_click_and_dragging_extends_by_words_or_lines() {
    let mut ui = Ui::with_file("words.txt", b"one two three\nfour five\nsix\n");
    // Double click on "two" and drag to "three".
    ui.mouse(&[
        ("down", (5, 0), 1),
        ("up", (5, 0), 1),
        ("down", (5, 0), 2),
        ("move", (10, 0), 2),
        ("up", (10, 0), 2),
    ]);
    ui.key("cmd-c");
    assert_eq!(ui.clipboard().as_deref(), Some("two three"));

    // Triple click on line 1 and drag down to line 2.
    ui.mouse(&[
        ("down", (1, 0), 1),
        ("up", (1, 0), 1),
        ("down", (1, 0), 2),
        ("up", (1, 0), 2),
        ("down", (1, 0), 3),
        ("move", (1, 1), 3),
        ("up", (1, 1), 3),
    ]);
    ui.key("cmd-c");
    assert_eq!(
        ui.clipboard().as_deref(),
        Some("one two three\nfour five\n")
    );
}

// covers: FR-VIEW-9
#[test]
fn current_line_matching_bracket_and_word_occurrences_are_highlighted() {
    let mut ui = Ui::with_file("code.rs", b"alpha(beta, [alpha])\nalpha\n");
    // Caret at offset 0 (inside "alpha"): row 0 has caret, other "alpha" occurrences highlighted.
    assert!(ui.view(|v| v.rows[0].caret.is_some()));
    assert_eq!(
        ui.view(|v| v.rows[0].word_occurrences.clone()),
        vec![13..18]
    );
    assert_eq!(ui.view(|v| v.rows[1].word_occurrences.clone()), vec![0..5]);
    // Move caret to '(' at offset 5: matches ')' at offset 19.
    for _ in 0..5 {
        ui.key("right");
    }
    assert_eq!(ui.view(|v| v.rows[0].brackets.clone()), vec![5..6, 19..20]);
}

// covers: FR-VIEW-10
#[test]
fn view_show_whitespace_shows_marks_without_changing_bytes() {
    let mut ui = Ui::with_file("ws.txt", b"a b\tc\r\nd\n");
    assert_eq!(ui.row(0).1, "a b c");
    ui.burger();
    ui.choose(&["View", "Show Whitespace"]);
    assert!(ui.settings().show_whitespace);
    assert_eq!(ui.row(0).1, "a·b→c\u{240d}\u{240a}");
    assert_eq!(ui.row(1).1, "d\u{240a}");
    assert_eq!(std::fs::read(ui.path()).unwrap(), b"a b\tc\r\nd\n");

    ui.burger();
    ui.choose(&["View", "Show Whitespace"]);
    assert!(!ui.settings().show_whitespace);
    assert_eq!(ui.row(0).1, "a b c");
}

// covers: FR-UI-14
#[test]
fn status_bar_shows_selection_size() {
    let mut ui = Ui::with_file("sel.txt", b"hello\nworld\n");
    assert!(!ui.view(|v| v.status()).contains("char"));
    ui.key("shift-right");
    ui.key("shift-right");
    ui.key("shift-right");
    let s = ui.view(|v| v.status());
    assert!(s.contains("(3 chars)"), "{s}");
    ui.key("shift-down");
    let s = ui.view(|v| v.status());
    assert!(s.contains("2 lines)"), "{s}");
}

// covers: FR-UI-13, FR-OPEN-9
#[test]
fn tab_menu_reordering_middle_click_and_dropped_files() {
    let mut ui = Ui::with_file("a.txt", b"a");
    let dir = ui.path().parent().unwrap().to_path_buf();
    let b = dir.join("b.txt");
    let c = dir.join("c.txt");
    std::fs::write(&b, b"b").unwrap();
    std::fs::write(&c, b"c").unwrap();

    // Dropping files opens them as tabs in this window (FR-OPEN-9).
    let window = ui.window;
    ui.cx.update(|cx| {
        crate::open::open_in(window, vec![b.clone(), c.clone()], cx);
    });
    ui.settle();
    let labels = |ui: &mut Ui| ui.cx.update(|cx| window.read(cx).unwrap().labels(cx));
    assert_eq!(labels(&mut ui), strings(&["a.txt", "b.txt", "c.txt"]));

    // Reorder: move c.txt to index 0 (FR-UI-13).
    let pane_c = ui
        .cx
        .update(|cx| window.read(cx).unwrap().panes().nth(2).unwrap().clone());
    ui.cx
        .update(|cx| window.update(cx, |tabs, _, cx| tabs.move_tab(&pane_c, 0, cx)))
        .unwrap();
    assert_eq!(labels(&mut ui), strings(&["c.txt", "a.txt", "b.txt"]));

    // Tab menu: Copy Path, Close to the Right, Close Others (FR-UI-13).
    ui.cx
        .update(|cx| window.update(cx, |tabs, _, cx| tabs.open_tab_menu(0, cx)))
        .unwrap();
    let items = ui
        .cx
        .update(|cx| window.read(cx).unwrap().tab_menu_items(cx));
    assert_eq!(
        items,
        strings(&["Close", "Close Others", "Close to the Right", "Copy Path"])
    );
    ui.cx
        .update(|cx| {
            window.update(cx, |tabs, window, cx| {
                tabs.choose_tab_menu_item("Copy Path", window, cx)
            })
        })
        .unwrap();
    assert_eq!(
        ui.clipboard().as_deref(),
        Some(c.display().to_string().as_str())
    );

    // Close to the Right of index 1 ("a.txt") closes "b.txt".
    ui.cx
        .update(|cx| {
            window.update(cx, |tabs, window, cx| {
                tabs.open_tab_menu(1, cx);
                tabs.choose_tab_menu_item("Close to the Right", window, cx);
            })
        })
        .unwrap();
    ui.settle();
    assert_eq!(labels(&mut ui), strings(&["c.txt", "a.txt"]));

    // Close Others on index 0 ("c.txt") closes "a.txt".
    ui.cx
        .update(|cx| {
            window.update(cx, |tabs, window, cx| {
                tabs.open_tab_menu(0, cx);
                tabs.choose_tab_menu_item("Close Others", window, cx);
            })
        })
        .unwrap();
    ui.settle();
    assert_eq!(labels(&mut ui), strings(&["c.txt"]));
}

// covers: FR-ENC-8
#[test]
fn convert_line_endings_and_one_byte_encoding_to_utf8_as_one_undo() {
    // Line ending conversion: CRLF -> LF -> Save -> Undo.
    let mut ui = Ui::with_file("crlf.txt", b"one\r\ntwo\r\n");
    ui.burger();
    ui.choose(&["Edit", "Convert", "Convert Line Endings to LF"]);
    ui.settle();
    ui.key("cmd-s");
    assert_eq!(std::fs::read(ui.path()).unwrap(), b"one\ntwo\n");
    ui.key("cmd-z");
    ui.key("cmd-s");
    assert_eq!(std::fs::read(ui.path()).unwrap(), b"one\r\ntwo\r\n");

    // One-byte encoding (Windows-1251) -> UTF-8.
    let mut ui = Ui::with_file("ru.txt", b"\xcf\xf0\xe8\xe2\xe5\xf2\r\n");
    ui.view(|pane| {
        pane.charset = Charset::Windows1251;
        pane.charset_is_chosen = true;
        pane.perform(Action::SetCharset(Charset::Windows1251));
    });
    ui.settle();
    ui.burger();
    ui.choose(&["Edit", "Convert", "Convert Encoding to UTF-8"]);
    ui.settle();
    ui.key("cmd-s");
    assert_eq!(std::fs::read(ui.path()).unwrap(), "Привет\r\n".as_bytes());
    assert_eq!(ui.view(|v| v.charset), Charset::Utf8);
    ui.key("cmd-z");
    assert_eq!(ui.view(|v| v.charset), Charset::Windows1251);
}

// covers: FR-SAVE-8
#[test]
fn follow_tail_tracks_append_growth_and_detects_truncation_and_rotation() {
    let mut ui = Ui::with_file("app.log", b"line 1\nline 2\n");
    let path = ui.path();
    ui.burger();
    ui.choose(&["View", "Follow Tail"]);
    assert!(ui.view(|v| v.is_following()));

    // Append growth: new line appears and view stays at the end.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(f, "line 3").unwrap();
    drop(f);
    ui.view(|v| v.check_disk());
    ui.settle();
    assert_eq!(ui.row(2).1, "line 3");
    assert!(ui.view(|v| v.is_following()));

    // Truncation: reported and reloaded.
    std::fs::write(&path, b"fresh\n").unwrap();
    ui.view(|v| v.check_disk());
    ui.settle();
    assert_eq!(ui.row(0).1, "fresh");
    assert!(
        ui.view(|v| v.note.clone())
            .unwrap_or_default()
            .contains("truncated")
    );

    // Rotation: new file at the same path (different inode) stops following with a note.
    let rotated = path.with_extension("log.new");
    std::fs::write(&rotated, b"rotated\n").unwrap();
    std::fs::rename(&rotated, &path).unwrap();
    ui.view(|v| v.check_disk());
    ui.settle();
    assert!(!ui.view(|v| v.is_following()));
    assert!(
        ui.view(|v| v.note.clone())
            .unwrap_or_default()
            .contains("rotated")
    );
}

// covers: FR-UI-15
#[test]
fn restoring_last_session_opens_tabs_and_skips_missing_files() {
    let mut ui = Ui::with_file("init.txt", b"init");
    let dir = ui.path().parent().unwrap().to_path_buf();
    let a = dir.join("one.txt");
    let b = dir.join("two.txt");
    let gone = dir.join("gone.txt");
    std::fs::write(&a, b"abcdef").unwrap();
    std::fs::write(&b, b"123456").unwrap();

    let saved = crate::last_session::SavedSession {
        active: 2,
        tabs: vec![
            crate::last_session::SavedTab {
                path: a.clone(),
                offset: 2,
            },
            crate::last_session::SavedTab {
                path: gone,
                offset: 0,
            },
            crate::last_session::SavedTab {
                path: b.clone(),
                offset: 4,
            },
        ],
    };
    let window = ui.window;
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mark = done.clone();
    ui.cx.update(|cx| {
        crate::open::focused_handle(window, cx);
        cx.spawn(async move |cx| {
            crate::open::restore_session(saved, cx).await;
            mark.store(true, std::sync::atomic::Ordering::Release);
        })
        .detach();
    });
    while !done.load(std::sync::atomic::Ordering::Acquire) {
        ui.cx.run_until_parked();
        std::thread::yield_now();
    }
    ui.settle();
    let labels = ui.cx.update(|cx| window.read(cx).unwrap().labels(cx));
    assert_eq!(labels, strings(&["init.txt", "one.txt", "two.txt"]));
}

// covers: FR-FIND-5
#[test]
fn find_bar_supports_whole_word_and_multiline_patterns() {
    let mut ui = Ui::with_file("words.txt", b"foobar foo bar\nfoo\nbar\n");
    ui.key("cmd-f");
    ui.type_text("foo");
    assert_eq!(ui.message(), "1/3");
    ui.click_button(WHOLE_WORD);
    assert_eq!(ui.message(), "1/2");
    ui.click_button(WHOLE_WORD);
    ui.click_button(REGEX);
    ui.key("cmd-a");
    ui.type_text(r"foo\nbar");
    assert_eq!(ui.message(), "1/1");
}

// covers: FR-OPEN-4
#[test]
fn missing_file_in_existing_folder_opens_empty_and_creates_on_save() {
    let dir = std::env::temp_dir().join(format!("otworz-new-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("brand_new.txt");
    assert!(!target.exists());

    let mut ui = Ui::open(target.clone().into_os_string());
    assert_eq!(ui.row(0).1, "");
    ui.type_text("created!");
    ui.key("cmd-s");
    assert_eq!(std::fs::read(&target).unwrap(), b"created!");
    let _ = std::fs::remove_dir_all(&dir);
}

// covers: FR-UI-5
#[test]
fn system_theme_follows_os_appearance() {
    let mut ui = Ui::with_file("a.txt", b"hello\n");
    ui.burger();
    ui.choose(&["View", "Theme", "System"]);
    assert_eq!(ui.settings().theme, ThemeName::System);
    ui.cx.update(|cx| {
        crate::theme::set_system_appearance(gpui::WindowAppearance::Light, cx);
    });
    ui.settle();
    assert_eq!(ui.pixel(400., 300.), crate::theme::LIGHT.background);
    ui.cx.update(|cx| {
        crate::theme::set_system_appearance(gpui::WindowAppearance::Dark, cx);
    });
    ui.settle();
    assert_eq!(ui.pixel(400., 300.), DARK.background);
}

// covers: FR-EDIT-3
#[test]
fn multiple_cursors_type_together_and_report_cap() {
    let mut ui = Ui::with_file("multi.txt", b"item 1\nitem 2\nitem 3\nitem 4\n");
    ui.key("alt-cmd-down");
    ui.key("alt-cmd-down");
    assert_eq!(ui.view(|v| v.cursor_count), 3);
    assert!(ui.view(|v| v.status()).contains("3 cursors"));
    ui.type_text("- ");
    assert_eq!(ui.row(0).1, "- item 1");
    assert_eq!(ui.row(1).1, "- item 2");
    assert_eq!(ui.row(2).1, "- item 3");
    assert_eq!(ui.row(3).1, "item 4");
    ui.key("escape");
    assert_eq!(ui.view(|v| v.cursor_count), 1);

    // Select all occurrences stops at configured cap and notifies the user.
    ui.view(|v| {
        v.perform(Action::SetMaxCursors(3));
    });
    ui.settle();
    ui.key("cmd-shift-l");
    assert_eq!(ui.view(|v| v.cursor_count), 3);
    assert!(
        ui.view(|v| v.note.clone())
            .unwrap_or_default()
            .contains("stopped at 3 cursors")
    );
}

// covers: FR-SYN-3
#[test]
fn manual_language_override_switches_highlighting() {
    let mut ui = Ui::with_file("script.txt", b"def hello():\n    return 42\n");
    assert_eq!(ui.view(|v| v.language), None);
    assert!(ui.view(|v| v.rows[0].colors.is_empty()));

    // Open the Language menu, jump to Python by typing 'p', and pick it.
    ui.menu(Place::Language);
    assert_eq!(ui.items()[0], ">Plain Text");
    ui.key("p");
    assert!(ui.items().iter().any(|i| i == ">Python"));
    ui.key("enter");
    assert_eq!(ui.view(|v| v.language), Some(Language::Python));
    assert_eq!(color_of(&mut ui, "def"), color(Class::Keyword));

    // Switch back to Plain Text via the menu.
    ui.menu(Place::Language);
    ui.key("home");
    ui.key("enter");
    assert_eq!(ui.view(|v| v.language), None);
    assert!(ui.view(|v| v.rows[0].colors.is_empty()));
}

// covers: FR-ENC-3
#[test]
fn utf16_bom_decodes_and_round_trips_on_save() {
    // UTF-16 LE with BOM: "Hi 🎉"
    let le_bytes = otworz_editor::Utf16::Le.encode("Hi 🎉\n".as_bytes());
    let mut ui = Ui::with_file("le.txt", &le_bytes);
    assert_eq!(ui.row(0).1, "Hi 🎉");
    assert!(ui.view(|v| v.details_text()).contains("UTF-16 LE"));
    ui.key("cmd-right");
    ui.type_text("!");
    ui.key("cmd-s");
    assert_eq!(
        std::fs::read(ui.path()).unwrap(),
        otworz_editor::Utf16::Le.encode("Hi 🎉!\n".as_bytes())
    );

    // UTF-16 BE with BOM: "Привет"
    let be_bytes = otworz_editor::Utf16::Be.encode("Привет\n".as_bytes());
    let mut ui = Ui::with_file("be.txt", &be_bytes);
    assert_eq!(ui.row(0).1, "Привет");
    assert!(ui.view(|v| v.details_text()).contains("UTF-16 BE"));
    ui.type_text("> ");
    ui.key("cmd-s");
    assert_eq!(
        std::fs::read(ui.path()).unwrap(),
        otworz_editor::Utf16::Be.encode("> Привет\n".as_bytes())
    );
}

// covers: FR-UI-4
#[test]
fn platform_key_bindings_follow_os_conventions() {
    let mut ui = Ui::with_file("keys.txt", b"foo foobar foo\n");
    // Platform Replace shortcut opens the replace bar.
    ui.key(if cfg!(target_os = "macos") {
        "cmd-alt-f"
    } else {
        "ctrl-h"
    });
    assert!(ui.view(|v| v.bar.as_ref().is_some_and(|b| b.replace.is_some())));
    ui.type_text("foo");
    assert_eq!(ui.message(), "1/3");
    // Whole-word toggle shortcut (⌥⌘W on macOS, Alt+W elsewhere).
    ui.key(if cfg!(target_os = "macos") {
        "cmd-alt-w"
    } else {
        "alt-w"
    });
    assert_eq!(ui.message(), "1/2");
    ui.key("escape");

    // macOS Emacs-style Ctrl+E / Ctrl+A line end / start navigation.
    #[cfg(target_os = "macos")]
    {
        ui.key("ctrl-e");
        assert_eq!(ui.view(|v| v.caret_offset()), 14);
        ui.key("ctrl-a");
        assert_eq!(ui.view(|v| v.caret_offset()), 0);
    }
}

// covers: NFR-A11Y-1
#[test]
fn controls_expose_accesskit_roles_and_labels() {
    let mut ui = Ui::with_file("a11y.txt", b"hello world\n");
    ui.key("cmd-f");
    ui.type_text("hello");
    ui.frame("");
    let window: AnyWindowHandle = ui.window.into();
    let (enabled, tree) = ui
        .cx
        .update_window(window, |_, window, _| {
            (window.is_a11y_enabled(), window.debug_a11y_tree_json())
        })
        .unwrap();
    assert!(enabled, "AccessKit must be enabled on the window");
    if let Some(json) = tree {
        assert!(json.contains("Menu"), "missing Menu button: {json}");
        assert!(json.contains("Status bar"), "missing Status bar: {json}");
        assert!(
            json.contains("Find and replace"),
            "missing Find toolbar: {json}"
        );
        assert!(json.contains("a11y.txt"), "missing editor label: {json}");
    }
}

#[test]
fn external_change_is_classified_without_silent_reload() {
    let mut ui = Ui::with_file("watch.txt", b"hello\n");
    let path = ui.path();

    // File grows on disk: status classifies as grew and does not silently reload.
    std::fs::write(&path, b"hello world\n").unwrap();
    ui.view(|v| v.check_disk());
    ui.settle();
    assert_eq!(ui.row(0).1, "hello");
    assert!(ui.view(|v| v.status()).contains("grew"));

    // File shrinks on disk.
    std::fs::write(&path, b"hi\n").unwrap();
    ui.view(|v| v.check_disk());
    ui.settle();
    assert!(ui.view(|v| v.status()).contains("shrank"));

    // File deleted on disk.
    std::fs::remove_file(&path).unwrap();
    ui.view(|v| v.check_disk());
    ui.settle();
    assert!(ui.view(|v| v.status()).contains("deleted on disk"));
}

#[test]
fn recovered_edits_can_be_copied_when_file_changed_after_crash() {
    let mut ui = Ui::with_file("recover_changed.txt", b"original\n");
    ui.type_text("MY_EDIT ");
    let path = ui.path();
    ui.view(|v| v.session.take().unwrap().crash());
    std::fs::write(&path, b"external change\n").unwrap();

    let mut again = Ui::open(path.clone().into_os_string());
    assert_eq!(again.row(0).1, "external change");
    assert!(again.view(|v| v.question.is_some()));
    // Move to "Copy recovered edits" and confirm.
    again.key("right");
    again.key("enter");
    assert_eq!(
        again.clipboard().as_deref(),
        Some("MY_EDIT "),
        "recovered edits should be copied to clipboard"
    );
    drop(again);
    let found = leftover_journals();
    let wanted = otworz_editor::journal::Name::File(path);
    if let Some(kept) = found.into_iter().find(|f| f.name == wanted) {
        on_io_thread(|io| kept.leftover.remove(io)).unwrap();
    }
    drop(ui);
}

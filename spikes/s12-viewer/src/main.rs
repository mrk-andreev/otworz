//! Spike S12: open a file of any size and show it. Throw-away code.
//!
//!     s12-viewer FILE            open a window
//!     s12-viewer --measure FILE  print timings as JSON after the first viewport, then quit
//!     --stay SECS                with --measure: wait, then also print line-count progress and memory
//!     --goto PCT                 open at PCT % of the file
//!
//! Keys: ↑ ↓ ← →, PgUp PgDn Space, Home End, Cmd/Ctrl+↑ ↓, 0–9 jump to 0–90 %, Cmd/Ctrl+Q quit.
//! Mouse: wheel or trackpad, click or drag the scrollbar.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::Instant;

use futures::StreamExt;
use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    Pixels, ScrollEvent, SharedString, TitlebarOptions, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;
use s12_viewer::reader::{self, LineIndex, Msg, Request, Viewport};
use s12_viewer::rows::MAX_ROW;

struct Counting;
static HEAP: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        HEAP.fetch_add(l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HEAP.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        HEAP.fetch_add(n, Relaxed);
        HEAP.fetch_sub(l.size(), Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

const LINE_H: f32 = 18.;
/// Approximate advance of the 13 px monospace font; only used for scroll steps.
const CHAR_W: f32 = 8.;
const STATUS_H: f32 = 22.;
const BAR_W: f32 = 12.;
const THUMB_H: f32 = 28.;

#[cfg(target_os = "macos")]
const FONT: &str = "Menlo";
#[cfg(target_os = "windows")]
const FONT: &str = "Consolas";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const FONT: &str = "DejaVu Sans Mono";

#[derive(Clone, Copy)]
struct Opts {
    measure: bool,
    stay: u64,
    goto: u64,
}

struct ShownRow {
    gutter: SharedString,
    text: SharedString,
}

struct Viewer {
    name: String,
    t0: Instant,
    measure: bool,
    /// --stay SECS: in measure mode, keep running this long after the first viewport.
    stay: u64,
    /// --goto PCT: open at this percentage of the file.
    goto: u64,
    focus: FocusHandle,
    requests: mpsc::Sender<Request>,

    len: Option<u64>,
    open_us: u64,
    index: Option<Arc<LineIndex>>,
    error: Option<String>,

    view: Option<Viewport>,
    shown: Vec<ShownRow>,
    /// Newest request sent; replies to older ones are dropped.
    generation: u64,
    in_flight: bool,
    /// Rows scrolled while a request was in flight, relative to `base`.
    pending: i64,
    base: u64,
    visible: usize,
    wheel_px: f32,
    /// Horizontal scroll, for rows wider than the window.
    left_px: f32,
    dragging: bool,

    first_viewport_ms: Option<f64>,
    reported: bool,
}

impl Viewer {
    fn new(path: PathBuf, opts: Opts, t0: Instant, visible: usize, cx: &mut Context<Self>) -> Self {
        let (req_tx, req_rx) = mpsc::channel();
        let (msg_tx, mut msg_rx) = futures::channel::mpsc::unbounded();
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        reader::spawn(path, req_rx, move |m| {
            let _ = msg_tx.unbounded_send(m);
        });
        cx.spawn(async move |this, cx| {
            while let Some(msg) = msg_rx.next().await {
                if this.update(cx, |v, cx| v.on_msg(msg, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            name,
            t0,
            measure: opts.measure,
            stay: opts.stay,
            goto: opts.goto,
            focus: cx.focus_handle(),
            requests: req_tx,
            len: None,
            open_us: 0,
            index: None,
            error: None,
            view: None,
            shown: Vec::new(),
            generation: 0,
            in_flight: false,
            pending: 0,
            base: 0,
            visible,
            wheel_px: 0.,
            left_px: 0.,
            dragging: false,
            first_viewport_ms: None,
            reported: false,
        }
    }

    fn send(&mut self, anchor: u64, delta: i64) {
        if self.len.is_none() {
            return;
        }
        self.generation += 1;
        let req = Request {
            generation: self.generation,
            anchor,
            delta,
            visible: self.visible,
        };
        self.in_flight = self.requests.send(req).is_ok();
    }

    fn scroll(&mut self, rows: i64) {
        self.pending += rows;
        if !self.in_flight && self.pending != 0 {
            let d = std::mem::take(&mut self.pending);
            self.send(self.base, d);
        }
    }

    fn scroll_x(&mut self, dx: f32) {
        // Rows hold at most 2 * MAX_ROW bytes, which bounds their width.
        let max = 2. * MAX_ROW as f32 * CHAR_W;
        self.left_px = (self.left_px + dx).clamp(0., max);
    }

    fn jump(&mut self, offset: u64) {
        self.pending = 0;
        self.send(offset, 0);
    }

    fn end(&mut self) {
        self.pending = 0;
        let len = self.len.unwrap_or(0);
        self.send(len, -(self.visible as i64 - 1));
    }

    fn refresh(&mut self) {
        if !self.in_flight {
            self.send(self.base, 0);
        }
    }

    fn on_msg(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Opened {
                len,
                open_us,
                index,
            } => {
                self.len = Some(len);
                self.open_us = open_us;
                self.index = Some(index);
                self.jump(len / 100 * self.goto.min(100));
            }
            Msg::Failed(e) => {
                self.error = Some(e);
                self.in_flight = false;
                if self.measure {
                    eprintln!("{{\"error\":{:?}}}", self.error);
                    cx.quit();
                }
            }
            Msg::Viewport(v) => {
                if v.generation != self.generation {
                    return; // a newer request is in flight
                }
                self.in_flight = false;
                self.base = v.start;
                self.shown = v
                    .rows
                    .iter()
                    .map(|r| ShownRow {
                        gutter: match r.line {
                            Some(n) if v.lines_exact => group(n).into(),
                            Some(n) => format!("≈{}", group(n)).into(),
                            None => "⋯".into(),
                        },
                        text: r.text.clone().into(),
                    })
                    .collect();
                let resized = v.visible != self.visible;
                self.view = Some(v);
                if self.first_viewport_ms.is_none() {
                    self.first_viewport_ms = Some(self.t0.elapsed().as_secs_f64() * 1e3);
                }
                if resized {
                    self.refresh();
                } else {
                    self.scroll(0);
                }
            }
            Msg::Progress => {
                // Replace estimated line numbers once the count has passed them.
                if let (Some(v), Some(i)) = (&self.view, &self.index)
                    && !v.lines_exact
                    && (i.done.load(Relaxed) || i.scanned.load(Relaxed) >= v.start)
                {
                    self.refresh();
                }
            }
        }
        cx.notify();
    }

    fn jump_to_y(&mut self, y: Pixels, window: &Window) {
        let track = window.viewport_size().height - px(STATUS_H);
        let frac = ((y - px(THUMB_H / 2.)) / (track - px(THUMB_H))).clamp(0., 1.) as f64;
        if frac >= 1. {
            self.end();
        } else {
            self.jump((frac * self.len.unwrap_or(0) as f64) as u64);
        }
    }

    fn key(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let cmd = m.platform || m.control;
        let page = self.visible.saturating_sub(1).max(1) as i64;
        match ev.keystroke.key.as_str() {
            "q" | "w" if cmd => cx.quit(),
            "down" if cmd => self.end(),
            "up" if cmd => self.jump(0),
            "down" => self.scroll(1),
            "up" => self.scroll(-1),
            "pagedown" | "space" => self.scroll(page),
            "pageup" => self.scroll(-page),
            "left" => self.scroll_x(-8. * CHAR_W),
            "right" => self.scroll_x(8. * CHAR_W),
            "home" => {
                self.left_px = 0.;
                self.jump(0);
            }
            "end" => self.end(),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => {
                let tenth = u64::from(k.as_bytes()[0] - b'0');
                self.jump(self.len.unwrap_or(0) / 10 * tenth);
            }
            _ => return,
        }
        cx.notify();
    }

    fn wheel(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = ev.delta.pixel_delta(px(LINE_H));
        if delta.x != px(0.) {
            self.scroll_x(-f32::from(delta.x));
            cx.notify();
        }
        self.wheel_px += f32::from(delta.y);
        let rows = (self.wheel_px / LINE_H).trunc();
        if rows != 0. {
            self.wheel_px -= rows * LINE_H;
            self.scroll(-(rows as i64)); // positive delta scrolls towards the start
            cx.notify();
        }
    }

    fn status(&self) -> String {
        if let Some(e) = &self.error {
            return format!(" {} · error: {e}", self.name);
        }
        let Some(len) = self.len else {
            return format!(" {} · opening…", self.name);
        };
        let mut s = format!(" {} · {}", self.name, bytes(len));
        if let Some(i) = &self.index {
            let (lines, exact) = i.line_count();
            if exact {
                s += &format!(" · {} lines", group(lines));
            } else {
                let scanned = i.scanned.load(Relaxed);
                let secs = i.scan_ns.load(Relaxed) as f64 / 1e9;
                let rate = if secs > 0. {
                    format!(", {}/s", bytes((scanned as f64 / secs) as u64))
                } else {
                    String::new()
                };
                let est = if lines > 0 {
                    format!("≈{} lines", group(lines))
                } else {
                    "lines: ?".into()
                };
                s += &format!(
                    " · {est} (counting {:.0}%{rate})",
                    100. * scanned as f64 / len.max(1) as f64
                );
            }
        }
        if let Some(v) = &self.view {
            s += &format!(" · {:.1}%", 100. * v.start as f64 / len.max(1) as f64);
            let lookups = (v.cache_hits + v.cache_misses).max(1);
            s += &format!(
                " · read {} µs · cache {:.0}% hit, {} · index {} · heap {}",
                v.read_us,
                100. * v.cache_hits as f64 / lookups as f64,
                bytes(v.cache_resident as u64),
                bytes(self.index.as_ref().map_or(0, |i| i.memory_bytes()) as u64),
                bytes(HEAP.load(Relaxed) as u64),
            );
        }
        s
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text_h = window.viewport_size().height - px(STATUS_H);
        let visible = ((text_h / px(LINE_H)).floor() as usize).max(1);
        if visible != self.visible {
            self.visible = visible;
            self.refresh();
        }
        if let (Some(ms), false) = (self.first_viewport_ms, self.reported) {
            self.reported = true;
            let (t0, open_us, measure, stay) = (self.t0, self.open_us, self.measure, self.stay);
            let index = self.index.clone();
            let (read_us, len) = (
                self.view.as_ref().map_or(0, |v| v.read_us),
                self.len.unwrap_or(0),
            );
            window.on_next_frame(move |_, cx| {
                eprintln!(
                    "{{\"file_bytes\":{len},\"open_us\":{open_us},\"first_read_us\":{read_us},\"viewport_received_ms\":{ms:.1},\"viewport_presented_ms\":{:.1},\"heap_bytes\":{}}}",
                    t0.elapsed().as_secs_f64() * 1e3,
                    HEAP.load(Relaxed)
                );
                if measure {
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(std::time::Duration::from_secs(stay)).await;
                        if let Some(i) = index.filter(|_| stay > 0) {
                            let (lines, exact) = i.line_count();
                            eprintln!(
                                "{{\"after_s\":{stay},\"scanned_bytes\":{},\"scan_s\":{:.2},\"lines\":{lines},\"lines_exact\":{exact},\"index_bytes\":{},\"heap_bytes\":{}}}",
                                i.scanned.load(Relaxed),
                                i.scan_ns.load(Relaxed) as f64 / 1e9,
                                i.memory_bytes(),
                                HEAP.load(Relaxed)
                            );
                        }
                        cx.update(|cx| cx.quit());
                    })
                    .detach();
                }
            });
        }

        let digits = self
            .index
            .as_ref()
            .map_or(1, |i| group(i.line_count().0.max(1)).len() + 1);
        let gutter_w = px(8. * digits as f32 + 16.);
        let thumb_y = match (&self.view, self.len) {
            (Some(v), Some(len)) if len > 0 => {
                (v.start as f32 / len as f32) * f32::from(text_h - px(THUMB_H)).max(0.)
            }
            _ => 0.,
        };

        let rows = self.shown.iter().map(|r| {
            div()
                .h(px(LINE_H))
                .flex()
                .flex_row()
                .whitespace_nowrap()
                .child(
                    div()
                        .w(gutter_w)
                        .flex_none()
                        .flex()
                        .justify_end()
                        .pr_3()
                        .text_color(rgb(0x6e7681))
                        .child(r.gutter.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .child(div().ml(px(-self.left_px)).child(r.text.clone())),
                )
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1e1e1e))
            .text_color(rgb(0xd4d4d4))
            .font_family(FONT)
            .text_size(px(13.))
            .line_height(px(LINE_H))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_scroll(cx.listener(Self::wheel))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.dragging {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.jump_to_y(ev.position.y, window);
                        cx.notify();
                    } else {
                        this.dragging = false;
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .children(rows),
                    )
                    .child(
                        div()
                            .w(px(BAR_W))
                            .h_full()
                            .relative()
                            .bg(rgb(0x252526))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                    this.dragging = true;
                                    this.jump_to_y(ev.position.y, window);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top(px(thumb_y))
                                    .left_0()
                                    .w_full()
                                    .h(px(THUMB_H))
                                    .bg(rgb(0x5a5d5e)),
                            ),
                    ),
            )
            .child(
                div()
                    .h(px(STATUS_H))
                    .flex_none()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .bg(rgb(0x007acc))
                    .text_color(rgb(0xffffff))
                    .text_size(px(12.))
                    .child(self.status()),
            )
    }
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000. && u < UNITS.len() - 1 {
        v /= 1000.;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn main() {
    let t0 = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
    };
    let opts = Opts {
        measure: args.iter().any(|a| a == "--measure"),
        stay: value("--stay").unwrap_or(0),
        goto: value("--goto").unwrap_or(0),
    };
    let mut rest = args.iter().enumerate().filter(|(i, a)| {
        !a.starts_with("--")
            && !matches!(
                args.get(i.wrapping_sub(1)).map(String::as_str),
                Some("--stay" | "--goto")
            )
    });
    let Some(path) = rest.next().map(|(_, a)| PathBuf::from(a)) else {
        eprintln!("usage: s12-viewer [--measure [--stay SECS]] [--goto PCT] FILE");
        std::process::exit(2);
    };
    let title: SharedString = path.display().to_string().into();
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(title),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let text_h = window.viewport_size().height - px(STATUS_H);
                let visible = ((text_h / px(LINE_H)).floor() as usize).max(1);
                let view = cx.new(|cx| Viewer::new(path, opts, t0, visible, cx));
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
                view
            },
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}

/// Renders the real view off-screen (no window on the desktop) and drives it with keys.
/// Screenshots go to `target/shots/`.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use gpui::{AnyWindowHandle, HeadlessAppContext, Keystroke, WindowHandle};
    use std::time::Duration;

    struct Ui {
        cx: HeadlessAppContext,
        window: WindowHandle<Viewer>,
    }

    impl Ui {
        fn open(path: PathBuf) -> Self {
            let mut cx = HeadlessAppContext::with_platform(
                Arc::new(gpui_platform_apple::AppleTextSystem::new()),
                Arc::new(()),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking(); // the reader is a real thread
            let opts = Opts {
                measure: false,
                stay: 0,
                goto: 0,
            };
            let window = cx
                .open_window(size(px(1200.), px(800.)), |window, cx| {
                    let view = cx.new(|cx| Viewer::new(path, opts, Instant::now(), 43, cx));
                    let focus = view.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    view
                })
                .unwrap();
            let mut ui = Self { cx, window };
            ui.settle();
            ui
        }

        fn read<R>(&mut self, f: impl FnOnce(&Viewer) -> R) -> R {
            let w = self.window;
            self.cx.update(|cx| f(w.read(cx).unwrap()))
        }

        /// Waits until the line count is done and no request is outstanding.
        fn settle(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                self.cx.run_until_parked();
                let idle = self.read(|v| {
                    v.error.is_some()
                        || (v.view.as_ref().is_some_and(|w| w.lines_exact)
                            && !v.in_flight
                            && v.pending == 0
                            && v.index.as_ref().is_some_and(|i| i.done.load(Relaxed)))
                });
                if idle {
                    return;
                }
                assert!(Instant::now() < deadline, "viewer did not settle");
                std::thread::yield_now();
            }
        }

        fn key(&mut self, key: &'static str) {
            let w: AnyWindowHandle = self.window.into();
            let k = Keystroke::parse(key).unwrap();
            self.cx
                .update_window(w, |_, window, cx| window.dispatch_keystroke(k, cx))
                .unwrap();
            self.settle();
        }

        fn first(&mut self) -> String {
            self.read(|v| format!("{}|{}", v.shown[0].gutter, v.shown[0].text))
        }

        fn last(&mut self) -> String {
            self.read(|v| {
                v.shown
                    .last()
                    .map(|r| format!("{}|{}", r.gutter, r.text))
                    .unwrap()
            })
        }

        fn shot(&mut self, name: &str) {
            let w: AnyWindowHandle = self.window.into();
            self.cx
                .update_window(w, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/shots");
            std::fs::create_dir_all(&dir).unwrap();
            self.cx
                .capture_screenshot(w)
                .unwrap()
                .save(dir.join(name))
                .unwrap();
        }
    }

    fn file(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-files");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn keys_move_through_a_file() {
        let text: String = (1..=200_000)
            .map(|i| format!("row {i} of the file\n"))
            .collect();
        let mut ui = Ui::open(file("rows.txt", text.as_bytes()));
        assert_eq!(ui.first(), "1|row 1 of the file");
        ui.shot("start.png");
        ui.key("down");
        assert_eq!(ui.first(), "2|row 2 of the file");
        ui.key("pagedown");
        let page = ui.read(|v| v.visible) as u64 - 1;
        assert_eq!(ui.first(), format!("{0}|row {0} of the file", 2 + page));
        ui.key("pageup");
        ui.key("up");
        assert_eq!(ui.first(), "1|row 1 of the file");
        ui.key("up"); // already at the top
        assert_eq!(ui.first(), "1|row 1 of the file");
        ui.key("end");
        assert_eq!(ui.last(), "200,001|"); // the empty line after the final newline
        let at_end = ui.first();
        ui.shot("end.png");
        ui.key("pagedown"); // cannot scroll past the end
        assert_eq!(ui.first(), at_end);
        ui.key("5");
        let mid = ui.first();
        assert!(mid.contains("|row 10"), "{mid}");
        ui.key("home");
        assert_eq!(ui.first(), "1|row 1 of the file");
    }

    #[test]
    fn odd_bytes_are_shown_not_hidden() {
        let mut b = b"plain\nwindows line\r\n\ttab\tstops\ninvalid: \xff\xfe end\nnul: \x00 esc: \x1b[31m\n".to_vec();
        b.extend("unicode: привет, 世界, émoji 🎉\n".as_bytes());
        b.extend(b"long: ");
        b.extend(b"0123456789".repeat(250));
        b.extend(b"\nafter the long line\nno newline at the end");
        let mut ui = Ui::open(file("odd.txt", &b));
        ui.shot("odd.png");
        for _ in 0..40 {
            ui.key("right");
        }
        ui.shot("odd-right.png");
        assert_eq!(ui.last(), "9|no newline at the end");
    }

    /// Key press to drawn page, off-screen (CPU only, no GPU present). Run alone:
    /// cargo test --release --bin s12-viewer -- --ignored --nocapture
    #[test]
    #[ignore]
    fn draw_cost() {
        let text: String = (0..500_000)
            .map(|i| format!("2026-01-01T00:00:{:02}.{:03}Z INFO  [worker-{}] request {i} served in {} ms, status=200 path=/api/v1/items/{}\n", i % 60, i % 1000, i % 8, i % 977, i * 7919 % 100_003))
            .collect();
        let path = file("draw.log", text.as_bytes());
        drop(text);
        let before = HEAP.load(Relaxed);
        let mut ui = Ui::open(path);
        let mut ms = Vec::new();
        for _ in 0..600 {
            // Test mode redraws a dirty window as soon as the new rows arrive, so this
            // covers request, file read, shaping 44 new rows, layout and paint.
            let t = Instant::now();
            ui.key("pagedown");
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        ms.sort_by(f64::total_cmp);
        eprintln!(
            "page down, key to drawn: p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms; heap +{:.1} MB",
            ms[300],
            ms[593],
            ms[599],
            (HEAP.load(Relaxed) - before) as f64 / 1e6
        );
    }

    #[test]
    fn empty_and_missing_files() {
        let mut ui = Ui::open(file("empty.txt", b""));
        assert_eq!(ui.first(), "1|");
        let mut ui = Ui::open(PathBuf::from("/nonexistent/otworz"));
        assert!(ui.read(|v| v.status()).contains("error"));
        ui.shot("error.png");
    }
}

//! Frame time while scrolling (NFR-PERF-5) and input to frame while typing (NFR-PERF-4),
//! docs/benchmarks.md §4.3 and §4.4, through the off-screen window of the UI tests.
//!
//! A benchmark, not a test: it measures wall-clock time, so it is ignored and runs only
//! through `cargo xtask bench frames`, in a release build. It prints one line,
//! `frames_report {...}`, which xtask puts into the report.
//!
//! What a frame costs here is the CPU time of the UI thread from the input event to the
//! drawn scene: input handling, layout, text shaping and paint (`Window::draw`). Encoding
//! the scene for the GPU and presenting it are left out: the off-screen window has no
//! swap chain.
//!
//! Sizes can be changed: `OTWORZ_BENCH_SCROLL_FRAMES`, `OTWORZ_BENCH_LONG_LINE` (bytes)
//! and `OTWORZ_BENCH_TYPED`.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, Keystroke, PlatformInput, ScrollDelta, ScrollEvent, point, px};

use super::Ui;

/// The refresh interval at 120 Hz: frames longer than this are counted.
const BUDGET: Duration = Duration::from_micros(8_333);

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// About 10 MB of Python whose lines all differ, so that shaping caches do not make
/// it look cheaper than real code.
fn python(size: usize) -> Vec<u8> {
    let mut text = String::with_capacity(size + 200);
    let mut i = 0;
    while text.len() < size {
        let _ = write!(
            text,
            "class Handler{i}(Base):\n    \"\"\"Handles request {i}.\"\"\"\n\n    \
             def run(self, value_{i}: int = {i}) -> str:\n        \
             # converts the value, see issue #{i}\n        \
             return f\"{{value_{i}}} ok\" if value_{i} > 0x{i:x} else 'no'\n\n"
        );
        i += 1;
    }
    text.into_bytes()
}

/// One line of `size` bytes. It repeats a block of a prime length, so rows, which
/// start at multiples of 512 bytes, differ for tens of thousands of rows.
fn long_line(size: usize) -> Vec<u8> {
    const BLOCK: usize = 65_521;
    let mut block = String::with_capacity(BLOCK + 16);
    let mut i = 0_u32;
    while block.len() < BLOCK {
        let _ = write!(block, "{i:x}:{} ", i.wrapping_mul(2_654_435_761) % 10_007);
        i += 1;
    }
    block.truncate(BLOCK);
    block
        .as_bytes()
        .iter()
        .copied()
        .cycle()
        .take(size)
        .collect()
}

/// Lines of a log, `lines` of them.
fn log(lines: usize) -> Vec<u8> {
    let mut text = String::with_capacity(lines * 80);
    for i in 0..lines {
        let _ = writeln!(
            text,
            "2026-12-18T10:{:02}:{:02}.{:03}Z INFO request {i} done in {} ms",
            i / 60_000 % 60,
            i / 1000 % 60,
            i % 1000,
            i % 997
        );
    }
    text.into_bytes()
}

impl Ui {
    /// One frame: the event, then the scene drawn. Returns how long that took.
    fn timed_frame(&mut self, event: Option<PlatformInput>) -> Duration {
        let window: AnyWindowHandle = self.window.into();
        self.cx
            .update_window(window, |_, window, cx| {
                let start = Instant::now();
                if let Some(event) = event {
                    window.dispatch_event(event, cx);
                }
                window.draw(cx).clear(cx);
                start.elapsed()
            })
            .unwrap()
    }

    /// Scrolls by `delta(frame)` pixels, sideways and down, `frames` times. After each
    /// frame the rows that were asked for arrive, and the frame that shows them is timed
    /// as well. Also returns how far sideways it went.
    fn scrolling(
        &mut self,
        frames: usize,
        delta: impl Fn(usize) -> (f32, f32),
    ) -> (Vec<Duration>, f32) {
        let mut furthest = 0_f32;
        self.timed_frame(None); // where the events land
        let mut times = Vec::with_capacity(2 * frames);
        for frame in 0..frames {
            let (x, y) = delta(frame);
            let event = PlatformInput::Scroll(ScrollEvent {
                position: point(px(300.), px(200.)),
                delta: ScrollDelta::Pixels(point(px(-x), px(-y))),
                ..Default::default()
            });
            times.push(self.timed_frame(Some(event)));
            self.settle();
            times.push(self.timed_frame(None));
            furthest = furthest.max(self.view(|v| v.left));
        }
        (times, furthest)
    }
}

/// Order statistics of frame times, as in the engine benchmarks.
fn stats(name: &str, mut times: Vec<Duration>) -> String {
    times.sort_unstable();
    let at = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let over = times.iter().filter(|t| **t > BUDGET).count();
    format!(
        "\"{name}\": {{\"median\": {:.6}, \"p95\": {:.6}, \"p99\": {:.6}, \"p999\": {:.6}, \
         \"min\": {:.6}, \"max\": {:.6}, \"over_8_3_ms\": {over}, \"samples\": {}}}",
        ms(at(0.5)),
        ms(at(0.95)),
        ms(at(0.99)),
        ms(at(0.999)),
        ms(times[0]),
        ms(times[times.len() - 1]),
        times.len()
    )
}

// covers: NFR-PERF-5
fn scrolling_python(frames: usize) -> String {
    let mut ui = Ui::with_file("frames.py", &python(10_000_000));
    // Three rows a frame, as a quick swipe on a touchpad.
    let (times, _) = ui.scrolling(frames, |_| (0., 3. * super::LINE_HEIGHT));
    assert!(
        ui.view(|v| v.first_row()) != "class Handler0(Base):",
        "it scrolled"
    );
    stats("scroll_python_10mb_frame_ms", times)
}

/// A line of `size` bytes, wrapped as it is by default (ADR-0033): every screen wraps
/// the text around it.
// covers: NFR-PERF-5, FR-VIEW-6
fn scrolling_one_wrapped_line(frames: usize, size: usize) -> String {
    let mut ui = Ui::with_file("line.txt", &long_line(size));
    let first = ui.view(|v| v.first_row());
    let (times, _) = ui.scrolling(frames, |_| (0., 3. * super::LINE_HEIGHT));
    assert!(
        ui.view(|v| v.first_row()) != first || frames == 0,
        "it scrolled down"
    );
    assert_eq!(ui.view(|v| v.left), 0., "rows fit");
    stats("scroll_long_line_wrapped_frame_ms", times)
}

/// Without soft wrap, a line of `size` bytes is shown in rows of at most about 1 KiB
/// (`MAX_ROW_LEN`), so it is scrolled down through those rows, and sideways back and
/// forth within them.
// covers: NFR-PERF-5
fn scrolling_one_long_line(frames: usize, size: usize) -> String {
    let mut ui = Ui::with_file("line.txt", &long_line(size));
    ui.soft_wrap(false);
    let first = ui.view(|v| v.first_row());
    // Right for 20 frames, then left for 20.
    let sideways = |frame: usize| {
        if (frame / 20).is_multiple_of(2) {
            1.
        } else {
            -1.
        }
    };
    let (times, furthest) = ui.scrolling(frames, |frame| {
        (
            sideways(frame) * 8. * super::CHAR_WIDTH,
            3. * super::LINE_HEIGHT,
        )
    });
    assert!(
        ui.view(|v| v.first_row()) != first || frames == 0,
        "it scrolled down"
    );
    assert!(furthest > 0. || frames < 20, "it scrolled sideways");
    stats("scroll_long_line_frame_ms", times)
}

/// From each key to the first drawn frame that shows its character, in the middle of
/// a log of about 100 MB. The edit goes to the reader thread and back (FR-UI-7), so
/// that is in the time.
// covers: NFR-PERF-4
fn typing(characters: usize) -> String {
    let lines = 1_300_000;
    let mut ui = Ui::with_file_at("typing.log", &log(lines), &format!(":{}", lines / 2));
    let window: AnyWindowHandle = ui.window.into();
    ui.timed_frame(None);
    let mut typed = String::new();
    let mut times = Vec::with_capacity(characters);
    for i in 0..characters {
        let c = char::from(b'a' + (i % 26) as u8);
        typed.push(c);
        let key = Keystroke {
            key: c.to_string(),
            key_char: Some(c.to_string()),
            ..Keystroke::default()
        };
        let start = Instant::now();
        ui.cx
            .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
            .unwrap();
        loop {
            ui.cx.run_until_parked();
            // Typed text wraps onto more rows as it grows, and they join without a gap.
            let shown = ui.view(|v| {
                let text: String = v.rows.iter().map(|r| r.text.as_str()).collect();
                text.contains(typed.as_str())
            });
            if shown {
                ui.timed_frame(None);
                times.push(start.elapsed());
                break;
            }
            ui.timed_frame(None); // the frames the app draws while it waits
            std::thread::yield_now();
        }
    }
    stats("typing_input_to_frame_ms", times)
}

#[test]
#[ignore = "a benchmark: run it with `cargo xtask bench frames`"]
fn frame_times() {
    let frames = setting("OTWORZ_BENCH_SCROLL_FRAMES", 1000);
    let long_line = setting("OTWORZ_BENCH_LONG_LINE", 1 << 30);
    let typed = setting("OTWORZ_BENCH_TYPED", 200);
    let metrics = [
        scrolling_python(frames),
        scrolling_one_wrapped_line(frames, long_line),
        scrolling_one_long_line(frames, long_line),
        typing(typed),
    ];
    let profile = if cfg!(debug_assertions) {
        "test (debug, not a result)"
    } else {
        "test --release"
    };
    println!(
        "frames_report {{\"measured\": \"UI thread CPU per frame: input handling, layout, \
         shaping and paint (Window::draw), off-screen, without GPU encoding or present; \
         typing: key to the first drawn frame with the character\", \"dataset\": \
         \"Python 10 MB; one line of {long_line} bytes, wrapped and not; log of 1.3 M lines, \
         typing in its middle; soft wrap on unless named\", \"size\": null, \"cache\": \"warm\", \"profile\": \"{profile}\", \
         \"metrics\": {{{}}}}}",
        metrics.join(", ")
    );
}

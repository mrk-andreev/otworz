//! Spike S1: measures GPUI startup, frame time, heap and footprint for a text-heavy
//! window (1M monospace lines plus a status bar). Throw-away code.
//!
//! `s1-gpui --measure` prints one JSON line and exits. Without flags the window
//! stays open for manual inspection. Set OTWORZ_SPAWN_UNIX_NS to the spawn time
//! (Unix epoch, ns) to get spawn-relative timings.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    App, Bounds, Context, ScrollStrategy, UniformListScrollHandle, Window, WindowBounds,
    WindowOptions, canvas, div, prelude::*, px, rgb, size, uniform_list,
};
use gpui_platform::application;

// ---------- counting allocator: application-managed heap ----------

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(now, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        CURRENT.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            if new >= l.size() {
                let now = CURRENT.fetch_add(new - l.size(), Relaxed) + new - l.size();
                PEAK.fetch_max(now, Relaxed);
            } else {
                CURRENT.fetch_sub(l.size() - new, Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

// ---------- process footprint ----------

#[cfg(target_os = "macos")]
fn phys_footprint() -> u64 {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            (&raw mut info).cast::<libc::rusage_info_t>(),
        )
    };
    if rc == 0 { info.ri_phys_footprint } else { 0 }
}

#[cfg(not(target_os = "macos"))]
fn phys_footprint() -> u64 {
    0
}

// ---------- timing ----------

fn unix_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Milliseconds since the harness spawned the process, if it told us when.
fn since_spawn_ms() -> Option<f64> {
    let spawn: u128 = std::env::var("OTWORZ_SPAWN_UNIX_NS").ok()?.parse().ok()?;
    Some((unix_ns().saturating_sub(spawn)) as f64 / 1e6)
}

/// Milliseconds since start at which the last frame began; read by the watchdog.
static LAST_FRAME_MS: AtomicU64 = AtomicU64::new(0);
static FRAMES_SEEN: AtomicUsize = AtomicUsize::new(0);

/// GPUI stops producing frames for occluded or hidden windows. Instead of hanging,
/// report a stall so the harness can count it.
fn start_watchdog(t0: Instant) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(250));
        let now = t0.elapsed().as_millis() as u64;
        if now.saturating_sub(LAST_FRAME_MS.load(Relaxed)) > 5_000 {
            println!(
                "{{\"stalled\":true,\"frames\":{},\"at_ms\":{now}}}",
                FRAMES_SEEN.load(Relaxed)
            );
            std::process::exit(3);
        }
    });
}

const LINES: usize = 1_000_000;
const SCROLL_FRAMES: usize = 600;

/// Deterministic log-like line, ~100 bytes, built on demand like a viewport read.
fn line_text(ix: usize) -> String {
    let h = (ix as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let level = ["INFO ", "DEBUG", "WARN ", "ERROR"][(h >> 60) as usize & 3];
    format!(
        "{:>7}  2026-01-01T{:02}:{:02}:{:02}.{:03}Z {level} [worker-{:02}] req={h:016x} path=/api/v1/items/{} status=200",
        ix + 1,
        (ix / 3_600_000) % 24,
        (ix / 60_000) % 60,
        (ix / 1000) % 60,
        ix % 1000,
        (h >> 8) % 64,
        (h >> 20) % 100_000
    )
}

struct Marks {
    main_ms: Option<f64>,
    app_ready_ms: Option<f64>,
    first_frame_ms: Option<f64>,
    heap_first_frame: usize,
    footprint_first_frame: u64,
}

struct Viewer {
    t0: Instant,
    hold: bool,
    measure: bool,
    scroll: UniformListScrollHandle,
    marks: Marks,
    first_frame_seen: bool,
    // Scroll benchmark state. `frame_start` is set when a frame begins (next-frame
    // callbacks run before drawing) and consumed by the last element's paint.
    frame: usize,
    frame_start: Rc<RefCell<Option<Instant>>>,
    frame_cpu: Rc<RefCell<Vec<Duration>>>,
    frame_at: Vec<Instant>,
}

impl Viewer {
    fn finish(&mut self, cx: &mut Context<Self>) {
        let mut cpu: Vec<f64> = self.frame_cpu.borrow().iter().map(|d| d.as_secs_f64() * 1e3).collect();
        cpu.sort_by(f64::total_cmp);
        let mut intervals: Vec<f64> = self
            .frame_at
            .windows(2)
            .map(|w| (w[1] - w[0]).as_secs_f64() * 1e3)
            .collect();
        intervals.sort_by(f64::total_cmp);
        let pct = |v: &[f64], p: f64| -> f64 {
            if v.is_empty() {
                return f64::NAN;
            }
            v[((v.len() - 1) as f64 * p).round() as usize]
        };
        let opt = |v: Option<f64>| v.map_or("null".to_owned(), |x| format!("{x:.2}"));
        println!(
            "{{\"main_ms\":{},\"app_ready_ms\":{},\"first_frame_ms\":{},\
\"heap_first_frame\":{},\"footprint_first_frame\":{},\
\"heap_after_scroll\":{},\"heap_peak\":{},\"footprint_after_scroll\":{},\
\"frames\":{},\"frame_cpu_p50_ms\":{:.3},\"frame_cpu_p99_ms\":{:.3},\"frame_cpu_max_ms\":{:.3},\
\"frame_interval_p50_ms\":{:.3},\"frame_interval_p99_ms\":{:.3}}}",
            opt(self.marks.main_ms),
            opt(self.marks.app_ready_ms),
            opt(self.marks.first_frame_ms),
            self.marks.heap_first_frame,
            self.marks.footprint_first_frame,
            CURRENT.load(Relaxed),
            PEAK.load(Relaxed),
            phys_footprint(),
            cpu.len(),
            pct(&cpu, 0.5),
            pct(&cpu, 0.99),
            cpu.last().copied().unwrap_or(f64::NAN),
            pct(&intervals, 0.5),
            pct(&intervals, 0.99),
        );
        if !self.hold {
            cx.quit();
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        window.on_next_frame(move |_window, cx| {
            view.update(cx, |this, cx| {
                let now = Instant::now();
                LAST_FRAME_MS.store(this.t0.elapsed().as_millis() as u64, Relaxed);
                FRAMES_SEEN.fetch_add(1, Relaxed);
                if !this.first_frame_seen {
                    this.first_frame_seen = true;
                    this.marks.first_frame_ms = since_spawn_ms();
                    this.marks.heap_first_frame = CURRENT.load(Relaxed);
                    this.marks.footprint_first_frame = phys_footprint();
                } else {
                    this.frame_at.push(now);
                }
                *this.frame_start.borrow_mut() = Some(now);
                if this.measure {
                    if this.frame < SCROLL_FRAMES {
                        // Continuous scroll: 3 lines per frame, like a fast trackpad.
                        this.frame += 1;
                        this.scroll.scroll_to_item(this.frame * 3, ScrollStrategy::Top);
                        cx.notify();
                    } else {
                        this.finish(cx);
                    }
                }
            });
        });

        let status = format!(
            " s1-gpui · {LINES} lines · UTF-8 · LF · heap {:.1} MiB",
            CURRENT.load(Relaxed) as f64 / (1 << 20) as f64
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1e1e1e))
            .text_color(rgb(0xd4d4d4))
            .font_family("Menlo")
            .text_sm()
            .child(
                uniform_list(
                    "lines",
                    LINES,
                    cx.processor(|_this, range: std::ops::Range<usize>, _window, _cx| {
                        range
                            .map(|ix| div().px_2().whitespace_nowrap().child(line_text(ix)))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            .child({
                let (start, cpu) = (self.frame_start.clone(), self.frame_cpu.clone());
                // Painted last, just before present: marks the end of CPU frame work.
                canvas(
                    |_, _, _| (),
                    move |_, _, _, _| {
                        if let Some(s) = start.borrow_mut().take() {
                            cpu.borrow_mut().push(s.elapsed());
                        }
                    },
                )
                .size_0()
            })
            .child(
                div()
                    .h(px(22.))
                    .bg(rgb(0x007acc))
                    .text_color(rgb(0xffffff))
                    .child(status),
            )
    }
}

fn main() {
    let main_ms = since_spawn_ms();
    let hold = std::env::args().any(|a| a == "--hold");
    let measure = hold || std::env::args().any(|a| a == "--measure");
    let t0 = Instant::now();
    if measure && !hold {
        start_watchdog(t0);
    }
    application().run(move |cx: &mut App| {
        let app_ready_ms = since_spawn_ms();
        let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| {
                cx.new(|_| Viewer {
                    t0,
                    hold,
                    measure,
                    scroll: UniformListScrollHandle::new(),
                    marks: Marks {
                        main_ms,
                        app_ready_ms,
                        first_frame_ms: None,
                        heap_first_frame: 0,
                        footprint_first_frame: 0,
                    },
                    first_frame_seen: false,
                    frame: 0,
                    frame_start: Rc::default(),
                    frame_cpu: Rc::new(RefCell::new(Vec::with_capacity(SCROLL_FRAMES))),
                    frame_at: Vec::with_capacity(SCROLL_FRAMES),
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

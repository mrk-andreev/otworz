//! Engine benchmarks: the editor without a window (docs/benchmarks.md §3, §4).
//!
//! Run through `cargo xtask bench <suite>`, which adds the commit and the machine and
//! writes the report. This binary prints progress on stderr and one JSON object, the
//! suite's part of the report, as the last line of stdout.
//!
//! Every number here is engine time: no layout, no frames, no window. Suites on
//! simulated storage measure the CPU and memory of the engine, not a disk.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use otworz_editor::{
    Action, CacheBudget, Charset, FileView, Needle, ReplaceAll, Replacement, Request, Target,
    Viewport,
};
use otworz_search::{FindAll, Matches};
use otworz_storage::{FileHandle, IoCtx, OsFile};
use otworz_testkit::SimFile;

/// Counts the heap: what the application asks for, not what the system gives it
/// (docs/benchmarks.md §3).
struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
// SAFETY: forwards every call to the system allocator unchanged; only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is passed on.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is passed on.
        unsafe { System.dealloc(p, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's contract is passed on.
        let q = unsafe { System.realloc(p, layout, new_size) };
        if !q.is_null() {
            CURRENT.fetch_sub(layout.size(), Relaxed);
            grew(new_size);
        }
        q
    }
}

fn grew(bytes: usize) {
    let now = CURRENT.fetch_add(bytes, Relaxed) + bytes;
    PEAK.fetch_max(now, Relaxed);
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What the app gives all open files together (docs/architecture.md §9).
const CACHE: usize = 64 << 20;
/// Rows on a tall screen.
const VISIBLE: usize = 60;
/// A typical log line, for simulated files.
const LOG_LINE: &[u8] =
    b"2026-12-17T07:21:00.123Z INFO  [worker-7] request handled in 12 ms path=/api/v1/items id=48151623\n";
/// Never in `LOG_LINE` files.
const RARE: &str = "otworz-needle-that-is-not-there";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--bench")
        .collect();
    let suite = args.first().map(String::as_str).unwrap_or("");
    let option = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let size = option("--size").map(|s| parse_size(&s)).transpose()?;
    let file = option("--file");
    let iterations = option("--iterations")
        .map(|n| n.parse::<usize>())
        .transpose()?;
    let report = match suite {
        "first_viewport" => first_viewport(file.as_deref(), iterations.unwrap_or(30))?,
        "memory" => memory(size.unwrap_or(16 << 30))?,
        "edit" => edit(size.unwrap_or(100_000_000), iterations.unwrap_or(10_000))?,
        "search" => search(
            need(file.as_deref())?,
            option("--needle").as_deref().unwrap_or(RARE),
            iterations.unwrap_or(10),
        )?,
        "search_cold" => search_cold(
            need(file.as_deref())?,
            option("--needle").as_deref().unwrap_or(RARE),
        )?,
        "index" => index(need(file.as_deref())?, iterations.unwrap_or(10))?,
        "replace" => replace(size.unwrap_or(256 << 20), iterations.unwrap_or(200))?,
        // `cargo test --all-targets` runs this without arguments.
        "" => {
            eprintln!("no suite given: run it with `cargo xtask bench SUITE`");
            return Ok(());
        }
        other => return Err(format!("unknown suite `{other}`").into()),
    };
    println!("{report}");
    Ok(())
}

fn need(file: Option<&str>) -> Result<&str> {
    file.ok_or_else(|| "this suite needs --file PATH".into())
}

/// First viewport at the start and at the end of simulated files from 1 MB to 1 TB:
/// the size-invariance property (docs/benchmarks.md §4.2), engine only. With `file`,
/// also that file, in whatever cache state it is in.
// covers: NFR-PERF-2, NFR-PERF-7
fn first_viewport(file: Option<&str>, iterations: usize) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let mut metrics = Metrics::default();
    let sizes: [(&str, u64); 4] = [
        ("1MB", 1_000_000),
        ("1GB", 1_000_000_000),
        ("100GB", 100_000_000_000),
        ("1TB", 1_000_000_000_000),
    ];
    let mut medians = Vec::new();
    for (name, size) in sizes {
        for (place, end) in [("start", false), ("end", true)] {
            // The first run, which warms up code and allocator, is not counted.
            let samples = (0..=iterations)
                .map(|_| {
                    let file = Arc::new(SimFile::repeating(LOG_LINE, size));
                    open_and_show(&io, file, end)
                })
                .skip(1)
                .collect::<Result<Vec<_>>>()?;
            let stats = Stats::of(samples);
            eprintln!("simulated {name} at the {place}: median {:?}", stats.median);
            if !end {
                medians.push(stats.median);
            }
            metrics.add(&format!("sim_{name}_{place}_ms"), &stats);
        }
    }
    let ratio = medians[3].as_secs_f64() / medians[0].as_secs_f64();
    metrics.number("size_invariance_ratio_1TB_to_1MB", ratio);
    if let Some(path) = file {
        let samples = (0..iterations)
            .map(|_| {
                let file: Arc<dyn FileHandle> = Arc::new(OsFile::open(&io, Path::new(path))?);
                open_and_show(&io, file, false)
            })
            .collect::<Result<Vec<_>>>()?;
        metrics.add("file_start_ms", &Stats::of(samples));
    }
    Ok(report(
        "engine; simulated storage, and --file as found in the page cache",
        "log",
        None,
        &metrics,
    ))
}

/// Time from having a file to the rows of its first screen.
fn open_and_show(io: &IoCtx, file: Arc<dyn FileHandle>, end: bool) -> Result<Duration> {
    let started = Instant::now();
    let size = file.size();
    let mut view = FileView::new(file, CacheBudget::new(CACHE));
    let anchor = if end { size } else { 0 };
    let shown = view.viewport(io, &rows_at(anchor))?;
    let elapsed = started.elapsed();
    if shown.rows.is_empty() && size > 0 {
        return Err("no rows".into());
    }
    Ok(elapsed)
}

fn rows_at(anchor: u64) -> Request {
    Request {
        generation: 1,
        target: Target::Rows { anchor, delta: 0 },
        visible: VISIBLE,
        wrap: None,
        tab_width: 4,
        show_whitespace: false,
        needle: None,
        mark: None,
    }
}

/// The memory suite (docs/benchmarks.md §3) on a simulated file of `size` bytes.
/// Heap at each step; the target is < 128 MiB while viewing (NFR-PERF-6).
// covers: NFR-PERF-6, NFR-PERF-7
fn memory(size: u64) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let mut metrics = Metrics::default();
    let base = CURRENT.load(Relaxed);
    PEAK.store(base, Relaxed);
    let step = |name: &str, metrics: &mut Metrics| {
        let current = CURRENT.load(Relaxed).saturating_sub(base);
        let peak = PEAK.load(Relaxed).saturating_sub(base);
        eprintln!(
            "{name}: heap {} MiB, peak {} MiB",
            current >> 20,
            peak >> 20
        );
        metrics.number(&format!("{name}_heap_bytes"), current as f64);
        metrics.number(&format!("{name}_heap_peak_bytes"), peak as f64);
    };

    let file = Arc::new(SimFile::repeating(LOG_LINE, size));
    let mut view = FileView::new(file.clone(), CacheBudget::new(CACHE));
    view.viewport(&io, &rows_at(0))?;
    step("1_first_page", &mut metrics);

    let mut random = Random(1);
    for _ in 0..10_000 {
        view.viewport(&io, &rows_at(random.below(size)))?;
    }
    step("2_random_screens", &mut metrics);

    let needle = Needle::new(RARE, false, Charset::Utf8)?;
    let matches = Matches::default();
    let mut find = FindAll::new(view.snapshot());
    let started = Instant::now();
    while find.step(&io, &needle, &matches)? {}
    eprintln!("searched in {:?}", started.elapsed());
    step("3_full_search", &mut metrics);

    let mut scan = view.scan();
    let started = Instant::now();
    while scan.step(&io)? {}
    eprintln!("indexed in {:?}", started.elapsed());
    step("4_full_index", &mut metrics);

    for _ in 0..100_000 {
        type_at(&io, &mut view, random.below(size), "ab")?;
    }
    step("5_100k_edits", &mut metrics);
    metrics.number("bytes_read", file.bytes_read() as f64);
    Ok(report(
        "engine heap; simulated storage; step 5 without the save",
        "simulated log",
        Some(size),
        &metrics,
    ))
}

/// Puts the caret at the start of the row around `offset`, and types `text`.
fn type_at(io: &IoCtx, view: &mut FileView, offset: u64, text: &str) -> Result<()> {
    let shown: Viewport = view.viewport(io, &rows_at(offset))?;
    let row = shown.rows.first().map_or(0, |r| r.offset);
    view.act(
        io,
        Action::Click {
            row,
            text: 0,
            extend: false,
        },
    )?;
    view.act(io, Action::Type(text.to_owned()))?;
    Ok(())
}

/// Engine latency of typing one character (NFR-PERF-3, docs/benchmarks.md §4.4), in
/// the middle of a simulated file, before and after 100,000 edits elsewhere.
// covers: NFR-PERF-3
fn edit(size: u64, samples: usize) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let mut metrics = Metrics::default();
    let file = Arc::new(SimFile::repeating(LOG_LINE, size));
    let mut view = FileView::new(file, CacheBudget::new(CACHE));
    let typing = |view: &mut FileView| -> Result<Stats> {
        type_at(&io, view, size / 2, "")?;
        let mut times = Vec::with_capacity(samples);
        for i in 0..samples {
            let character = char::from(b'a' + (i % 26) as u8).to_string();
            let started = Instant::now();
            view.act(&io, Action::Type(character))?;
            times.push(started.elapsed());
        }
        Ok(Stats::of(times))
    };
    let fresh = typing(&mut view)?;
    eprintln!("typing in a fresh file: p99 {:?}", fresh.p99);
    metrics.add("type_char_fresh_ms", &fresh);
    let mut random = Random(2);
    for _ in 0..100_000 {
        type_at(&io, &mut view, random.below(size), "ab")?;
    }
    let edited = typing(&mut view)?;
    eprintln!("typing after 100,000 edits: p99 {:?}", edited.p99);
    metrics.add("type_char_after_100k_edits_ms", &edited);
    Ok(report(
        "engine latency of Action::Type, no layout; simulated storage",
        "simulated log",
        Some(size),
        &metrics,
    ))
}

/// Replace All (ADR-0028) on a simulated log of `size` bytes. First the pass that
/// replaces every match, of a literal and of a regex with a group. Then screens at
/// random places of the result, each computed again from the checkpoint before it,
/// against the same screens of the file as it was. Then the same with 1 to 8 Replace
/// Alls on top of each other, as the user may do: each reads through those below.
fn replace(size: u64, samples: usize) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let mut metrics = Metrics::default();
    let file = Arc::new(SimFile::repeating(LOG_LINE, size));
    let new_view = || FileView::new(file.clone(), CacheBudget::new(CACHE));
    let screens = |view: &mut FileView, name: &str, metrics: &mut Metrics| -> Result<()> {
        let mut random = Random(5);
        let size = view.size();
        let times = (0..samples)
            .map(|_| -> Result<Duration> {
                let started = Instant::now();
                view.viewport(&io, &rows_at(random.below(size)))?;
                Ok(started.elapsed())
            })
            .collect::<Result<Vec<_>>>()?;
        let stats = Stats::of(times);
        eprintln!("{name}: median {:?}, p99 {:?}", stats.median, stats.p99);
        metrics.add(&format!("{name}_ms"), &stats);
        Ok(())
    };
    let replace_all = |view: &mut FileView, pattern: &str, regex: bool, with: &str| {
        let needle = if regex {
            Needle::regex(pattern, false, Charset::Utf8)
        } else {
            Needle::new(pattern, false, Charset::Utf8)
        };
        let needle = Arc::new(needle.map_err(|e| e.to_string())?);
        let replacement = Replacement::new(with, needle).map_err(|e| e.to_string())?;
        let started = Instant::now();
        let mut job = ReplaceAll::new(view.snapshot(), Arc::new(replacement));
        while job.step(&io)? {}
        let replaced = job.finish();
        let version = view.version();
        if !view.replace_all(&io, &version, replaced)? {
            return Err::<Duration, Box<dyn Error>>("nothing was replaced".into());
        }
        Ok(started.elapsed())
    };

    screens(&mut new_view(), "screen_as_opened", &mut metrics)?;
    for (name, pattern, regex, with) in [
        ("literal", "INFO", false, "NOTE"),
        ("regex", r"id=(\d+)", true, "id:$1"),
    ] {
        let mut view = new_view();
        let elapsed = replace_all(&mut view, pattern, regex, with)?;
        let gb_per_s = size as f64 / elapsed.as_secs_f64() / 1e9;
        eprintln!("replacing a {name}: {elapsed:?}, {gb_per_s:.2} GB/s");
        metrics.number(&format!("pass_{name}_ms"), elapsed.as_secs_f64() * 1e3);
        metrics.number(&format!("pass_{name}_gb_per_s"), gb_per_s);
        screens(&mut view, &format!("screen_after_{name}"), &mut metrics)?;
    }

    let mut view = new_view();
    let mut layers = 0;
    for target in [1, 2, 4, 8] {
        while layers < target {
            let (from, to) = if layers % 2 == 0 {
                ("INFO", "NOTE")
            } else {
                ("NOTE", "INFO")
            };
            let elapsed = replace_all(&mut view, from, false, to)?;
            layers += 1;
            eprintln!("layer {layers}: {elapsed:?}");
            metrics.number(
                &format!("pass_layer_{layers}_ms"),
                elapsed.as_secs_f64() * 1e3,
            );
        }
        screens(&mut view, &format!("screen_{target}_layers"), &mut metrics)?;
        let heap = CURRENT.load(Relaxed) as f64;
        metrics.number(&format!("heap_{target}_layers_bytes"), heap);
    }
    Ok(report(
        "engine; simulated storage; FileView::viewport of 60 rows at random places",
        "simulated log",
        Some(size),
        &metrics,
    ))
}

/// Counting a literal that is not there through a real file (docs/benchmarks.md
/// §4.5). Warm: the first pass fills the page cache and is not counted.
// covers: NFR-PERF-9
fn search(path: &str, needle: &str, iterations: usize) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let needle = Needle::new(needle, false, Charset::Utf8)?;
    let size = std::fs::metadata(path)?.len();
    let mut once = || -> Result<Duration> {
        let file = Arc::new(OsFile::open(&io, Path::new(path))?);
        let view = FileView::new(file, CacheBudget::new(CACHE));
        let matches = Matches::default();
        let mut find = FindAll::new(view.snapshot());
        let started = Instant::now();
        while find.step(&io, &needle, &matches)? {}
        Ok(started.elapsed())
    };
    throughput("rare_literal", size, iterations, &mut once)
}

/// Literal search throughput without warming the page cache first, compared against a
/// sequential read pass of the same file (NFR-PERF-8, docs/benchmarks.md §4.5).
// covers: NFR-PERF-8
fn search_cold(path: &str, needle: &str) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let needle = Needle::new(needle, false, Charset::Utf8)?;
    let size = std::fs::metadata(path)?.len();

    let file = Arc::new(OsFile::open(&io, Path::new(path))?);
    let view = FileView::new(file.clone(), CacheBudget::new(CACHE));
    let matches = Matches::default();
    let mut find = FindAll::new(view.snapshot());
    let started = Instant::now();
    while find.step(&io, &needle, &matches)? {}
    let search_time = started.elapsed();

    // Baseline sequential read of the same file in 256 KiB chunks.
    let mut buf = vec![0u8; 256 << 10];
    let read_started = Instant::now();
    let mut at = 0u64;
    while at < size {
        let want = ((size - at) as usize).min(buf.len());
        let n = file.read_at(&io, at, &mut buf[..want])?;
        if n == 0 {
            break;
        }
        at += n as u64;
    }
    let read_time = read_started.elapsed();

    let search_gb_s = size as f64 / search_time.as_secs_f64() / 1e9;
    let read_gb_s = size as f64 / read_time.as_secs_f64() / 1e9;
    let ratio = if read_gb_s > 0.0 {
        search_gb_s / read_gb_s
    } else {
        0.0
    };
    eprintln!(
        "rare_literal_cold: {search_time:?} ({search_gb_s:.2} GB/s) vs seq read {read_time:?} ({read_gb_s:.2} GB/s), ratio {:.0}%",
        ratio * 100.0
    );
    let mut metrics = Metrics::default();
    metrics.number("rare_literal_cold_ms", search_time.as_secs_f64() * 1e3);
    metrics.number("rare_literal_cold_gb_per_s", search_gb_s);
    metrics.number("seq_read_gb_per_s", read_gb_s);
    metrics.number("search_to_read_ratio", ratio);
    Ok(report(
        "engine; single cold pass (drop OS caches externally on REF-LINUX before running)",
        "file",
        Some(size),
        &metrics,
    ))
}

/// The line index, as the app scans it, through a real file (docs/benchmarks.md §4.6).
fn index(path: &str, iterations: usize) -> Result<String> {
    let io = IoCtx::for_background_thread();
    let size = std::fs::metadata(path)?.len();
    let mut once = || -> Result<Duration> {
        let file = Arc::new(OsFile::open(&io, Path::new(path))?);
        let view = FileView::new(file, CacheBudget::new(CACHE));
        let mut scan = view.scan();
        let started = Instant::now();
        while scan.step(&io)? {}
        Ok(started.elapsed())
    };
    throughput("plain_text_scan", size, iterations, &mut once)
}

fn throughput(
    name: &str,
    size: u64,
    iterations: usize,
    once: &mut dyn FnMut() -> Result<Duration>,
) -> Result<String> {
    once()?;
    let times = (0..iterations)
        .map(|_| once())
        .collect::<Result<Vec<_>>>()?;
    let stats = Stats::of(times);
    let gb_per_s = size as f64 / stats.median.as_secs_f64() / 1e9;
    eprintln!("{name}: median {:?}, {gb_per_s:.2} GB/s", stats.median);
    let mut metrics = Metrics::default();
    metrics.add(&format!("{name}_ms"), &stats);
    metrics.number(&format!("{name}_gb_per_s_median"), gb_per_s);
    Ok(report(
        "engine; warm page cache after one pass that is not counted",
        "file",
        Some(size),
        &metrics,
    ))
}

/// Median, p95, p99 and the rest of a list of durations (docs/benchmarks.md §7).
struct Stats {
    median: Duration,
    p95: Duration,
    p99: Duration,
    p999: Duration,
    min: Duration,
    max: Duration,
    ci95: (Duration, Duration),
    samples: usize,
}

impl Stats {
    fn of(mut times: Vec<Duration>) -> Self {
        times.sort_unstable();
        let at = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
        // Bootstrap of the median, with a fixed seed so that reports repeat.
        let mut random = Random(3);
        let mut medians: Vec<Duration> = (0..1000)
            .map(|_| {
                let mut sample: Vec<Duration> = (0..times.len())
                    .map(|_| times[random.below(times.len() as u64) as usize])
                    .collect();
                sample.sort_unstable();
                sample[sample.len() / 2]
            })
            .collect();
        medians.sort_unstable();
        Self {
            median: at(0.5),
            p95: at(0.95),
            p99: at(0.99),
            p999: at(0.999),
            min: times[0],
            max: times[times.len() - 1],
            ci95: (medians[25], medians[974]),
            samples: times.len(),
        }
    }
}

/// The `metrics` object of the report.
#[derive(Default)]
struct Metrics(Vec<String>);

impl Metrics {
    fn add(&mut self, name: &str, s: &Stats) {
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        self.0.push(format!(
            "\"{name}\": {{\"median\": {:.6}, \"p95\": {:.6}, \"p99\": {:.6}, \"p999\": {:.6}, \
             \"min\": {:.6}, \"max\": {:.6}, \"ci95\": [{:.6}, {:.6}], \"samples\": {}}}",
            ms(s.median),
            ms(s.p95),
            ms(s.p99),
            ms(s.p999),
            ms(s.min),
            ms(s.max),
            ms(s.ci95.0),
            ms(s.ci95.1),
            s.samples
        ));
    }

    fn number(&mut self, name: &str, value: f64) {
        self.0.push(format!("\"{name}\": {value}"));
    }
}

fn report(measured: &str, dataset: &str, size: Option<u64>, metrics: &Metrics) -> String {
    let mut json = String::new();
    let size = size.map_or("null".to_owned(), |s| s.to_string());
    let _ = write!(
        json,
        "{{\"measured\": \"{measured}\", \"dataset\": \"{dataset}\", \"size\": {size}, \
         \"profile\": \"bench (release)\", \"metrics\": {{{}}}, \
         \"memory\": {{\"heap_peak_bytes\": {}}}}}",
        metrics.0.join(", "),
        PEAK.load(Relaxed)
    );
    json
}

/// xorshift64*: positions that repeat from run to run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % n.max(1)
    }
}

/// `10GB`, `1GiB`, `100000`.
fn parse_size(text: &str) -> Result<u64> {
    let digits = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse()?;
    let unit = match unit {
        "" | "B" => 1,
        "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        other => return Err(format!("unknown unit `{other}`").into()),
    };
    number
        .checked_mul(unit)
        .ok_or_else(|| "size too large".into())
}

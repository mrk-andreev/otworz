//! S2 benchmark. Run: cargo run --release --example bench -- [--edits N] [--file PATH]
//!
//! Prints one Markdown table row per configuration.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use s2_piece_tree::cache::PageCache;
use s2_piece_tree::{ByteSource, Document, FileSource, MemSource};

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

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn pct(sorted: &[Duration], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize].as_secs_f64() * 1e6
}

fn stats(mut v: Vec<Duration>) -> String {
    v.sort();
    format!(
        "{:.2} / {:.2} / {:.1} / {:.0}",
        pct(&v, 0.5),
        pct(&v, 0.99),
        pct(&v, 0.999),
        v.last().unwrap().as_secs_f64() * 1e6
    )
}

fn original(size: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(size);
    let mut i = 0u64;
    while v.len() < size {
        v.extend_from_slice(format!("2026-01-01T00:00:{:02}.000Z INFO  line {i} lorem ipsum dolor sit amet\n", i % 60).as_bytes());
        i += 1;
    }
    v.truncate(size);
    v
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).map(|i| args[i + 1].clone());
    let edits: usize = arg("--edits").map_or(1_000_000, |s| s.parse().unwrap());
    let file = arg("--file");

    let orig = Arc::new(MemSource(original(100_000_000)));
    let base_heap = HEAP.load(Relaxed);
    println!("## Random edits: {edits} ops (80% insert 1–16 B, 20% delete 1–64 B) on a 100 MB original\n");
    println!("| fan-out | edit µs p50 / p99 / p99.9 / max | pieces | depth | tree bytes/piece | heap MiB (tree+add log) | warm 16 KiB read µs p50 / p99 / p99.9 / max | snapshot µs | 1st edit after snapshot µs |");
    println!("|---|---|---|---|---|---|---|---|---|");
    for fanout in [16, 32, 64, 128] {
        let cache = Arc::new(Mutex::new(PageCache::new(64 * 1024, 64 << 20)));
        let heap0 = HEAP.load(Relaxed);
        let mut doc = Document::open(orig.clone(), cache, fanout);
        let mut rng = Rng(42);
        let mut lat = Vec::with_capacity(edits);
        let mut buf = [0u8; 16];
        for _ in 0..edits {
            let len = doc.len();
            if rng.below(10) < 8 {
                let at = rng.below(len + 1);
                let n = 1 + rng.below(16) as usize;
                for b in &mut buf[..n] {
                    *b = if rng.below(20) == 0 { b'\n' } else { b'a' + rng.below(26) as u8 };
                }
                let t = Instant::now();
                doc.insert(at, &buf[..n]);
                lat.push(t.elapsed());
            } else {
                let at = rng.below(len);
                let end = (at + 1 + rng.below(64)).min(len);
                let t = Instant::now();
                doc.delete(at..end);
                lat.push(t.elapsed());
            }
        }
        let heap = HEAP.load(Relaxed) - heap0;
        let pieces = doc.tree().piece_count();
        let depth = doc.tree().depth();
        let tree_bytes = doc.tree().memory_bytes();

        // Warm viewport reads: read each offset once, then time a second read.
        let snap = doc.snapshot();
        let mut reads = Vec::with_capacity(10_000);
        let mut out = vec![0u8; 16 * 1024];
        for _ in 0..10_000 {
            let at = rng.below(snap.len().saturating_sub(out.len() as u64));
            snap.read(at, &mut out).unwrap();
            let t = Instant::now();
            snap.read(at, &mut out).unwrap();
            reads.push(t.elapsed());
        }

        let t = Instant::now();
        let held = doc.snapshot();
        let snap_us = t.elapsed().as_secs_f64() * 1e6;
        let t = Instant::now();
        doc.insert(doc.len() / 2, b"x");
        let first_us = t.elapsed().as_secs_f64() * 1e6;
        drop(held);

        println!(
            "| {fanout} | {} | {pieces} | {} | {:.1} | {:.1} | {} | {snap_us:.1} | {first_us:.1} |",
            stats(lat),
            depth,
            tree_bytes as f64 / pieces as f64,
            heap as f64 / (1 << 20) as f64,
            stats(reads),
        );
    }
    let _ = base_heap;

    println!("\n## Typing: 1,000,000 single-byte inserts at a moving cursor (fan-out 64)\n");
    {
        let cache = Arc::new(Mutex::new(PageCache::new(64 * 1024, 64 << 20)));
        let mut doc = Document::open(orig.clone(), cache, 64);
        let mut lat = Vec::with_capacity(1_000_000);
        let start = doc.len() / 2;
        for i in 0..1_000_000u64 {
            let t = Instant::now();
            doc.insert(start + i, b"k");
            lat.push(t.elapsed());
        }
        println!("edit µs p50 / p99 / p99.9 / max: {}; pieces: {}\n", stats(lat), doc.tree().piece_count());
    }

    if let Some(path) = file {
        let src: Arc<dyn ByteSource> = Arc::new(FileSource::open(std::path::Path::new(&path)).unwrap());
        let len = src.len();
        println!("## Page size: 20,000 random 16 KiB viewport reads from {path} ({len} bytes), 64 MiB cache, unedited\n");
        println!("| page | read µs p50 / p99 / p99.9 / max | hit rate | MB read from file |");
        println!("|---|---|---|---|");
        for page in [4 << 10, 16 << 10, 64 << 10, 256 << 10] {
            let cache = Arc::new(Mutex::new(PageCache::new(page, 64 << 20)));
            let doc = Document::open(src.clone(), cache.clone(), 64);
            let snap = doc.snapshot();
            let mut rng = Rng(7);
            let mut out = vec![0u8; 16 * 1024];
            let mut lat = Vec::with_capacity(20_000);
            for i in 0..20_000 {
                // 70% of reads near the previous viewport (scrolling), 30% jumps.
                let at = if i % 10 < 7 {
                    (lat.len() as u64 * 4096 + rng.below(1 << 20)) % (len - out.len() as u64)
                } else {
                    rng.below(len - out.len() as u64)
                };
                let t = Instant::now();
                snap.read(at, &mut out).unwrap();
                lat.push(t.elapsed());
            }
            let c = cache.lock().unwrap();
            println!(
                "| {} KiB | {} | {:.1}% | {:.0} |",
                page >> 10,
                stats(lat),
                100.0 * c.hits as f64 / (c.hits + c.misses) as f64,
                (c.misses * page as u64) as f64 / 1e6
            );
        }
    }
}

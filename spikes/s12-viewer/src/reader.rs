//! Background threads: a reader that opens the file and serves viewport requests
//! through the S2 page cache, and a scanner that counts newlines into a sparse
//! checkpoint index. The UI thread never touches the file (CLAUDE.md rule 1).

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release,
};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use s2_piece_tree::cache::PageCache;
use s2_piece_tree::{ByteSource, Document, FileSource, Snapshot};

use crate::rows::{MAX_ROW, row_starts};

pub const PAGE: usize = 64 << 10;
pub const CACHE_BUDGET: usize = 64 << 20;
const SCAN_CHUNK: u64 = 1 << 20;
/// At most this many checkpoints (8 MB), whatever the file size.
const MAX_CHECKPOINTS: u64 = 1 << 20;
/// Largest scroll step served in one request; bigger moves are jumps.
const MAX_DELTA: i64 = 10_000;

/// Sparse newline index: `checkpoints[k]` = newlines in `[0, k * interval)`.
#[derive(Debug)]
pub struct LineIndex {
    pub len: u64,
    pub interval: u64,
    checkpoints: Mutex<Vec<u64>>,
    /// Bytes counted so far. Published after the checkpoints it covers.
    pub scanned: AtomicU64,
    /// Newlines in `[0, scanned)`.
    pub newlines: AtomicU64,
    pub done: AtomicBool,
    pub stop: AtomicBool,
    pub scan_ns: AtomicU64,
}

impl LineIndex {
    fn new(len: u64) -> Self {
        let interval = (len / MAX_CHECKPOINTS).next_power_of_two().max(SCAN_CHUNK);
        let mut cps = Vec::with_capacity((len / interval + 1) as usize);
        cps.push(0);
        Self {
            len,
            interval,
            checkpoints: Mutex::new(cps),
            scanned: AtomicU64::new(0),
            newlines: AtomicU64::new(0),
            done: AtomicBool::new(len == 0),
            stop: AtomicBool::new(false),
            scan_ns: AtomicU64::new(0),
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.checkpoints.lock().map_or(0, |c| c.capacity() * 8)
    }

    /// Lines in the file (newlines + 1), exact when the scan is done.
    pub fn line_count(&self) -> (u64, bool) {
        let (scanned, nl) = (self.scanned.load(Acquire), self.newlines.load(Relaxed));
        if self.done.load(Acquire) {
            (nl + 1, true)
        } else if scanned == 0 {
            (0, false)
        } else {
            (
                (nl as f64 * self.len as f64 / scanned as f64) as u64 + 1,
                false,
            )
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub generation: u64,
    /// Show the row containing this offset...
    pub anchor: u64,
    /// ...moved by this many rows.
    pub delta: i64,
    /// Rows that fit fully in the window.
    pub visible: usize,
}

#[derive(Debug)]
pub struct Row {
    pub offset: u64,
    pub text: String,
    /// 1-based line number for a row that starts a line; `None` for the
    /// continuation of a long line.
    pub line: Option<u64>,
}

#[derive(Debug)]
pub struct Viewport {
    pub generation: u64,
    pub visible: usize,
    pub start: u64,
    pub end: u64,
    pub rows: Vec<Row>,
    pub lines_exact: bool,
    pub read_us: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_resident: usize,
}

#[derive(Debug)]
pub enum Msg {
    Opened {
        len: u64,
        open_us: u64,
        index: Arc<LineIndex>,
    },
    Failed(String),
    Viewport(Viewport),
    Progress,
}

/// Starts the reader thread. It exits when the request sender is dropped.
pub fn spawn(
    path: PathBuf,
    requests: Receiver<Request>,
    send: impl Fn(Msg) + Send + Sync + 'static,
) {
    let send = Arc::new(send);
    std::thread::Builder::new()
        .name("reader".into())
        .spawn(move || {
            let t = Instant::now();
            let src = match open(&path) {
                Ok(s) => Arc::new(s),
                Err(e) => return send(Msg::Failed(format!("{}: {e}", path.display()))),
            };
            let len = src.len();
            let cache = Arc::new(Mutex::new(PageCache::new(PAGE, CACHE_BUDGET)));
            let snap = Document::open(src.clone(), cache.clone(), 64).snapshot();
            let index = Arc::new(LineIndex::new(len));
            let open_us = t.elapsed().as_micros() as u64;
            send(Msg::Opened {
                len,
                open_us,
                index: index.clone(),
            });

            let mut scanning = false;
            while let Ok(mut req) = requests.recv() {
                // Serve only the newest request; older ones are already stale.
                while let Ok(newer) = requests.try_recv() {
                    req = newer;
                }
                let t = Instant::now();
                match viewport(&snap, &src, &index, &req) {
                    Ok(mut v) => {
                        v.read_us = t.elapsed().as_micros() as u64;
                        if let Ok(c) = cache.lock() {
                            (v.cache_hits, v.cache_misses) = (c.hits, c.misses);
                            v.cache_resident = c.resident_bytes();
                        }
                        send(Msg::Viewport(v));
                    }
                    Err(e) => send(Msg::Failed(format!("read failed: {e}"))),
                }
                // Full-file work starts only after the first viewport is served.
                if !scanning {
                    scanning = true;
                    let (src, index, tx) = (src.clone(), index.clone(), send.clone());
                    let spawned = std::thread::Builder::new()
                        .name("line-scan".into())
                        .spawn(move || scan(&*src, &index, &*tx));
                    if let Err(e) = spawned {
                        send(Msg::Failed(format!("cannot start line count: {e}")));
                    }
                }
            }
            index.stop.store(true, Relaxed);
        })
        .expect("spawning the reader thread");
}

fn open(path: &std::path::Path) -> io::Result<FileSource> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    FileSource::open(path)
}

fn read_window(snap: &Snapshot, lo: u64, hi: u64) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; hi.min(snap.len()).saturating_sub(lo) as usize];
    let n = snap.read(lo, &mut buf)?;
    if n != buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "file shrank while reading",
        ));
    }
    Ok(buf)
}

/// Start of the row containing `p` (or the last row if `p == len`).
fn row_start_at(snap: &Snapshot, p: u64) -> io::Result<u64> {
    let p = p.min(snap.len());
    let lo = p.saturating_sub(3 * MAX_ROW);
    let buf = read_window(snap, lo, p)?;
    let starts = row_starts(&buf, lo, snap.len(), p.saturating_sub(2 * MAX_ROW), p);
    Ok(*starts.last().expect("rows are at most 2 * MAX_ROW bytes"))
}

/// Moves `delta` rows from the row start `start`, stopping at the first or last row.
fn step(snap: &Snapshot, start: u64, delta: i64) -> io::Result<u64> {
    let len = snap.len();
    let n = delta.unsigned_abs().min(MAX_DELTA as u64);
    let span = n * 2 * MAX_ROW;
    if delta > 0 && start < len {
        let lo = start.saturating_sub(MAX_ROW);
        let hi = (start + span).min(len);
        let buf = read_window(snap, lo, hi)?;
        let s = row_starts(&buf, lo, len, start + 1, hi);
        return Ok(s.get(n as usize - 1).or(s.last()).copied().unwrap_or(start));
    }
    if delta < 0 && start > 0 {
        let from = start.saturating_sub(span);
        let lo = from.saturating_sub(MAX_ROW);
        let buf = read_window(snap, lo, start)?;
        let s = row_starts(&buf, lo, len, from, start - 1);
        return Ok(s.len().checked_sub(n as usize).map_or(s[0], |i| s[i]));
    }
    Ok(start)
}

/// Newlines before `p`: exact from the index when the scan has passed `p`,
/// otherwise extrapolated from the scanned prefix.
fn newlines_before(src: &FileSource, index: &LineIndex, p: u64) -> io::Result<(u64, bool)> {
    let scanned = index.scanned.load(Acquire);
    if p > scanned {
        let nl = index.newlines.load(Relaxed);
        let est = if scanned == 0 {
            0
        } else {
            (p as f64 * nl as f64 / scanned as f64) as u64
        };
        return Ok((est, false));
    }
    let k = p / index.interval;
    let base = index
        .checkpoints
        .lock()
        .map_err(|_| io::Error::other("index poisoned"))?[k as usize];
    // Count the rest directly from the file, bypassing the page cache so that
    // jumps do not evict the pages being viewed.
    let mut buf = vec![0; SCAN_CHUNK as usize];
    let (mut off, mut count) = (k * index.interval, base);
    while off < p {
        let n = read_full(src, off, &mut buf[..(p - off).min(SCAN_CHUNK) as usize])?;
        count += memchr::memchr_iter(b'\n', &buf[..n]).count() as u64;
        off += n as u64;
    }
    Ok((count, true))
}

fn viewport(
    snap: &Snapshot,
    src: &FileSource,
    index: &LineIndex,
    req: &Request,
) -> io::Result<Viewport> {
    let len = snap.len();
    let mut start = step(snap, row_start_at(snap, req.anchor)?, req.delta)?;
    if req.delta > 0 {
        // Do not scroll past the point where the last row is at the bottom.
        let last_page = step(snap, row_start_at(snap, len)?, -(req.visible as i64 - 1))?;
        start = start.min(last_page);
    }
    let want = req.visible + 1; // the last row may be partly visible
    let lo = start.saturating_sub(MAX_ROW);
    let hi = (start + want as u64 * 2 * MAX_ROW).min(len);
    let buf = read_window(snap, lo, hi)?;
    let starts = row_starts(&buf, lo, len, start, hi);
    let (mut line, lines_exact) = newlines_before(src, index, start)?;
    let at = |off: u64| (off - lo) as usize;
    let mut rows = Vec::with_capacity(want);
    let mut end = start;
    for (i, &s) in starts.iter().enumerate().take(want) {
        let e = match starts.get(i + 1) {
            Some(&e) => e,
            None if hi == len => len,
            None => break,
        };
        let bytes = &buf[at(s)..at(e)];
        let starts_line = s == 0 || buf[at(s) - 1] == b'\n';
        rows.push(Row {
            offset: s,
            text: display(bytes),
            line: starts_line.then_some(line + 1),
        });
        if bytes.last() == Some(&b'\n') {
            line += 1;
        }
        end = e;
    }
    Ok(Viewport {
        generation: req.generation,
        visible: req.visible,
        start,
        end,
        rows,
        lines_exact,
        read_us: 0,
        cache_hits: 0,
        cache_misses: 0,
        cache_resident: 0,
    })
}

/// Text for display only: the document bytes are never changed. Invalid UTF-8
/// becomes U+FFFD, control bytes become Control Pictures, tabs expand to 4 columns.
pub fn display(bytes: &[u8]) -> String {
    let mut b = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if bytes.ends_with(b"\n") {
        b = b.strip_suffix(b"\r").unwrap_or(b);
    }
    let s = String::from_utf8_lossy(b);
    let mut out = String::with_capacity(s.len());
    let mut col = 0;
    for c in s.chars() {
        match c {
            '\t' => {
                let n = 4 - col % 4;
                out.extend(std::iter::repeat_n(' ', n));
                col += n;
                continue;
            }
            c if (c as u32) < 0x20 => out.push(char::from_u32(0x2400 + c as u32).unwrap_or('?')),
            '\u{7f}' => out.push('\u{2421}'),
            c => out.push(c),
        }
        col += 1;
    }
    out
}

fn read_full(src: &FileSource, off: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match src.read_at(off + got as u64, &mut buf[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

fn scan(src: &FileSource, index: &LineIndex, send: &(dyn Fn(Msg) + Send + Sync)) {
    let t = Instant::now();
    let mut last_progress = Instant::now();
    let mut buf = vec![0u8; SCAN_CHUNK as usize];
    let (mut off, mut nl) = (0u64, 0u64);
    while off < index.len {
        if index.stop.load(Relaxed) {
            return;
        }
        let want = (index.len - off).min(SCAN_CHUNK) as usize;
        let n = match read_full(src, off, &mut buf[..want]) {
            Ok(0) => return send(Msg::Failed("line count stopped: file shrank".into())),
            Ok(n) => n,
            Err(e) => return send(Msg::Failed(format!("line count stopped: {e}"))),
        };
        nl += memchr::memchr_iter(b'\n', &buf[..n]).count() as u64;
        off += n as u64;
        if off % index.interval == 0
            && let Ok(mut cps) = index.checkpoints.lock()
        {
            cps.push(nl);
        }
        index.newlines.store(nl, Relaxed);
        index.scanned.store(off, Release);
        index.scan_ns.store(t.elapsed().as_nanos() as u64, Relaxed);
        if last_progress.elapsed() > Duration::from_millis(100) {
            last_progress = Instant::now();
            send(Msg::Progress);
        }
    }
    index.done.store(true, Release);
    send(Msg::Progress);
}

#[cfg(test)]
mod tests {
    use super::*;
    use s2_piece_tree::MemSource;

    fn snap(bytes: &[u8]) -> Snapshot {
        let cache = Arc::new(Mutex::new(PageCache::new(4096, 1 << 20)));
        Document::open(Arc::new(MemSource(bytes.to_vec())), cache, 64).snapshot()
    }

    fn all_rows(bytes: &[u8]) -> Vec<u64> {
        row_starts(bytes, 0, bytes.len() as u64, 0, bytes.len() as u64)
    }

    #[test]
    fn stepping_visits_every_row_both_ways() {
        let mut f = Vec::new();
        for i in 0..300 {
            f.extend(vec![b'a' + (i % 26) as u8; (i * 37) % 1500]);
            f.push(b'\n');
        }
        f.extend(vec![b'z'; 3000]); // long last line, no final newline
        let s = snap(&f);
        let rows = all_rows(&f);
        let mut at = 0;
        for &expected in &rows[1..] {
            at = step(&s, at, 1).unwrap();
            assert_eq!(at, expected);
        }
        assert_eq!(step(&s, at, 1).unwrap(), at, "stops at the last row");
        for &expected in rows[..rows.len() - 1].iter().rev() {
            at = step(&s, at, -1).unwrap();
            assert_eq!(at, expected);
        }
        assert_eq!(step(&s, 0, -5).unwrap(), 0, "stops at the first row");
        assert_eq!(step(&s, 0, 37).unwrap(), rows[37]);
        assert_eq!(step(&s, rows[100], -60).unwrap(), rows[40]);
        for (i, &r) in rows.iter().enumerate().step_by(7) {
            assert_eq!(row_start_at(&s, r).unwrap(), r);
            if let Some(&next) = rows.get(i + 1) {
                assert_eq!(row_start_at(&s, next - 1).unwrap(), r);
            }
        }
    }

    #[test]
    fn display_is_lossless_about_what_it_shows() {
        assert_eq!(display(b"a\tb\r\n"), "a   b");
        assert_eq!(display(b"\x00\x1b[0m\x7f"), "\u{2400}\u{241b}[0m\u{2421}");
        assert_eq!(display(b"ok\xff\xfe"), "ok\u{fffd}\u{fffd}");
        assert_eq!(display(b"lone\rcr"), "lone\u{240d}cr");
    }

    #[test]
    fn index_bounds_checkpoints() {
        for len in [0, 1, 10 << 20, 1 << 40, 16 << 40] {
            let i = LineIndex::new(len);
            assert!(len / i.interval <= MAX_CHECKPOINTS, "len {len}");
        }
    }
}

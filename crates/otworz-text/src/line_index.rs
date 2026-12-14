//! Sparse line index (ADR-0007, docs/architecture.md §4.5): the number of newlines
//! before every multiple of an interval that grows with the file, so the index stays
//! within budget at any size.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Release};
use std::sync::{Arc, Mutex, PoisonError};

use otworz_storage::{FileHandle, IoCtx};

/// 8 MiB at 8 bytes each, within the 16 MiB index budget.
const MAX_CHECKPOINTS: u64 = 1 << 20;
const MIN_INTERVAL: u64 = 1 << 20;

/// Shared between the scan that fills it and the readers of line numbers.
#[derive(Debug)]
pub struct LineIndex {
    size: u64,
    interval: u64,
    state: Mutex<State>,
    /// A copy of `State::scanned` that the UI can poll without locking.
    scanned: AtomicU64,
}

#[derive(Debug)]
struct State {
    /// `checkpoints[k]` is the number of newlines in `0..k * interval`.
    checkpoints: Vec<u64>,
    scanned: u64,
    newlines: u64,
}

/// A number of lines or a line number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Exact(u64),
    Estimate(u64),
}

impl LineIndex {
    #[must_use]
    pub fn new(size: u64) -> Self {
        let interval = size
            .div_ceil(MAX_CHECKPOINTS)
            .next_power_of_two()
            .max(MIN_INTERVAL);
        let mut checkpoints = Vec::with_capacity((size / interval + 1) as usize);
        checkpoints.push(0);
        Self {
            size,
            interval,
            state: Mutex::new(State {
                checkpoints,
                scanned: 0,
                newlines: 0,
            }),
            scanned: AtomicU64::new(0),
        }
    }

    /// Distance between checkpoints.
    #[must_use]
    pub fn interval(&self) -> u64 {
        self.interval
    }

    #[must_use]
    pub fn scanned(&self) -> u64 {
        self.scanned.load(Acquire)
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.scanned() == self.size
    }

    /// Lines in the file. A final newline is followed by an empty last line.
    #[must_use]
    pub fn line_count(&self) -> Count {
        match self.estimate(self.size) {
            Count::Exact(n) => Count::Exact(n + 1),
            Count::Estimate(n) => Count::Estimate(n + 1),
        }
    }

    /// Newlines before `offset`, extrapolated from the scanned part of the file.
    /// Exact only for the end of the scanned part.
    #[must_use]
    pub fn estimate(&self, offset: u64) -> Count {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if offset == s.scanned {
            Count::Exact(s.newlines)
        } else if s.scanned == 0 {
            Count::Estimate(0)
        } else {
            Count::Estimate((offset as f64 * s.newlines as f64 / s.scanned as f64) as u64)
        }
    }

    /// The last checkpoint at or before `offset` as `(offset, newlines before it)`, or
    /// `None` if the scan has not reached `offset`. It is less than one interval away.
    #[must_use]
    pub fn checkpoint(&self, offset: u64) -> Option<(u64, u64)> {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if offset > s.scanned {
            return None;
        }
        let k = offset / self.interval;
        Some((k * self.interval, *s.checkpoints.get(k as usize)?))
    }

    /// Where to start counting to reach the start of a 1-based `line`: the last
    /// checkpoint before the newline that precedes it, as `(offset, newlines before
    /// it)`. `None` if the scan has not reached the line yet, or it does not exist.
    #[must_use]
    pub fn checkpoint_before_line(&self, line: u64) -> Option<(u64, u64)> {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let newlines = line.saturating_sub(1);
        if newlines > s.newlines {
            return None;
        }
        let k = s.checkpoints.partition_point(|n| *n < newlines);
        let k = k.saturating_sub(1);
        Some((k as u64 * self.interval, s.checkpoints[k]))
    }

    /// Records that the next `len` bytes contain `newlines` newlines. `len` must not
    /// cross a multiple of the interval.
    fn advance(&self, len: u64, newlines: u64) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.scanned += len;
        s.newlines += newlines;
        if s.scanned.is_multiple_of(self.interval) {
            let n = s.newlines;
            s.checkpoints.push(n);
        }
        self.scanned.store(s.scanned, Release);
    }
}

/// The background job that fills a [`LineIndex`]. It reads the file directly, so it
/// does not evict the pages being viewed.
#[derive(Debug)]
pub struct LineScan {
    file: Arc<dyn FileHandle>,
    index: Arc<LineIndex>,
    buf: Vec<u8>,
}

impl LineScan {
    /// Bytes read by one [`step`](Self::step). Divides every interval.
    const STEP: u64 = 1 << 20;

    #[must_use]
    pub fn new(file: Arc<dyn FileHandle>, index: Arc<LineIndex>) -> Self {
        Self {
            file,
            index,
            buf: Vec::new(),
        }
    }

    /// Scans up to 1 MiB. Returns `false` once the whole file is scanned. The caller
    /// cancels the job by not calling it again.
    pub fn step(&mut self, io: &IoCtx) -> io::Result<bool> {
        self.step_with(io, |_, _| {})
    }

    /// Like [`step`](Self::step), for work that needs the same bytes. `visit` gets their
    /// offset, and runs before the index says that they are scanned.
    pub fn step_with(&mut self, io: &IoCtx, visit: impl FnOnce(u64, &[u8])) -> io::Result<bool> {
        let at = self.index.scanned();
        let len = (self.index.size - at).min(Self::STEP);
        if len == 0 {
            return Ok(false);
        }
        self.buf.resize(len as usize, 0);
        self.file.read_exact_at(io, at, &mut self.buf)?;
        visit(at, &self.buf);
        self.index.advance(len, count_newlines(&self.buf));
        Ok(at + len < self.index.size)
    }
}

#[must_use]
pub fn count_newlines(bytes: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', bytes).count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use otworz_testkit::SimFile;

    #[test]
    fn checkpoints_match_the_reference() {
        let io = IoCtx::for_background_thread();
        let mut bytes = Vec::new();
        while bytes.len() < (7 << 19) {
            bytes.extend(vec![b'x'; bytes.len() % 97]);
            bytes.push(b'\n');
        }
        let size = bytes.len() as u64;
        let file = Arc::new(SimFile::new(&bytes).with_short_reads(100_003));
        let index = Arc::new(LineIndex::new(size));
        assert_eq!(index.checkpoint(1), None);
        let mut scan = LineScan::new(file, index.clone());
        while scan.step(&io).unwrap() {}
        assert!(index.is_complete());
        for offset in [0, 1, MIN_INTERVAL - 1, MIN_INTERVAL, size - 1, size] {
            let (at, newlines) = index.checkpoint(offset).unwrap();
            assert!(at <= offset && offset - at < MIN_INTERVAL);
            assert_eq!(newlines, count_newlines(&bytes[..at as usize]));
        }
        let lines = count_newlines(&bytes) + 1;
        assert_eq!(index.line_count(), Count::Exact(lines));
        // covers: FR-VIEW-7
        for line in [1, 2, lines / 3, lines / 2, lines - 1, lines] {
            let (at, newlines) = index.checkpoint_before_line(line).unwrap();
            assert_eq!(newlines, count_newlines(&bytes[..at as usize]));
            assert!(newlines < line);
            let block = &bytes[at as usize..(at + MIN_INTERVAL).min(size) as usize];
            assert!(newlines + count_newlines(block) + 1 >= line, "line {line}");
        }
        assert_eq!(index.checkpoint_before_line(lines + 1), None);
    }

    // covers: NFR-RES-2
    #[test]
    fn budget_holds_at_any_size() {
        for size in [
            0,
            1,
            10 << 20,
            (1 << 40) - 1,
            1 << 40,
            (1 << 40) + 1,
            16 << 40,
        ] {
            let i = LineIndex::new(size);
            assert!(size / i.interval <= MAX_CHECKPOINTS, "size {size}");
            assert!(i.interval.is_multiple_of(LineScan::STEP));
        }
    }

    #[test]
    fn a_failed_step_can_be_retried() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::new(b"a\nb\nc"));
        let index = Arc::new(LineIndex::new(5));
        let mut scan = LineScan::new(file.clone(), index.clone());
        file.truncate(2);
        assert!(scan.step(&io).is_err());
        assert_eq!(index.scanned(), 0);
        file.truncate(5);
        assert!(!scan.step(&io).unwrap());
        assert_eq!(index.line_count(), Count::Exact(3));
    }
}

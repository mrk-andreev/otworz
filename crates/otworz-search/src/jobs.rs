//! Background jobs: find the next match, and find all of them.

use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Release};
use std::sync::{Mutex, MutexGuard, PoisonError};

use otworz_text::IoCtx;
use otworz_text::snapshot::Snapshot;

use crate::{Hay, Needle, Scratch};

/// Positions kept by [`Matches`]; 1.6 MB. Further matches are only counted (FR-FIND-3).
pub const MAX_POSITIONS: usize = 100_000;

/// Match starts examined by one step.
const STEP: u64 = 1 << 20;

/// Bytes a regex may look at in one step, so that it ends soon even if each position
/// needs a look at up to [`crate::MAX_REGEX_MATCH`] bytes (NFR-RES-3).
const WORK: u64 = 16 << 20;

/// What [`FindAll`] has found so far. Shared with the UI.
///
/// Matches do not overlap: each one is the first after the end of the one before.
#[derive(Debug, Default)]
pub struct Matches {
    state: Mutex<State>,
    /// Copies of fields in `State` that the UI can poll without locking.
    count: AtomicU64,
    scanned: AtomicU64,
}

#[derive(Debug, Default)]
struct State {
    /// `(start, length)` of the first matches, in order.
    positions: Vec<(u64, u32)>,
    count: u64,
    /// Every match that starts before this has been counted.
    scanned: u64,
    complete: bool,
}

impl Matches {
    #[must_use]
    pub fn count(&self) -> u64 {
        self.count.load(Acquire)
    }

    #[must_use]
    pub fn scanned(&self) -> u64 {
        self.scanned.load(Acquire)
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.lock().complete
    }

    /// Whether the position of every match counted so far was kept.
    #[must_use]
    pub fn keeps_all(&self) -> bool {
        let s = self.lock();
        s.count == s.positions.len() as u64
    }

    /// 1-based number of the match that starts at `offset`, if its position was kept.
    #[must_use]
    pub fn ordinal(&self, offset: u64) -> Option<u64> {
        let s = self.lock();
        let i = s.positions.binary_search_by_key(&offset, |p| p.0).ok()?;
        Some(i as u64 + 1)
    }

    /// Answers a search from the positions kept. `None` means they are not enough, and
    /// [`FindOne`] has to look.
    #[must_use]
    pub fn find(&self, from: u64, direction: Direction) -> Option<Option<Found>> {
        let s = self.lock();
        let found = |i: usize, wrapped| {
            let (start, len) = *s.positions.get(i)?;
            let range = start..start + u64::from(len);
            Some(Some(Found { range, wrapped }))
        };
        if s.complete && s.count == 0 {
            return Some(None);
        }
        let kept = s.count == s.positions.len() as u64;
        let all_kept = s.complete && kept;
        match direction {
            Direction::Forward => {
                let i = s.positions.partition_point(|p| p.0 < from);
                if i < s.positions.len() {
                    found(i, false)
                } else if all_kept {
                    found(0, true)
                } else {
                    None
                }
            }
            Direction::Backward => {
                let i = s
                    .positions
                    .partition_point(|p| p.0 + u64::from(p.1) <= from);
                // After the last position kept there may be others, unless the scan has
                // passed `from`.
                let known = all_kept || i < s.positions.len() || (kept && s.scanned >= from);
                match i.checked_sub(1) {
                    Some(i) if known => found(i, false),
                    None if all_kept => found(s.positions.len() - 1, true),
                    _ => None,
                }
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts all matches from the start of the document to its end.
#[derive(Debug)]
pub struct FindAll {
    doc: Snapshot,
    /// Where the next match may start.
    at: u64,
    buf: Vec<u8>,
    scratch: Scratch,
    /// For each step.
    work: u64,
}

impl FindAll {
    #[must_use]
    pub fn new(doc: Snapshot) -> Self {
        Self {
            doc,
            at: 0,
            buf: Vec::new(),
            scratch: Scratch::default(),
            work: WORK,
        }
    }

    #[cfg(test)]
    fn with_work(self, work: u64) -> Self {
        Self { work, ..self }
    }

    /// Examines up to 1 MiB. Returns `false` once everything is counted. Pass the same
    /// `needle` and `matches` every time.
    pub fn step(&mut self, io: &IoCtx, needle: &Needle, matches: &Matches) -> io::Result<bool> {
        let size = self.doc.size();
        let stop = self.at.saturating_add(STEP).min(size);
        let base = self.at.saturating_sub(needle.look_around() as u64);
        let end = chunk_end(stop, needle, size);
        self.doc.read(io, base, end, &mut self.buf)?;
        let limit = (stop - base) as usize;
        let mut found = Vec::new();
        let (mut count, mut from, mut work) = (0, (self.at - base) as usize, self.work);
        let room = MAX_POSITIONS - matches.lock().positions.len();
        let mut paused = None;
        let hay = needle.hay(&self.buf, &mut self.scratch);
        loop {
            match needle.find_within(&hay, from, &mut work) {
                Ok(Some(m)) if m.start < limit => {
                    count += 1;
                    if found.len() < room {
                        found.push((base + m.start as u64, m.len() as u32));
                    }
                    from = m.end;
                }
                // The next step sees all of a match that starts after `stop`.
                Ok(_) => break,
                Err(at) => {
                    paused = Some(at).filter(|at| *at < limit);
                    break;
                }
            }
        }
        self.at = match paused {
            Some(at) => base + at as u64,
            // A match may end after `stop`, and the next one starts after it.
            None => stop.max(base + from as u64),
        };
        let complete = self.at >= size;

        let mut s = matches.lock();
        s.positions.extend(found);
        s.count += count;
        s.scanned = self.at;
        s.complete = complete;
        matches.count.store(s.count, Release);
        matches.scanned.store(s.scanned, Release);
        Ok(!complete)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The first match that starts at the position or after it.
    Forward,
    /// The last match that ends at the position or before it.
    Backward,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub range: Range<u64>,
    /// The search went past the end of the document and continued at the other end.
    pub wrapped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    More,
    Done(Option<Found>),
}

/// Looks for one match from any position, going around the end of the document once.
#[derive(Debug)]
pub struct FindOne {
    doc: Snapshot,
    direction: Direction,
    /// Match starts still to examine before and after going around.
    todo: Range<u64>,
    rest: Option<Range<u64>>,
    /// Backward only: matches must end here or before, until it goes around.
    end: u64,
    examined: u64,
    buf: Vec<u8>,
    scratch: Scratch,
    /// Backward only: where the step that ran out of work stopped in a block.
    paused: Option<Paused>,
    /// For each step.
    work: u64,
}

/// A block searched backward up to `from`, absolute positions.
#[derive(Debug)]
struct Paused {
    lo: u64,
    from: u64,
    last: Option<Range<u64>>,
}

impl FindOne {
    #[must_use]
    pub fn new(doc: Snapshot, from: u64, direction: Direction) -> Self {
        let size = doc.size();
        let from = from.min(size);
        let (todo, rest, end) = match direction {
            Direction::Forward => (from..size, 0..from, size),
            // A match that contains `from` starts before it but is found only after
            // going around, so then everything is examined.
            Direction::Backward => (0..from, 0..size, from),
        };
        Self {
            doc,
            direction,
            todo,
            rest: Some(rest),
            end,
            examined: 0,
            buf: Vec::new(),
            scratch: Scratch::default(),
            paused: None,
            work: WORK,
        }
    }

    #[cfg(test)]
    fn with_work(self, work: u64) -> Self {
        Self { work, ..self }
    }

    /// Nothing was found before the end of the document (or its start, backward).
    #[must_use]
    pub fn went_around(&self) -> bool {
        self.rest.is_none()
    }

    /// Match starts examined so far, in bytes.
    #[must_use]
    pub fn examined(&self) -> u64 {
        self.examined
    }

    /// Examines up to 1 MiB.
    pub fn step(&mut self, io: &IoCtx, needle: &Needle) -> io::Result<Step> {
        if self.todo.is_empty() {
            let Some(rest) = self.rest.take() else {
                return Ok(Step::Done(None));
            };
            self.todo = rest;
            self.end = self.doc.size();
            return Ok(Step::More);
        }
        let starts = match self.direction {
            Direction::Forward => {
                self.todo.start..self.todo.start.saturating_add(STEP).min(self.todo.end)
            }
            Direction::Backward => {
                self.todo.end.saturating_sub(STEP).max(self.todo.start)..self.todo.end
            }
        };
        // A regex decides by the whole file, so the bytes after `self.end` are read too.
        let base = starts.start.saturating_sub(needle.look_around() as u64);
        let end = chunk_end(starts.end, needle, self.doc.size());
        self.doc.read(io, base, end, &mut self.buf)?;
        let skip = (starts.start - base) as usize;
        let limit = (starts.end - base) as usize;
        let mut work = self.work;
        let hay = needle.hay(&self.buf, &mut self.scratch);
        let found = match self.direction {
            Direction::Forward => match needle.find_within(&hay, skip, &mut work) {
                Ok(found) => Ok(found.filter(|m| m.start < limit)),
                Err(at) => Err(Pause::At(at.min(limit))),
            },
            Direction::Backward => {
                let last = LastMatch {
                    needle,
                    hay: &hay,
                    base,
                    starts: skip..limit,
                    till: (self.end - base) as usize,
                    paused: self.paused.take(),
                };
                last.search(&mut work)
            }
        };
        let reached = match found {
            Ok(Some(m)) => {
                let at = |i: usize| base + i as u64;
                return Ok(Step::Done(Some(Found {
                    range: at(m.start)..at(m.end),
                    wrapped: self.rest.is_none(),
                })));
            }
            Ok(None) => None,
            Err(Pause::At(at)) => Some(base + at as u64),
            Err(Pause::Block(paused)) => {
                let hi = paused.hi;
                self.paused = Some(paused.into());
                Some(base + hi as u64)
            }
        };
        let before = self.todo.clone();
        match (self.direction, reached) {
            (Direction::Forward, at) => self.todo.start = at.unwrap_or(starts.end),
            (Direction::Backward, at) => self.todo.end = at.unwrap_or(starts.start),
        }
        self.examined += (before.end - before.start) - (self.todo.end - self.todo.start);
        Ok(Step::More)
    }
}

/// The end of the bytes needed to decide every match that starts before `stop`.
fn chunk_end(stop: u64, needle: &Needle, end: u64) -> u64 {
    stop.saturating_add(needle.reach() as u64 - 1).min(end)
}

/// Why a step stopped without an answer, in positions of its bytes.
enum Pause {
    /// Forward, no match starts before this. Backward, the blocks from here on are done.
    At(usize),
    /// Backward, in the middle of a block.
    Block(BlockPause),
}

struct BlockPause {
    base: u64,
    /// The end of the block.
    hi: usize,
    lo: usize,
    from: usize,
    last: Option<Range<usize>>,
}

impl From<BlockPause> for Paused {
    fn from(p: BlockPause) -> Self {
        let at = |i: usize| p.base + i as u64;
        Self {
            lo: at(p.lo),
            from: at(p.from),
            last: p.last.map(|m| at(m.start)..at(m.end)),
        }
    }
}

/// Finds the last match that starts in `starts` and ends at `till` or before, which may
/// overlap an earlier one. It searches small blocks from the end, so that frequent
/// matches are found at once.
struct LastMatch<'a> {
    needle: &'a Needle,
    hay: &'a Hay<'a>,
    base: u64,
    starts: Range<usize>,
    till: usize,
    /// Where an earlier step stopped in the last block.
    paused: Option<Paused>,
}

impl LastMatch<'_> {
    fn search(self, work: &mut u64) -> Result<Option<Range<usize>>, Pause> {
        const BLOCK: usize = 4 << 10;
        let at = |abs: u64| (abs - self.base) as usize;
        let mut hi = self.starts.end;
        let mut paused = self.paused;
        while hi > self.starts.start {
            let (lo, mut from, mut last) = match paused.take() {
                Some(p) => (at(p.lo), at(p.from), p.last.map(|m| at(m.start)..at(m.end))),
                None => {
                    let lo = hi.saturating_sub(BLOCK).max(self.starts.start);
                    (lo, lo, None)
                }
            };
            let pause = |from, last| {
                Pause::Block(BlockPause {
                    base: self.base,
                    hi,
                    lo,
                    from,
                    last,
                })
            };
            let block = self
                .hay
                .until(self.hay.len().min(hi + self.needle.reach() - 1));
            loop {
                match self.needle.find_within(&block, from, work) {
                    Ok(Some(m)) if m.start < hi => {
                        from = m.start + 1;
                        if m.end <= self.till {
                            last = Some(m);
                        }
                    }
                    Ok(_) => break,
                    Err(at) if at < hi => return Err(pause(at, last)),
                    Err(_) => break,
                }
            }
            if last.is_some() {
                return Ok(last);
            }
            hi = lo;
            if *work == 0 && hi > self.starts.start {
                return Err(Pause::At(hi));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use otworz_testkit::SimFile;
    use otworz_text::charset::Charset;
    use proptest::prelude::*;

    fn run_all(doc: &Snapshot, needle: &Needle) -> Matches {
        let io = IoCtx::for_background_thread();
        let matches = Matches::default();
        let mut job = FindAll::new(doc.clone());
        while job.step(&io, needle, &matches).unwrap() {}
        matches
    }

    fn run_one(doc: &Snapshot, needle: &Needle, from: u64, direction: Direction) -> Option<Found> {
        let io = IoCtx::for_background_thread();
        let mut job = FindOne::new(doc.clone(), from, direction);
        loop {
            if let Step::Done(found) = job.step(&io, needle).unwrap() {
                return found;
            }
        }
    }

    /// Matches starting at every position, found the simple way.
    fn naive(needle: &Needle, bytes: &[u8]) -> Vec<Range<u64>> {
        (0..bytes.len())
            .filter_map(|i| {
                let m = needle.find(&bytes[i..bytes.len().min(i + needle.max_len())], 0)?;
                (m.start == 0).then(|| i as u64..(i + m.end) as u64)
            })
            .collect()
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(48))]

        /// Text made of few characters, so that matches are frequent, overlap, and
        /// cross the 1 MiB chunk boundary.
        // covers: FR-FIND-1, FR-FIND-3
        #[test]
        fn chunked_search_equals_a_naive_scan(
            edge in prop::collection::vec(prop::sample::select(vec!["a", "A", "b", "k", "\u{212a}", "я"]), 0..60),
            before in 0..80usize,
            text in prop::sample::select(vec!["a", "aa", "aba", "kk", "bяa", "aaaaaaa"]),
            ignore_case in any::<bool>(),
            at in prop::collection::vec(0..200u64, 4),
        ) {
            let step = STEP as usize;
            let mut bytes = vec![b'.'; step - before];
            bytes.extend(edge.concat().into_bytes());
            bytes.extend(b"..a");
            let needle = Needle::new(text, ignore_case, Charset::Utf8).unwrap();
            let doc = Snapshot::new(Arc::new(SimFile::new(&bytes).with_short_reads(300_007)));
            // Only the end of the file can match; do not scan the dots the slow way.
            let skip = step - before;
            let overlapping: Vec<_> = naive(&needle, &bytes[skip..])
                .into_iter()
                .map(|m| m.start + skip as u64..m.end + skip as u64)
                .collect();

            let matches = run_all(&doc, &needle);
            let mut expected: Vec<(u64, u32)> = Vec::new();
            let mut end = 0;
            for m in &overlapping {
                if m.start >= end {
                    expected.push((m.start, (m.end - m.start) as u32));
                    end = m.end;
                }
            }
            prop_assert!(matches.is_complete());
            prop_assert_eq!(matches.count(), expected.len() as u64);
            prop_assert_eq!(&matches.lock().positions, &expected);

            for at in at {
                let from = (bytes.len() as u64).saturating_sub(at);
                let next = overlapping.iter().find(|m| m.start >= from);
                let next = next.map(|m| (m, false)).or(overlapping.first().map(|m| (m, true)));
                let found = run_one(&doc, &needle, from, Direction::Forward);
                prop_assert_eq!(found, next.map(|(m, wrapped)| Found { range: m.clone(), wrapped }));

                let previous = overlapping.iter().rfind(|m| m.end <= from);
                let previous =
                    previous.map(|m| (m, false)).or(overlapping.last().map(|m| (m, true)));
                let found = run_one(&doc, &needle, from, Direction::Backward);
                prop_assert_eq!(found, previous.map(|(m, wrapped)| Found { range: m.clone(), wrapped }));
            }
        }
    }

    fn run_all_with(doc: &Snapshot, needle: &Needle, work: u64) -> Matches {
        let io = IoCtx::for_background_thread();
        let matches = Matches::default();
        let mut job = FindAll::new(doc.clone()).with_work(work);
        while job.step(&io, needle, &matches).unwrap() {}
        matches
    }

    fn run_one_with(
        doc: &Snapshot,
        needle: &Needle,
        from: u64,
        direction: Direction,
        work: u64,
    ) -> Option<Found> {
        let io = IoCtx::for_background_thread();
        let mut job = FindOne::new(doc.clone(), from, direction).with_work(work);
        loop {
            if let Step::Done(found) = job.step(&io, needle).unwrap() {
                return found;
            }
        }
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(64))]

        /// Regexes with look-around and matches longer than their cap, around the 1 MiB
        /// chunk boundary. Or with so little work for each step that the jobs often stop
        /// in the middle and go on, which makes boundaries everywhere.
        // covers: FR-FIND-2, FR-FIND-3, NFR-RES-3
        #[test]
        fn chunked_regex_search_equals_a_search_of_the_whole_text(
            edge in prop::collection::vec(
                prop::sample::select(vec!["a", "A", "b", "k", "\u{212a}", "я", " ", "\n", "\r\n"]),
                0..60,
            ),
            before in 0..80usize,
            pattern in prop::sample::select(vec![
                "a+", "a.*b", r"\ba\w*", "b$", "^a", "k+", "[aя]{2,}", r"a\s*b", r"\Bb",
                r"я\w",
            ]),
            ignore_case in any::<bool>(),
            charset in prop::sample::select(vec![Charset::Utf8, Charset::Windows1251]),
            cap in 2..12usize,
            work in prop::sample::select(vec![1, 7, 64, WORK]),
            at in prop::collection::vec(0..200u64, 4),
        ) {
            let dots = if work == WORK { STEP as usize - before } else { before };
            let mut bytes = vec![b'.'; dots];
            for piece in edge {
                // The Kelvin sign is not in Windows-1251: a byte without a character.
                bytes.extend(charset.encode(piece).map_or(vec![0x98], |b| b.into_owned()));
            }
            bytes.extend(b"..a");
            let needle = Needle::regex_with_cap(pattern, ignore_case, charset, cap).unwrap();
            let doc = Snapshot::new(Arc::new(SimFile::new(&bytes).with_short_reads(300_007)));
            // The match at each position, from a search that sees all of the text.
            let skip = dots.saturating_sub(1);
            let mut scratch = Scratch::default();
            let hay = needle.hay(&bytes, &mut scratch);
            let overlapping: Vec<Range<u64>> = (skip..bytes.len())
                .filter_map(|i| {
                    let found = needle.find_within(&hay, i, &mut u64::MAX.clone()).unwrap();
                    found.filter(|m| m.start == i)
                })
                .map(|m| m.start as u64..m.end as u64)
                .collect();

            let matches = run_all_with(&doc, &needle, work);
            let mut expected: Vec<(u64, u32)> = Vec::new();
            let mut end = 0;
            for m in &overlapping {
                if m.start >= end {
                    expected.push((m.start, (m.end - m.start) as u32));
                    end = m.end;
                }
            }
            prop_assert!(matches.is_complete());
            prop_assert_eq!(&matches.lock().positions, &expected);

            for at in at {
                let from = (bytes.len() as u64).saturating_sub(at);
                let next = overlapping.iter().find(|m| m.start >= from);
                let next = next.map(|m| (m, false)).or(overlapping.first().map(|m| (m, true)));
                let found = run_one_with(&doc, &needle, from, Direction::Forward, work);
                prop_assert_eq!(found, next.map(|(m, wrapped)| Found { range: m.clone(), wrapped }));

                let previous = overlapping.iter().rfind(|m| m.end <= from);
                let previous =
                    previous.map(|m| (m, false)).or(overlapping.last().map(|m| (m, true)));
                let found = run_one_with(&doc, &needle, from, Direction::Backward, work);
                prop_assert_eq!(found, previous.map(|(m, wrapped)| Found { range: m.clone(), wrapped }));
            }
        }
    }

    #[test]
    fn kept_positions_answer_like_a_search() {
        let bytes = "..ab....ab..ab...".as_bytes();
        let needle = Needle::new("ab", false, Charset::Utf8).unwrap();
        let doc = Snapshot::new(Arc::new(SimFile::new(bytes)));
        let matches = run_all(&doc, &needle);
        for from in 0..=bytes.len() as u64 {
            for direction in [Direction::Forward, Direction::Backward] {
                let found = run_one(&doc, &needle, from, direction);
                assert_eq!(
                    matches.find(from, direction),
                    Some(found),
                    "{from} {direction:?}"
                );
            }
        }
        assert_eq!(matches.ordinal(8), Some(2));
        assert_eq!(matches.ordinal(9), None);
        // Nothing is known before the scan starts.
        assert_eq!(Matches::default().find(0, Direction::Forward), None);
        assert_eq!(Matches::default().find(9, Direction::Backward), None);
    }

    // covers: FR-FIND-3, NFR-RES-2
    #[test]
    fn positions_are_capped_but_all_matches_are_counted() {
        let doc = Snapshot::new(Arc::new(SimFile::repeating(b"x\n", 1 << 20)));
        let needle = Needle::new("x", false, Charset::Utf8).unwrap();
        let matches = run_all(&doc, &needle);
        assert_eq!(matches.count(), 1 << 19);
        assert_eq!(matches.lock().positions.len(), MAX_POSITIONS);
        let last = 2 * MAX_POSITIONS as u64 - 2;
        assert!(matches.find(last, Direction::Forward).is_some());
        assert_eq!(matches.find(last + 1, Direction::Forward), None);
        assert_eq!(matches.find(1 << 20, Direction::Backward), None);
    }

    #[test]
    fn a_short_document_and_an_empty_one() {
        let needle = Needle::new("long text", true, Charset::Utf8).unwrap();
        for bytes in [b"".as_slice(), b"long"] {
            let doc = Snapshot::new(Arc::new(SimFile::new(bytes)));
            assert_eq!(run_all(&doc, &needle).count(), 0);
            for direction in [Direction::Forward, Direction::Backward] {
                assert_eq!(run_one(&doc, &needle, 2, direction), None);
            }
        }
    }

    /// The nearest match is found without reading the rest of a huge file.
    #[test]
    fn finding_one_reads_little() {
        let io = IoCtx::for_background_thread();
        let needle = Needle::new("info", true, Charset::Utf8).unwrap();
        for direction in [Direction::Forward, Direction::Backward] {
            let file = Arc::new(SimFile::repeating(b"2026-01-01 INFO served\n", 1 << 40));
            let mut job = FindOne::new(Snapshot::new(file.clone()), 1 << 39, direction);
            assert!(matches!(
                job.step(&io, &needle).unwrap(),
                Step::Done(Some(_))
            ));
            assert!(file.bytes_read() < 2 << 20);
        }
    }

    #[test]
    fn a_truncated_file_is_an_error_not_a_panic() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::repeating(b"abc\n", 4 << 20));
        let needle = Needle::new("zzz", false, Charset::Utf8).unwrap();
        let mut job = FindAll::new(Snapshot::new(file.clone()));
        let matches = Matches::default();
        assert!(job.step(&io, &needle, &matches).unwrap());
        file.truncate(100);
        let err = job.step(&io, &needle, &matches).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(!matches.is_complete());
    }
}

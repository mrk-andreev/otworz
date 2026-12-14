//! Replace All as a transform of the document (ADR-0028): one pass over a snapshot
//! keeps checkpoints, and a read of the output does the replacing again from the
//! checkpoint before it.
//!
//! The matches are those of [`FindAll`](crate::FindAll): each is the first that starts
//! at or after the end of the one before. Where a match starts, which match it is does
//! not depend on where the search started. So the search can go on from any point
//! between two matches, and every checkpoint is such a point.

use std::any::Any;
use std::io;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use otworz_text::IoCtx;
use otworz_text::MAX_OFFSET;
use otworz_text::line_index::count_newlines;
use otworz_text::snapshot::Snapshot;
use otworz_text::transform::Transform;

use crate::{Groups, Hay, Needle, Replacement, Scratch};

/// Input examined by one step of the pass.
const STEP: u64 = 1 << 20;
/// Work for one step, in bytes that a regex looks at (as for `FindAll`).
const WORK: u64 = 16 << 20;
/// Input read at a time when the output is computed again, at least.
const SEGMENT_STEP: u64 = 64 << 10;
/// Least distance between two checkpoints, in the input or in the output.
const INTERVAL: u64 = 64 << 10;
/// The most checkpoints. Past it, every other one goes and the interval doubles.
const MAX_CHECKPOINTS: usize = 1 << 16;
/// The longest that what replaces one match may be.
pub const MAX_EXPANSION: usize = 4 << 20;
/// Parts of the output between two checkpoints kept computed, for reads near each other.
const CACHED_SEGMENTS: usize = 4;

/// A point between two matches: where it is in the input and in the output, and the
/// newlines of the output before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Point {
    input: u64,
    output: u64,
    newlines: u64,
}

/// What the input turns into, in order.
enum Out<'a> {
    /// Bytes of the input from `at`, which stay as they are.
    Copy { at: u64, bytes: &'a [u8] },
    /// A match, which ends at `end` in the input.
    Match {
        hay: &'a Hay<'a>,
        found: Range<usize>,
        end: u64,
    },
}

/// Reads the input, and the memory for it.
#[derive(Debug, Default)]
struct Reader {
    buf: Vec<u8>,
    scratch: Scratch,
}

impl Reader {
    /// Goes through the input from `at`, a point between matches, to `stop` or a bit
    /// further if a match ends there, as a step of `FindAll` does. Passes each part to
    /// `out` in order, and returns the point it got to. That is before `stop` only if
    /// `work` ran out.
    fn walk(
        &mut self,
        io: &IoCtx,
        input: &Snapshot,
        needle: &Needle,
        Range {
            start: at,
            end: stop,
        }: Range<u64>,
        work: &mut u64,
        out: &mut dyn FnMut(Out<'_>) -> io::Result<()>,
    ) -> io::Result<u64> {
        let size = input.size();
        let stop = stop.min(size);
        let base = at.saturating_sub(needle.look_around() as u64);
        let end = stop.saturating_add(needle.reach() as u64 - 1).min(size);
        input.read(io, base, end, &mut self.buf)?;
        let limit = (stop - base) as usize;
        let hay = needle.hay(&self.buf, &mut self.scratch);
        let bytes = hay.bytes();
        let mut from = (at - base) as usize;
        let mut paused = None;
        loop {
            match needle.find_within(&hay, from, work) {
                Ok(Some(m)) if m.start < limit => {
                    if m.start > from {
                        let at = base + from as u64;
                        out(Out::Copy {
                            at,
                            bytes: &bytes[from..m.start],
                        })?;
                    }
                    let end = base + m.end as u64;
                    from = m.end;
                    out(Out::Match {
                        hay: &hay,
                        found: m,
                        end,
                    })?;
                }
                Ok(_) => break,
                Err(at) => {
                    paused = Some(at).filter(|at| *at < limit);
                    break;
                }
            }
        }
        // No match starts before `next`.
        let next = paused.unwrap_or(limit).max(from);
        if next > from {
            let at = base + from as u64;
            out(Out::Copy {
                at,
                bytes: &bytes[from..next],
            })?;
        }
        Ok(base + next as u64)
    }
}

/// The state of the pass that is not the input.
#[derive(Debug)]
struct Pass {
    point: Point,
    checkpoints: Vec<Point>,
    interval: u64,
    replaced: u64,
    expanded: Vec<u8>,
    groups: Groups,
}

impl Pass {
    fn out(&mut self, replacement: &Replacement, out: Out<'_>) -> io::Result<()> {
        match out {
            Out::Copy { at, bytes } => {
                debug_assert_eq!(at, self.point.input);
                let mut done = 0;
                while done < bytes.len() {
                    let n = (self.room() as usize).min(bytes.len() - done);
                    if n == 0 {
                        self.checkpoint();
                        continue;
                    }
                    let part = &bytes[done..done + n];
                    self.point.input += n as u64;
                    self.advance(part)?;
                    done += n;
                }
            }
            Out::Match { hay, found, end } => {
                if self.room() == 0 {
                    self.checkpoint();
                }
                let mut expanded = std::mem::take(&mut self.expanded);
                expanded.clear();
                replacement.expand(&mut self.groups, hay, found, &mut expanded);
                let result = if expanded.len() > MAX_EXPANSION {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "what replaces a match would be longer than 4 MiB",
                    ))
                } else {
                    self.point.input = end;
                    self.replaced += 1;
                    self.advance(&expanded)
                };
                self.expanded = expanded;
                result?;
            }
        }
        Ok(())
    }

    fn advance(&mut self, output: &[u8]) -> io::Result<()> {
        self.point.output += output.len() as u64;
        self.point.newlines += count_newlines(output);
        if self.point.output >= MAX_OFFSET {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "the result would be larger than a document can be",
            ));
        }
        Ok(())
    }

    /// How far the pass can go before the next checkpoint.
    fn room(&self) -> u64 {
        let last = self.checkpoints.last().copied().unwrap_or_default();
        let gone = (self.point.input - last.input).max(self.point.output - last.output);
        self.interval.saturating_sub(gone)
    }

    fn checkpoint(&mut self) {
        if self.checkpoints.len() >= MAX_CHECKPOINTS {
            let mut odd = false;
            self.checkpoints.retain(|_| {
                odd = !odd;
                odd
            });
            self.interval *= 2;
        }
        self.checkpoints.push(self.point);
    }
}

/// Builds a [`Replaced`]: replaces every match of a snapshot, one bounded step at a
/// time. The caller cancels it by not calling it again.
#[derive(Debug)]
pub struct ReplaceAll {
    input: Snapshot,
    replacement: Arc<Replacement>,
    reader: Reader,
    pass: Pass,
    work: u64,
}

impl ReplaceAll {
    #[must_use]
    pub fn new(input: Snapshot, replacement: Arc<Replacement>) -> Self {
        let interval = INTERVAL.max(input.size() / MAX_CHECKPOINTS as u64);
        let groups = replacement.groups();
        Self {
            input,
            replacement,
            reader: Reader::default(),
            pass: Pass {
                point: Point::default(),
                checkpoints: vec![Point::default()],
                interval,
                replaced: 0,
                expanded: Vec::new(),
                groups,
            },
            work: WORK,
        }
    }

    #[cfg(test)]
    fn with_work(self, work: u64) -> Self {
        Self { work, ..self }
    }

    /// Examines up to 1 MiB. Returns `false` once it is done. Fails if a part of the
    /// result is too long, or reading fails.
    pub fn step(&mut self, io: &IoCtx) -> io::Result<bool> {
        let at = self.pass.point.input;
        if at >= self.input.size() {
            return Ok(false);
        }
        let Self {
            input,
            replacement,
            reader,
            pass,
            work,
        } = self;
        let mut work = *work;
        let needle = replacement.needle().clone();
        reader.walk(io, input, &needle, at..at + STEP, &mut work, &mut |out| {
            pass.out(replacement, out)
        })?;
        Ok(self.pass.point.input < self.input.size())
    }

    /// The bytes of the input done.
    #[must_use]
    pub fn done(&self) -> u64 {
        self.pass.point.input
    }

    /// Matches replaced so far.
    #[must_use]
    pub fn replaced(&self) -> u64 {
        self.pass.replaced
    }

    /// The output, once [`step`](Self::step) has returned `false`.
    #[must_use]
    pub fn finish(self) -> Arc<Replaced> {
        debug_assert!(self.pass.point.input >= self.input.size());
        let Pass {
            point,
            checkpoints,
            replaced,
            ..
        } = self.pass;
        Arc::new(Replaced {
            input: self.input,
            replacement: self.replacement,
            checkpoints,
            len: point.output,
            newlines: point.newlines,
            replaced,
            cache: Mutex::default(),
        })
    }
}

/// The output of Replace All over a snapshot. Its bytes are computed when they are
/// read, from the checkpoint before them.
#[derive(Debug)]
pub struct Replaced {
    input: Snapshot,
    replacement: Arc<Replacement>,
    /// In order, the first at the start.
    checkpoints: Vec<Point>,
    len: u64,
    newlines: u64,
    replaced: u64,
    /// The output from a checkpoint to the next, by the number of the checkpoint.
    /// The last one used is last.
    cache: Mutex<Vec<(usize, Arc<Vec<u8>>)>>,
}

impl Replaced {
    #[must_use]
    pub fn replacement(&self) -> &Arc<Replacement> {
        &self.replacement
    }

    /// How many matches were replaced.
    #[must_use]
    pub fn replaced(&self) -> u64 {
        self.replaced
    }

    /// Where a position of the input is in the output: inside a match, at the start of
    /// what replaces it.
    pub fn output_of(&self, io: &IoCtx, input: u64) -> io::Result<u64> {
        let i = self.checkpoints.partition_point(|c| c.input <= input) - 1;
        let from = self.checkpoints[i];
        let (mut reader, mut groups) = (Reader::default(), self.replacement.groups());
        let needle = self.replacement.needle();
        let step = SEGMENT_STEP.max(needle.reach() as u64);
        let (mut at, mut output) = (from.input, from.output);
        let mut found = None;
        let mut expanded = Vec::new();
        while found.is_none() && at < self.input.size() {
            let mut work = u64::MAX;
            let stop = at.saturating_add(step);
            at = reader.walk(io, &self.input, needle, at..stop, &mut work, &mut |out| {
                match out {
                    _ if found.is_some() => {}
                    Out::Copy { at, bytes } => {
                        if input < at + bytes.len() as u64 {
                            found = Some(output + (input - at));
                        }
                        output += bytes.len() as u64;
                    }
                    Out::Match { hay, found: m, end } => {
                        if input < end {
                            found = Some(output);
                        }
                        expanded.clear();
                        self.replacement.expand(&mut groups, hay, m, &mut expanded);
                        output += expanded.len() as u64;
                    }
                }
                Ok(())
            })?;
        }
        Ok(found.unwrap_or(output).min(self.len))
    }

    /// The checkpoint that the output at `at` (< len) is computed from.
    fn segment_of(&self, at: u64) -> usize {
        self.checkpoints.partition_point(|c| c.output <= at) - 1
    }

    /// The output from checkpoint `i` to the next.
    fn segment(&self, io: &IoCtx, i: usize) -> io::Result<Arc<Vec<u8>>> {
        let lock = || self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = lock().iter().find(|(n, _)| *n == i) {
            return Ok(found.1.clone());
        }
        let from = self.checkpoints[i];
        let to = self.checkpoints.get(i + 1).map_or(self.len, |c| c.output);
        let want = (to - from.output) as usize;
        let mut output = Vec::with_capacity(want);
        let (mut reader, mut groups) = (Reader::default(), self.replacement.groups());
        let needle = self.replacement.needle();
        let step = SEGMENT_STEP.max(needle.reach() as u64);
        let mut at = from.input;
        while output.len() < want && at < self.input.size() {
            let mut work = u64::MAX;
            let stop = at.saturating_add(step);
            at = reader.walk(io, &self.input, needle, at..stop, &mut work, &mut |out| {
                match out {
                    Out::Copy { bytes, .. } => output.extend_from_slice(bytes),
                    Out::Match { hay, found, .. } => {
                        self.replacement
                            .expand(&mut groups, hay, found, &mut output);
                    }
                }
                Ok(())
            })?;
        }
        if output.len() < want {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        output.truncate(want);
        let output = Arc::new(output);
        let mut cache = lock();
        if cache.len() >= CACHED_SEGMENTS {
            cache.remove(0);
        }
        cache.push((i, output.clone()));
        Ok(output)
    }
}

impl Transform for Replaced {
    fn len(&self) -> u64 {
        self.len
    }

    fn read(&self, io: &IoCtx, start: u64, buf: &mut [u8]) -> io::Result<()> {
        if start.saturating_add(buf.len() as u64) > self.len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut done = 0;
        while done < buf.len() {
            let at = start + done as u64;
            let i = self.segment_of(at);
            let segment = self.segment(io, i)?;
            let skip = (at - self.checkpoints[i].output) as usize;
            let n = (segment.len() - skip).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&segment[skip..skip + n]);
            done += n;
        }
        Ok(())
    }

    fn newlines_before(&self, io: &IoCtx, at: u64) -> io::Result<u64> {
        if at >= self.len {
            return Ok(self.newlines);
        }
        let i = self.segment_of(at);
        let from = self.checkpoints[i];
        let segment = self.segment(io, i)?;
        let skip = (at - from.output) as usize;
        Ok(from.newlines + count_newlines(&segment[..skip]))
    }

    fn newline(&self, io: &IoCtx, n: u64) -> io::Result<Option<u64>> {
        if n == 0 || n > self.newlines {
            return Ok(None);
        }
        let mut i = self.checkpoints.partition_point(|c| c.newlines < n) - 1;
        while i < self.checkpoints.len() {
            let from = self.checkpoints[i];
            let segment = self.segment(io, i)?;
            let left = (n - from.newlines) as usize;
            if let Some(at) = memchr::memchr_iter(b'\n', &segment).nth(left - 1) {
                return Ok(Some(from.output + at as u64));
            }
            i += 1;
        }
        Ok(None)
    }

    fn input(&self) -> &Snapshot {
        &self.input
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use otworz_testkit::SimFile;
    use otworz_text::charset::Charset;
    use proptest::prelude::*;

    use super::*;

    /// What Replace All gives, from the whole text at once.
    fn replace_all(replacement: &Replacement, text: &[u8]) -> Vec<u8> {
        let needle = replacement.needle();
        let mut scratch = Scratch::default();
        let mut groups = replacement.groups();
        let hay = needle.hay(text, &mut scratch);
        let (mut out, mut at) = (Vec::new(), 0);
        while let Some(m) = needle.find_within(&hay, at, &mut u64::MAX.clone()).unwrap() {
            out.extend_from_slice(&text[at..m.start]);
            at = m.end;
            replacement.expand(&mut groups, &hay, m, &mut out);
        }
        out.extend_from_slice(&text[at..]);
        out
    }

    fn build(io: &IoCtx, text: &[u8], replacement: &Arc<Replacement>, work: u64) -> Arc<Replaced> {
        let snapshot = Snapshot::new(Arc::new(SimFile::new(text).with_short_reads(97)));
        let mut job = ReplaceAll::new(snapshot, replacement.clone()).with_work(work);
        while job.step(io).unwrap() {}
        job.finish()
    }

    fn text(max: usize) -> impl Strategy<Value = Vec<u8>> {
        let byte = prop_oneof![
            4 => Just(b'a'),
            2 => Just(b'b'),
            2 => Just(b'\n'),
            1 => Just(b'\r'),
            1 => Just(0xE9),
            1 => Just(0xFF),
            2 => any::<u8>(),
        ];
        prop::collection::vec(byte, 0..max)
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(48))]

        /// Reads anywhere give the bytes of replacing in the whole text, for long
        /// texts with checkpoints far apart and texts of a few checkpoints.
        // covers: FR-FIND-4
        #[test]
        fn the_output_is_what_replacing_in_the_whole_text_gives(
            unit in text(40),
            repeat in prop_oneof![Just(1_usize), Just(4000), Just(30_000)],
            pattern in prop::sample::select(vec![
                ("a", false), ("ab", false), ("\n", false),
                ("a+", true), (r"(a)(b)?", true), (r"\r?\n", true), (r"^b", true),
                (r"(?<x>\w)$", true), (r"b[^\n]*", true),
            ]),
            with in prop::sample::select(vec!["", "x", "\n\n", "[$0]", "${1}-$2", "$x$x"]),
            utf8 in any::<bool>(),
            work in prop_oneof![Just(1_u64), Just(WORK)],
            cap in prop_oneof![Just(8_usize), Just(crate::MAX_REGEX_MATCH)],
            reads in prop::collection::vec((any::<prop::sample::Index>(), 0..3000_usize), 10),
        ) {
            let io = IoCtx::for_background_thread();
            // A tiny work budget takes a step per match, which is slow for a long text.
            let text = unit.repeat(if work == WORK { repeat } else { 1 });
            let charset = if utf8 { Charset::Utf8 } else { Charset::Windows1251 };
            let (pattern, regex) = pattern;
            let needle = Arc::new(if regex {
                Needle::regex_with_cap(pattern, false, charset, cap)
            } else {
                Needle::new(pattern, false, charset)
            }.unwrap());
            let Ok(replacement) = Replacement::new(with, needle) else {
                // No such group.
                return Ok(());
            };
            let replacement = Arc::new(replacement);
            let model = replace_all(&replacement, &text);
            let replaced = build(&io, &text, &replacement, work);
            prop_assert_eq!(replaced.len(), model.len() as u64);
            for (at, len) in reads {
                let at = at.index(model.len() + 1);
                let len = len.min(model.len() - at);
                let mut buf = vec![0; len];
                replaced.read(&io, at as u64, &mut buf).unwrap();
                prop_assert_eq!(&buf[..], &model[at..at + len]);
                let before = count_newlines(&model[..at]);
                prop_assert_eq!(replaced.newlines_before(&io, at as u64).unwrap(), before);
                let nth = memchr::memchr_iter(b'\n', &model).nth(before as usize);
                prop_assert_eq!(replaced.newline(&io, before + 1).unwrap(), nth.map(|i| i as u64));
            }
            prop_assert_eq!(replaced.newlines_before(&io, model.len() as u64).unwrap(), count_newlines(&model));
        }
    }

    // covers: FR-FIND-4
    #[test]
    fn checkpoints_stay_few_and_apart() {
        let io = IoCtx::for_background_thread();
        let needle = Arc::new(Needle::new("a", false, Charset::Utf8).unwrap());
        let replacement = Arc::new(Replacement::new("xyz", needle).unwrap());
        let size = 1 << 32;
        let file = Arc::new(SimFile::repeating(b"a\n", size));
        let mut job = ReplaceAll::new(Snapshot::new(file), replacement);
        // A few steps only: the interval is fixed by the size.
        for _ in 0..40 {
            job.step(&io).unwrap();
        }
        assert!(job.pass.interval >= size / MAX_CHECKPOINTS as u64);
        let apart = |w: &[Point]| (w[1].input - w[0].input).max(w[1].output - w[0].output);
        assert!(
            job.pass
                .checkpoints
                .windows(2)
                .all(|w| apart(w) >= INTERVAL)
        );
        assert_eq!(job.replaced(), job.done() / 2);

        // A small file whose output grows: checkpoints thin out.
        let mut pass = ReplaceAll::new(
            Snapshot::new(Arc::new(SimFile::new(b""))),
            job.replacement.clone(),
        )
        .pass;
        for _ in 0..3 * MAX_CHECKPOINTS {
            pass.point.output += INTERVAL;
            pass.checkpoint();
        }
        assert!(pass.checkpoints.len() <= MAX_CHECKPOINTS);
        assert!(pass.interval > INTERVAL);
    }

    // covers: FR-FIND-4
    #[test]
    fn a_too_long_replacement_stops_the_pass() {
        let io = IoCtx::for_background_thread();
        let needle = Arc::new(Needle::regex(r"a+", false, Charset::Utf8).unwrap());
        let many = "$0".repeat(16);
        let replacement = Arc::new(Replacement::new(&many, needle).unwrap());
        let text = vec![b'a'; 300 << 10];
        let snapshot = Snapshot::new(Arc::new(SimFile::new(&text)));
        let mut job = ReplaceAll::new(snapshot, replacement);
        let error = loop {
            match job.step(&io) {
                Ok(true) => {}
                Ok(false) => panic!("done"),
                Err(e) => break e,
            }
        };
        assert_eq!(
            error.to_string(),
            "what replaces a match would be longer than 4 MiB"
        );
    }
}

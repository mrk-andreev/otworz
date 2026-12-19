//! The document being edited: a piece tree over the original file, which is never
//! changed, and everything the user inserted (ADR-0004).

use std::io;
use std::ops::Range;
use std::sync::Arc;

use otworz_storage::{FileHandle, IoCtx};

use crate::cache::{CacheBudget, PageCache};
use crate::line_index::{Count, LineIndex, count_newlines};
use crate::snapshot::{AddLog, Run, Snapshot};
use crate::transform::{Transform, TransformRef, Transforms};
pub use crate::tree::Source;
use crate::tree::{MAX_OFFSET, Piece, Tree, UNKNOWN};

const PAGE_SIZE: usize = 64 << 10;
/// Inserted text is kept in memory for now, so there is a limit to it.
pub const MAX_ADDED: u64 = 256 << 20;

/// Where a part of the document is stored: in the original file, among the inserted
/// bytes, or in the output of a transform. A list of them describes any version
/// (ADR-0025, ADR-0028).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub source: Source,
    pub start: u64,
    pub len: u64,
}

pub(crate) fn parts_of(tree: &Tree) -> Vec<Part> {
    let mut parts = Vec::new();
    tree.for_each_in(0, tree.len(), &mut |piece, skip, len| {
        parts.push(Part {
            source: piece.source(),
            start: piece.start() + skip,
            len,
        });
    });
    parts
}

/// A version of the document to return to. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Version {
    tree: Tree,
    transforms: Transforms,
    number: u64,
}

impl Version {
    #[must_use]
    pub fn is_same(&self, other: &Self) -> bool {
        self.number == other.number
    }

    /// The parts of this version, in order (ADR-0025).
    #[must_use]
    pub fn parts(&self) -> Vec<Part> {
        parts_of(&self.tree)
    }

    /// The transforms that its parts name, by [`Source::Transformed`] (ADR-0028).
    #[must_use]
    pub fn transforms(&self) -> &[TransformRef] {
        self.transforms.as_slice()
    }

    /// Monotonic version identifier preserved across undo spill (FR-EDIT-2).
    #[must_use]
    pub fn number(&self) -> u64 {
        self.number
    }
}

/// Lives on a background thread.
#[derive(Debug)]
pub struct Document {
    original: Arc<dyn FileHandle>,
    added: Arc<AddLog>,
    /// Those of the current version.
    transforms: Transforms,
    /// For the next transform.
    next_id: u64,
    tree: Tree,
    /// Identifies the content. Counting newlines changes the tree, but not this.
    number: u64,
    last_number: u64,
    cache: PageCache,
    index: Arc<LineIndex>,
}

impl Document {
    #[must_use]
    pub fn new(original: Arc<dyn FileHandle>, budget: Arc<CacheBudget>) -> Self {
        let snapshot = Snapshot::new(original.clone());
        Self {
            cache: PageCache::new(original.clone(), PAGE_SIZE, budget),
            index: Arc::new(LineIndex::new(original.size())),
            added: Arc::default(),
            transforms: Transforms::default(),
            next_id: 0,
            tree: snapshot.into_tree(),
            number: 0,
            last_number: 0,
            original,
        }
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.tree.len()
    }

    /// Of the original file.
    #[must_use]
    pub fn index(&self) -> &Arc<LineIndex> {
        &self.index
    }

    #[must_use]
    pub fn original(&self) -> &Arc<dyn FileHandle> {
        &self.original
    }

    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot::of(
            self.original.clone(),
            self.added.clone(),
            self.transforms.clone(),
            self.tree.clone(),
        )
    }

    #[must_use]
    pub fn version(&self) -> Version {
        Version {
            tree: self.tree.clone(),
            transforms: self.transforms.clone(),
            number: self.number,
        }
    }

    pub fn restore(&mut self, version: &Version) {
        self.tree = version.tree.clone();
        self.transforms = version.transforms.clone();
        self.number = version.number;
    }

    /// Gives cached pages back.
    pub fn release_memory(&mut self) {
        self.cache.clear();
    }

    /// The bytes of `range`, which is clamped to the document.
    pub fn read(&mut self, io: &IoCtx, range: Range<u64>) -> io::Result<Vec<u8>> {
        let end = range.end.min(self.size());
        let mut out = Vec::with_capacity(end.saturating_sub(range.start) as usize);
        let mut result = Ok(());
        let (cache, added, transforms) = (&mut self.cache, &self.added, &self.transforms);
        self.tree
            .for_each_in(range.start, end, &mut |piece, skip, len| {
                let start = piece.start() + skip;
                match piece.source() {
                    _ if result.is_err() => {}
                    Source::Original => match cache.read(io, start..start + len) {
                        Ok(bytes) => out.extend(bytes),
                        Err(e) => result = Err(e),
                    },
                    Source::Added => added.with(start, len, |b| out.extend_from_slice(b)),
                    Source::Transformed(n) => {
                        let at = out.len();
                        out.resize(at + len as usize, 0);
                        result = transforms.get(n).read(io, start, &mut out[at..]);
                    }
                }
            });
        result.map(|()| out)
    }

    /// Where the bytes of `range` are stored.
    #[must_use]
    pub fn runs(&self, range: Range<u64>) -> Vec<Run> {
        let mut runs = Vec::new();
        let mut at = range.start;
        self.tree.for_each_in(
            range.start,
            range.end.min(self.size()),
            &mut |piece, skip, len| {
                let original = (piece.source() == Source::Original).then(|| piece.start() + skip);
                runs.push(Run { at, len, original });
                at += len;
            },
        );
        runs
    }

    /// The parts of the current version, in order (ADR-0025).
    #[must_use]
    pub fn parts(&self) -> Vec<Part> {
        self.version().parts()
    }

    /// Bytes inserted since the document was opened, including those that no version
    /// uses any more.
    #[must_use]
    pub fn inserted_len(&self) -> u64 {
        self.added.len()
    }

    /// The inserted bytes from `from` on.
    #[must_use]
    pub fn inserted_since(&self, from: u64) -> Vec<u8> {
        let len = self.added.len();
        if from >= len {
            return Vec::new();
        }
        self.added.with(from, len - from, <[u8]>::to_vec)
    }

    /// Puts back what was inserted into a document, before its parts are restored.
    /// Fails, and changes nothing, if something was inserted already.
    pub fn restore_inserted(&mut self, inserted: &[u8]) -> io::Result<()> {
        if self.added.len() > 0 {
            return Err(invalid("text was inserted already"));
        }
        if inserted.len() as u64 > MAX_ADDED {
            return Err(invalid("too much inserted text"));
        }
        self.added.append(inserted);
        Ok(())
    }

    /// A version made of `parts` of the file, of the inserted bytes and of
    /// `transforms`, without changing the document. Fails if a part lies outside its
    /// source.
    pub fn snapshot_of(
        &self,
        io: &IoCtx,
        parts: &[Part],
        transforms: &[TransformRef],
    ) -> io::Result<Snapshot> {
        let transforms = Transforms::of(transforms)?;
        let tree = self.tree_of(io, parts, &transforms)?;
        Ok(Snapshot::of(
            self.original.clone(),
            self.added.clone(),
            transforms,
            tree,
        ))
    }

    /// Reconstructs a saved [`Version`] from its serialized parts and transforms, used
    /// when reading spilled undo steps back from disk (FR-EDIT-2).
    pub fn version_from_parts(
        &self,
        io: &IoCtx,
        parts: &[Part],
        transforms: &[TransformRef],
        number: u64,
    ) -> io::Result<Version> {
        let transforms = Transforms::of(transforms)?;
        let tree = self.tree_of(io, parts, &transforms)?;
        Ok(Version {
            tree,
            transforms,
            number,
        })
    }

    /// Makes the document into the version that `parts` of the file, of the inserted
    /// bytes and of `transforms` describe, as a change. Fails, and changes nothing, if a
    /// part lies outside its source.
    pub fn restore_parts(
        &mut self,
        io: &IoCtx,
        parts: &[Part],
        transforms: &[TransformRef],
    ) -> io::Result<()> {
        let transforms = Transforms::of(transforms)?;
        self.tree = self.tree_of(io, parts, &transforms)?;
        self.transforms = transforms;
        self.last_number += 1;
        self.number = self.last_number;
        Ok(())
    }

    fn tree_of(&self, io: &IoCtx, parts: &[Part], transforms: &Transforms) -> io::Result<Tree> {
        for part in parts {
            let limit = match part.source {
                Source::Original => self.original.size(),
                Source::Added => self.added.len(),
                Source::Transformed(n) if usize::from(n) < transforms.len() => {
                    transforms.get(n).len().min(MAX_OFFSET)
                }
                Source::Transformed(_) => return Err(invalid("a part of no transform")),
            };
            if part.len == 0
                || part
                    .start
                    .checked_add(part.len)
                    .is_none_or(|end| end > limit)
            {
                return Err(invalid("a part lies outside the file"));
            }
        }
        let mut tree = Tree::new();
        let mut count = newline_counter(io, &self.original, &self.added, &self.index, transforms);
        for part in parts {
            let newlines = count(part.source, part.start, part.len);
            let piece = Piece::new(part.source, part.start, part.len, newlines);
            tree.insert(tree.len(), piece, &mut count);
        }
        Ok(tree)
    }

    /// Gives a transform its number among those of this document, so that it can be
    /// in a version made by [`restore_parts`](Self::restore_parts).
    pub fn new_transform(&mut self, transform: Arc<dyn Transform>) -> TransformRef {
        self.next_id += 1;
        TransformRef {
            id: self.next_id - 1,
            transform,
        }
    }

    /// Transforms made from now on have this number or a larger one.
    #[must_use]
    pub fn next_transform_id(&self) -> u64 {
        self.next_id
    }

    /// Makes the document into the output of `transform`, as a change, if it is still
    /// the version the transform was computed from. Returns whether it did. Fails, and
    /// changes nothing, if the output is too large.
    pub fn apply_transform(
        &mut self,
        io: &IoCtx,
        from: &Version,
        transform: Arc<dyn Transform>,
    ) -> io::Result<bool> {
        if !self.version().is_same(from) {
            return Ok(false);
        }
        let len = transform.len();
        if len >= MAX_OFFSET {
            return Err(too_large());
        }
        let newlines = transform.newlines_before(io, len)?;
        let transform = self.new_transform(transform);
        let mut tree = Tree::new();
        let piece = Piece::new(Source::Transformed(0), 0, len, newlines);
        tree.insert(0, piece, &mut |_, _, _| UNKNOWN);
        self.tree = tree;
        self.transforms = Transforms::of(&[transform])?;
        self.last_number += 1;
        self.number = self.last_number;
        Ok(true)
    }

    /// Replaces `range` by `bytes`. Fails only if too much has been inserted, and then
    /// changes nothing.
    pub fn replace(&mut self, io: &IoCtx, range: Range<u64>, bytes: &[u8]) -> io::Result<()> {
        if self.added.len() + bytes.len() as u64 > MAX_ADDED {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "too much text inserted since the file was opened",
            ));
        }
        self.last_number += 1;
        self.number = self.last_number;
        let mut count = newline_counter(
            io,
            &self.original,
            &self.added,
            &self.index,
            &self.transforms,
        );
        self.tree.delete(range.start, range.end, &mut count);
        if !bytes.is_empty() {
            let start = self.added.append(bytes);
            let (len, newlines) = (bytes.len() as u64, count_newlines(bytes));
            let piece = Piece::new(Source::Added, start, len, newlines);
            self.tree.insert(range.start, piece, &mut count);
        }
        Ok(())
    }

    /// Newlines before `offset`, extrapolated if the index has not got there yet.
    pub fn newlines_before(&mut self, io: &IoCtx, offset: u64) -> Count {
        self.use_index(io);
        let mut count = newline_counter(
            io,
            &self.original,
            &self.added,
            &self.index,
            &self.transforms,
        );
        match self.tree.newlines_before(offset, &mut count) {
            UNKNOWN => match self.index.estimate(offset) {
                // Never claim an extrapolated number is exact.
                Count::Exact(n) | Count::Estimate(n) => Count::Estimate(n),
            },
            n => Count::Exact(n),
        }
    }

    /// The first byte of a 1-based line. `None` if there is no such line, or if the index
    /// has not got there yet.
    pub fn line_start(&mut self, io: &IoCtx, line: u64) -> io::Result<Option<u64>> {
        let Some(n) = line.checked_sub(1).filter(|n| *n > 0) else {
            return Ok(Some(0));
        };
        self.use_index(io);
        let mut count = newline_counter(
            io,
            &self.original,
            &self.added,
            &self.index,
            &self.transforms,
        );
        let Some((piece, at, nth)) = self.tree.find_newline(n, &mut count) else {
            return Ok(None);
        };
        let newline = match piece.source() {
            Source::Added => self.added.with(piece.start(), piece.len(), |bytes| {
                let mut newlines = memchr::memchr_iter(b'\n', bytes);
                newlines.nth(nth as usize - 1).map(|i| i as u64)
            }),
            Source::Original => {
                let before = original_newlines(io, &self.original, &self.index, piece.start());
                let Some(before) = before else {
                    return Ok(None);
                };
                let end = piece.start() + piece.len();
                let line_end = self.original_newline(io, before + nth)?;
                line_end.filter(|at| *at < end).map(|at| at - piece.start())
            }
            Source::Transformed(t) => {
                let transform = self.transforms.get(t);
                let before = transform.newlines_before(io, piece.start())?;
                let end = piece.start() + piece.len();
                let line_end = transform.newline(io, before + nth)?;
                line_end.filter(|at| *at < end).map(|at| at - piece.start())
            }
        };
        Ok(newline.map(|i| at + i + 1))
    }

    /// The offset in the original file of its `n`th newline (from 1), if scanned.
    fn original_newline(&self, io: &IoCtx, n: u64) -> io::Result<Option<u64>> {
        let Some((mut at, newlines)) = self.index.checkpoint_before_line(n + 1) else {
            return Ok(None);
        };
        let mut left = n - newlines;
        let mut buf = Vec::new();
        while at < self.original.size() {
            let len = (self.original.size() - at).min(1 << 20);
            buf.resize(len as usize, 0);
            self.original.read_exact_at(io, at, &mut buf)?;
            let in_chunk = count_newlines(&buf);
            if in_chunk >= left {
                let nth = memchr::memchr_iter(b'\n', &buf).nth(left as usize - 1);
                return Ok(nth.map(|i| at + i as u64));
            }
            left -= in_chunk;
            at += len;
        }
        Ok(None)
    }

    /// Once the whole file is scanned, every piece can know its newlines.
    fn use_index(&mut self, io: &IoCtx) {
        if self.index.is_complete() && self.tree.summary().newlines == UNKNOWN {
            let mut count = newline_counter(
                io,
                &self.original,
                &self.added,
                &self.index,
                &self.transforms,
            );
            self.tree.count_unknown(&mut count);
        }
    }
}

/// Counts newlines in a part of a source, or returns [`UNKNOWN`].
fn newline_counter<'a>(
    io: &'a IoCtx,
    original: &'a Arc<dyn FileHandle>,
    added: &'a AddLog,
    index: &'a LineIndex,
    transforms: &'a Transforms,
) -> impl FnMut(Source, u64, u64) -> u64 + use<'a> {
    move |source, start, len| match source {
        Source::Added => added.with(start, len, count_newlines),
        Source::Original => {
            let before = |at| original_newlines(io, original, index, at);
            match (before(start), before(start + len)) {
                (Some(from), Some(to)) => to - from,
                _ => UNKNOWN,
            }
        }
        Source::Transformed(n) => {
            let transform = transforms.get(n);
            let before = |at| transform.newlines_before(io, at).ok();
            match (before(start), before(start + len)) {
                (Some(from), Some(to)) => to - from,
                _ => UNKNOWN,
            }
        }
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        "the result would be larger than a document can be",
    )
}

/// Newlines in the original file before `at`, or `None` if that is not scanned yet or
/// cannot be read. Reads less than one checkpoint interval.
fn original_newlines(
    io: &IoCtx,
    original: &Arc<dyn FileHandle>,
    index: &LineIndex,
    at: u64,
) -> Option<u64> {
    if let Count::Exact(n) = index.estimate(at) {
        return Some(n);
    }
    let (mut from, mut newlines) = index.checkpoint(at)?;
    let mut buf = Vec::new();
    while from < at {
        buf.resize((at - from).min(1 << 20) as usize, 0);
        original.read_exact_at(io, from, &mut buf).ok()?;
        newlines += count_newlines(&buf);
        from += buf.len() as u64;
    }
    Some(newlines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otworz_testkit::SimFile;
    use proptest::prelude::*;

    use crate::line_index::LineScan;

    /// Every `x` becomes two newlines, and every newline goes. Computed in full, which
    /// is fine for a test.
    #[derive(Debug)]
    struct Doubled {
        input: Snapshot,
        out: Vec<u8>,
    }

    impl Doubled {
        fn new(io: &IoCtx, input: Snapshot) -> Arc<Self> {
            let mut bytes = Vec::new();
            input.read(io, 0, input.size(), &mut bytes).unwrap();
            Arc::new(Self {
                input,
                out: transformed(&bytes),
            })
        }
    }

    fn transformed(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for b in bytes {
            match b {
                b'x' => out.extend_from_slice(b"\n\n"),
                b'\n' => {}
                b => out.push(*b),
            }
        }
        out
    }

    impl Transform for Doubled {
        fn len(&self) -> u64 {
            self.out.len() as u64
        }
        fn read(&self, _: &IoCtx, start: u64, buf: &mut [u8]) -> io::Result<()> {
            let start = start as usize;
            buf.copy_from_slice(&self.out[start..start + buf.len()]);
            Ok(())
        }
        fn newlines_before(&self, _: &IoCtx, at: u64) -> io::Result<u64> {
            Ok(count_newlines(&self.out[..at as usize]))
        }
        fn newline(&self, _: &IoCtx, n: u64) -> io::Result<Option<u64>> {
            let mut newlines = memchr::memchr_iter(b'\n', &self.out);
            Ok(newlines.nth(n as usize - 1).map(|i| i as u64))
        }
        fn input(&self) -> &Snapshot {
            &self.input
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn text(max: usize) -> impl Strategy<Value = Vec<u8>> {
        let byte = prop_oneof![3 => Just(b'\n'), 2 => Just(b'\r'), 8 => any::<u8>()];
        prop::collection::vec(byte, 0..max)
    }

    #[derive(Clone, Debug)]
    enum Op {
        Replace(prop::sample::Index, usize, Vec<u8>),
        Remember,
        Restore(prop::sample::Index),
        Scan,
        Transform,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            12 => (any::<prop::sample::Index>(), 0..30_usize, text(12))
                .prop_map(|(at, len, bytes)| Op::Replace(at, len, bytes)),
            1 => (any::<prop::sample::Index>(), 0..900_usize, text(300))
                .prop_map(|(at, len, bytes)| Op::Replace(at, len, bytes)),
            1 => Just(Op::Remember),
            1 => any::<prop::sample::Index>().prop_map(Op::Restore),
            1 => Just(Op::Scan),
            1 => Just(Op::Transform),
        ]
    }

    /// The same transforms, made again in `doc` from what they were made from.
    fn rebuild(io: &IoCtx, doc: &mut Document, transforms: &[TransformRef]) -> Vec<TransformRef> {
        transforms
            .iter()
            .map(|t| {
                let input = t.transform.input();
                let inner = rebuild(io, doc, input.transforms());
                let again = doc.snapshot_of(io, &input.parts(), &inner).unwrap();
                doc.new_transform(Doubled::new(io, again))
            })
            .collect()
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(256))]
        // covers: FR-EDIT-1, FR-EDIT-2, FR-ENC-1, FR-SAVE-7, FR-FIND-4
        #[test]
        fn edits_match_the_reference(
            mut model in text(1000),
            ops in prop::collection::vec(op(), 1..120),
            reads in prop::collection::vec((any::<prop::sample::Index>(), 0..200_u64), 8),
        ) {
            let io = IoCtx::for_background_thread();
            let file = Arc::new(SimFile::new(&model).with_short_reads(97));
            let original = model.clone();
            let mut doc = Document::new(file.clone(), CacheBudget::new(1 << 20));
            let mut versions = vec![(doc.version(), doc.snapshot(), model.clone())];
            for op in ops {
                match op {
                    Op::Replace(at, len, bytes) => {
                        let start = at.index(model.len() + 1);
                        let end = (start + len).min(model.len());
                        doc.replace(&io, start as u64..end as u64, &bytes).unwrap();
                        model.splice(start..end, bytes);
                    }
                    Op::Remember => versions.push((doc.version(), doc.snapshot(), model.clone())),
                    Op::Restore(i) => {
                        let (version, _, bytes) = &versions[i.index(versions.len())];
                        doc.restore(version);
                        model.clone_from(bytes);
                    }
                    Op::Scan => {
                        LineScan::new(file.clone(), doc.index().clone()).step(&io).unwrap();
                    }
                    Op::Transform => {
                        let transform = Doubled::new(&io, doc.snapshot());
                        prop_assert!(doc.apply_transform(&io, &doc.version(), transform).unwrap());
                        model = transformed(&model);
                    }
                }
                prop_assert!(doc.tree.check_invariants().is_ok());
                prop_assert_eq!(doc.size(), model.len() as u64);
            }
            let version = doc.version();
            doc.newlines_before(&io, 0);
            prop_assert!(version.is_same(&doc.version()), "counting is not an edit");
            let size = model.len() as u64;
            prop_assert_eq!(&doc.read(&io, 0..size).unwrap(), &model);
            for (at, len) in &reads {
                let at = at.index(model.len() + 1) as u64;
                let part = doc.read(&io, at..at + len).unwrap();
                prop_assert_eq!(&part[..], &model[at as usize..(at + len).min(size) as usize]);
            }
            // The parts describe it: put back on the original, they give the same bytes
            // (ADR-0025).
            let mut again = Document::new(file.clone(), CacheBudget::new(1 << 20));
            again.restore_inserted(&doc.inserted_since(0)).unwrap();
            let transforms = rebuild(&io, &mut again, doc.version().transforms());
            again.restore_parts(&io, &doc.parts(), &transforms).unwrap();
            prop_assert!(again.tree.check_invariants().is_ok());
            prop_assert_eq!(&again.read(&io, 0..size).unwrap(), &model);
            prop_assert!(!again.version().is_same(&Document::new(file.clone(), CacheBudget::new(1)).version()));
            // Snapshots did not change.
            let mut buf = Vec::new();
            for (_, snapshot, bytes) in &versions {
                snapshot.read(&io, 0, snapshot.size(), &mut buf).unwrap();
                prop_assert_eq!(&buf, bytes);
            }
            // What in-place saving relies on.
            let mut end = 0;
            for run in doc.snapshot().runs() {
                if let Some(start) = run.original {
                    prop_assert!(start >= end);
                    end = start + run.len;
                    let (at, len) = (run.at as usize, run.len as usize);
                    prop_assert_eq!(&model[at..at + len], &original[start as usize..end as usize]);
                }
            }
            // Counts are right or unknown before the scan, and right after it.
            for scanned in [false, true] {
                if scanned {
                    LineScan::new(file.clone(), doc.index().clone()).step(&io).unwrap();
                }
                for (at, _) in &reads {
                    let at = at.index(model.len() + 1);
                    let expected = Count::Exact(count_newlines(&model[..at]));
                    let count = doc.newlines_before(&io, at as u64);
                    prop_assert!(count == expected || (!scanned && matches!(count, Count::Estimate(_))));
                }
                let newlines = memchr::memchr_iter(b'\n', &model).map(|i| i as u64 + 1);
                let starts: Vec<_> = std::iter::once(0).chain(newlines).collect();
                for (i, start) in starts.iter().enumerate() {
                    let found = doc.line_start(&io, i as u64 + 1).unwrap();
                    prop_assert!(found == Some(*start) || (!scanned && found.is_none()));
                }
                prop_assert_eq!(doc.line_start(&io, starts.len() as u64 + 1).unwrap(), None);
            }
        }
    }

    // covers: FR-EDIT-6
    #[test]
    fn editing_a_huge_file_reads_little() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::repeating(b"line\n", 1 << 40));
        let mut doc = Document::new(file.clone(), CacheBudget::new(1 << 20));
        doc.replace(&io, 1 << 39..(1 << 39) + (1 << 38), b"new")
            .unwrap();
        doc.replace(&io, 0..0, b"first\n").unwrap();
        assert_eq!(doc.size(), (1 << 40) - (1 << 38) + 9);
        assert_eq!(doc.read(&io, 0..8).unwrap(), b"first\nli");
        assert_eq!(doc.newlines_before(&io, 6), Count::Exact(1));
        assert!(file.bytes_read() < 1 << 20);
    }

    // covers: FR-SAVE-7
    #[test]
    fn parts_outside_their_source_are_refused() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::new(b"abc"));
        let mut doc = Document::new(file, CacheBudget::new(1 << 20));
        let part = |inserted, start, len| Part {
            source: if inserted {
                Source::Added
            } else {
                Source::Original
            },
            start,
            len,
        };
        doc.restore_inserted(b"xy").unwrap();
        let version = doc.version();
        let transformed = Part {
            source: Source::Transformed(0),
            start: 0,
            len: 1,
        };
        for bad in [
            part(false, 2, 2),
            part(true, 0, 3),
            part(false, 0, 0),
            part(false, u64::MAX, 2),
            transformed,
        ] {
            assert!(doc.restore_parts(&io, &[bad], &[]).is_err(), "{bad:?}");
            assert!(doc.snapshot_of(&io, &[bad], &[]).is_err(), "{bad:?}");
        }
        assert!(doc.version().is_same(&version), "nothing changed");
        let input = doc.snapshot_of(&io, &[part(false, 0, 2)], &[]).unwrap();
        let doubled = doc.new_transform(Doubled::new(&io, input));
        let parts = [
            part(true, 1, 1),
            part(false, 0, 3),
            transformed,
            part(true, 0, 1),
        ];
        doc.restore_parts(&io, &parts, &[doubled]).unwrap();
        assert_eq!(doc.read(&io, 0..9).unwrap(), b"yabcax");
        assert_eq!(doc.parts(), parts);
        assert_eq!(doc.inserted_since(1), b"y");
        assert!(doc.restore_inserted(b"").is_err(), "only once");
    }

    /// Each version names only its own transforms, so there is no limit to how many
    /// a document makes. On a small stack, because each transform holds the ones
    /// before it, and freeing them must not take a frame for each.
    // covers: FR-FIND-4
    #[test]
    fn transforms_can_follow_one_another_without_end() {
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(many_transforms)
            .unwrap()
            .join()
            .unwrap();
    }

    fn many_transforms() {
        let io = IoCtx::for_background_thread();
        let mut model = b"ax\nb".to_vec();
        let mut doc = Document::new(Arc::new(SimFile::new(&model)), CacheBudget::new(1 << 20));
        for i in 0..3000 {
            let transform = Doubled::new(&io, doc.snapshot());
            assert!(doc.apply_transform(&io, &doc.version(), transform).unwrap());
            model = transformed(&model);
            let at = i % (model.len() + 1);
            doc.replace(&io, at as u64..at as u64, b"xy").unwrap();
            model.splice(at..at, *b"xy");
        }
        assert_eq!(doc.read(&io, 0..doc.size()).unwrap(), model);
        assert_eq!(doc.version().transforms().len(), 1);
        assert_eq!(doc.next_transform_id(), 3000);
        let newlines = count_newlines(&model);
        assert_eq!(doc.newlines_before(&io, doc.size()), Count::Exact(newlines));
    }

    #[test]
    fn too_much_inserted_text_is_refused() {
        let io = IoCtx::for_background_thread();
        let mut doc = Document::new(Arc::new(SimFile::new(b"ab")), CacheBudget::new(1 << 20));
        let huge = vec![b'x'; MAX_ADDED as usize];
        doc.replace(&io, 1..1, &huge).unwrap();
        assert!(doc.replace(&io, 0..2, b"y").is_err());
        assert_eq!(doc.size(), MAX_ADDED + 2);
        doc.replace(&io, 0..5, b"").unwrap();
    }
}

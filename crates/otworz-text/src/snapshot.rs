//! Immutable views of the document, for jobs that read all of it while the user goes on
//! editing (docs/architecture.md §4.3).

use std::io;
use std::sync::{Arc, PoisonError, RwLock};

use otworz_storage::{FileHandle, IoCtx};

use crate::document::{Part, parts_of};
use crate::transform::{TransformRef, Transforms};
use crate::tree::{Piece, Source, Tree};

/// Everything the user has inserted, in the order it was typed. Only ever appended to,
/// so snapshots can share it.
#[derive(Debug, Default)]
pub(crate) struct AddLog(RwLock<Vec<u8>>);

impl AddLog {
    pub fn len(&self) -> u64 {
        self.0.read().unwrap_or_else(PoisonError::into_inner).len() as u64
    }

    /// Returns where the bytes start.
    pub fn append(&self, bytes: &[u8]) -> u64 {
        let mut log = self.0.write().unwrap_or_else(PoisonError::into_inner);
        let start = log.len() as u64;
        log.extend_from_slice(bytes);
        start
    }

    pub fn with<R>(&self, start: u64, len: u64, f: impl FnOnce(&[u8]) -> R) -> R {
        let log = self.0.read().unwrap_or_else(PoisonError::into_inner);
        f(&log[start as usize..(start + len) as usize])
    }
}

/// A run of bytes of a snapshot and where they are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// Where the run starts in the snapshot.
    pub at: u64,
    pub len: u64,
    /// Where it starts in the original file, or `None` if it was inserted.
    pub original: Option<u64>,
}

/// Cheap to clone. Reads bypass the page cache, so that a scan does not evict the pages
/// being viewed.
///
/// Dropping the last clone closes the file, which can block, so clones belong on
/// background threads.
#[derive(Clone, Debug)]
pub struct Snapshot {
    original: Arc<dyn FileHandle>,
    added: Arc<AddLog>,
    transforms: Transforms,
    tree: Tree,
}

impl Snapshot {
    /// An unedited file.
    #[must_use]
    pub fn new(original: Arc<dyn FileHandle>) -> Self {
        let mut tree = Tree::new();
        let all = Piece::new(Source::Original, 0, original.size(), crate::tree::UNKNOWN);
        tree.insert(0, all, &mut |_, _, _| crate::tree::UNKNOWN);
        Self::of(original, Arc::default(), Transforms::default(), tree)
    }

    pub(crate) fn of(
        original: Arc<dyn FileHandle>,
        added: Arc<AddLog>,
        transforms: Transforms,
        tree: Tree,
    ) -> Self {
        Self {
            original,
            added,
            transforms,
            tree,
        }
    }

    /// The file that it reads from.
    #[must_use]
    pub fn original(&self) -> &Arc<dyn FileHandle> {
        &self.original
    }

    pub(crate) fn into_tree(self) -> Tree {
        self.tree
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.tree.len()
    }

    /// Replaces the content of `buf` with the bytes of `from..to`.
    pub fn read(&self, io: &IoCtx, from: u64, to: u64, buf: &mut Vec<u8>) -> io::Result<()> {
        buf.resize(to.saturating_sub(from) as usize, 0);
        let mut done = 0;
        let mut result = Ok(());
        self.tree.for_each_in(from, to, &mut |piece, skip, len| {
            if result.is_err() {
                return;
            }
            let part = &mut buf[done..done + len as usize];
            done += len as usize;
            let start = piece.start() + skip;
            match piece.source() {
                Source::Original => result = self.original.read_exact_at(io, start, part),
                Source::Added => self.added.with(start, len, |b| part.copy_from_slice(b)),
                Source::Transformed(n) => {
                    result = self.transforms.get(n).read(io, start, part);
                }
            }
        });
        result?;
        if done < buf.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// Where its bytes are stored, in order (ADR-0025).
    #[must_use]
    pub fn parts(&self) -> Vec<Part> {
        parts_of(&self.tree)
    }

    /// For freeing a chain of transforms without a stack frame for each.
    pub(crate) fn transform_list(&self) -> &Transforms {
        &self.transforms
    }

    /// The transforms that its parts name, by [`Source::Transformed`] (ADR-0028).
    #[must_use]
    pub fn transforms(&self) -> &[TransformRef] {
        self.transforms.as_slice()
    }

    /// Whether some of it is the output of a transform, which reads the original file
    /// all the way through (ADR-0028).
    #[must_use]
    pub fn is_transformed(&self) -> bool {
        let mut transformed = false;
        self.tree.for_each_in(0, self.size(), &mut |piece, _, _| {
            transformed |= matches!(piece.source(), Source::Transformed(_));
        });
        transformed
    }

    /// Where the bytes are stored, in order. The runs of the original file do not
    /// overlap there, and are in its order too.
    #[must_use]
    pub fn runs(&self) -> Vec<Run> {
        let mut runs = Vec::new();
        let mut at = 0;
        self.tree.for_each_in(0, self.size(), &mut |piece, _, len| {
            let original = (piece.source() == Source::Original).then(|| piece.start());
            runs.push(Run { at, len, original });
            at += len;
        });
        runs
    }
}

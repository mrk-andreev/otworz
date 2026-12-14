//! Pieces whose bytes are computed from an earlier version of the document, such as
//! the result of Replace All (ADR-0028). This crate only reads them: what computes them
//! lives in `otworz-search`.

use std::any::Any;
use std::fmt;
use std::io;
use std::sync::Arc;

use otworz_storage::IoCtx;

use crate::snapshot::Snapshot;
use crate::tree::MAX_TRANSFORMS;

/// The output of a transform: a byte sequence that is read, not stored.
pub trait Transform: fmt::Debug + Send + Sync {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `buf` with the bytes from `start`, which are all there.
    fn read(&self, io: &IoCtx, start: u64, buf: &mut [u8]) -> io::Result<()>;

    /// Newlines before `at`.
    fn newlines_before(&self, io: &IoCtx, at: u64) -> io::Result<u64>;

    /// Where the `n`th newline is (from 1), if there are that many.
    fn newline(&self, io: &IoCtx, n: u64) -> io::Result<Option<u64>>;

    /// What the output is computed from.
    fn input(&self) -> &Snapshot;

    /// So that the code that made it can describe it.
    fn as_any(&self) -> &dyn Any;
}

/// A transform, with a number that tells it from the others of its document.
#[derive(Clone, Debug)]
pub struct TransformRef {
    /// Later transforms of a document have larger ones.
    pub id: u64,
    pub transform: Arc<dyn Transform>,
}

/// The transforms that the pieces of one version name, by their place in the list.
/// Each version has its own: Replace All makes the whole document one piece of one
/// transform, so the list has one entry, however many came before. Those are reached
/// through its input instead.
#[derive(Clone, Debug, Default)]
pub(crate) struct Transforms(Arc<[TransformRef]>);

impl Transforms {
    /// Fails if there are more than pieces can name.
    pub fn of(refs: &[TransformRef]) -> io::Result<Self> {
        if refs.len() > MAX_TRANSFORMS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "more transforms than one version can have",
            ));
        }
        Ok(Self(refs.into()))
    }

    pub fn get(&self, n: u16) -> &Arc<dyn Transform> {
        &self.0[n as usize].transform
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn as_slice(&self) -> &[TransformRef] {
        &self.0
    }
}

/// Each transform holds its input, and the input the transforms before it. Freed the
/// ordinary way, a chain takes stack frames for each link, and a document may make any
/// number of transforms: 3000 overflowed a 2 MiB stack on Windows. So the last owner of
/// a list frees the chain behind it in a loop.
impl Drop for Transforms {
    fn drop(&mut self) {
        // Most lists are empty or shared with other versions: nothing to free here.
        if self.0.is_empty() || Arc::get_mut(&mut self.0).is_none() {
            return;
        }
        let mut pending = vec![std::mem::take(&mut self.0)];
        while let Some(mut refs) = pending.pop() {
            if let Some(refs) = Arc::get_mut(&mut refs) {
                for r in refs.iter_mut() {
                    // A transform that is about to go: hold on to its input's list, so
                    // that freeing the transform stops there.
                    if Arc::get_mut(&mut r.transform).is_some() {
                        pending.push(r.transform.input().transform_list().0.clone());
                    }
                }
            }
            drop(refs);
        }
    }
}

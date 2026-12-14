//! Test support for Otworz crates: the `Vec<u8>` reference model, deterministic
//! generators and simulated storage with fault injection (docs/testing.md §5, §6).
//!
//! Only ever used as a dev-dependency (enforced by `cargo xtask check-deps`).

use std::io;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use otworz_storage::{FileHandle, IoCtx};
use proptest::test_runner::{Config, RngSeed};

/// The configuration of a property test: `cases` cases, from the seed in `SEED` or from
/// a new one each run. It prints `SEED=<n>`, which the test harness shows only for a
/// test that fails, so every failure says how to run it again: `SEED=<n> cargo test
/// <name>` (NFR-ENG-4, docs/testing.md §1).
#[must_use]
pub fn proptest_config(cases: u32) -> Config {
    let given = std::env::var("SEED")
        .ok()
        .and_then(|seed| seed.parse().ok());
    seeded(cases, given)
}

fn seeded(cases: u32, given: Option<u64>) -> Config {
    let seed = given.unwrap_or_else(|| {
        use std::hash::BuildHasher;
        // Random keys, from the system, for each `RandomState`.
        std::hash::RandomState::new().hash_one(0_u8)
    });
    println!("SEED={seed}");
    Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        ..Config::default()
    }
}

/// An in-memory file made of `pattern` repeated up to `size` bytes, so a 1 TB file
/// costs nothing. Counts bytes read and can shrink after it was opened.
#[derive(Debug)]
pub struct SimFile {
    pattern: Vec<u8>,
    size: u64,
    /// Bytes that can still be read; lower than `size` after [`SimFile::truncate`].
    readable: AtomicU64,
    max_read: usize,
    bytes_read: AtomicU64,
}

impl SimFile {
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        Self::repeating(bytes, bytes.len() as u64)
    }

    #[must_use]
    pub fn repeating(pattern: &[u8], size: u64) -> Self {
        assert!(size == 0 || !pattern.is_empty(), "empty pattern");
        Self {
            pattern: pattern.to_vec(),
            size,
            readable: AtomicU64::new(size),
            max_read: usize::MAX,
            bytes_read: AtomicU64::new(0),
        }
    }

    /// Makes every read return at most `max` bytes, as network filesystems may.
    #[must_use]
    pub fn with_short_reads(mut self, max: usize) -> Self {
        assert!(max > 0);
        self.max_read = max;
        self
    }

    /// Another process truncates the file. [`FileHandle::size`] does not change.
    pub fn truncate(&self, size: u64) {
        self.readable.store(size, Relaxed);
    }

    #[must_use]
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Relaxed)
    }
}

impl FileHandle for SimFile {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, _io: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.readable.load(Relaxed).saturating_sub(offset);
        let n = (buf.len().min(self.max_read) as u64).min(left) as usize;
        let p = self.pattern.len() as u64;
        for (i, b) in buf[..n].iter_mut().enumerate() {
            *b = self.pattern[((offset + i as u64) % p) as usize];
        }
        self.bytes_read.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// Faults for a [`SimDisk`] to show (docs/testing.md §5).
#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// The file cannot grow beyond this: a write past it stores what fits, then fails
    /// with `StorageFull`. Growing with `set_len` leaves a hole and still works, as on
    /// real filesystems.
    pub capacity: Option<u64>,
    /// The operation with this index (0 is the first write, `set_len` or sync) fails
    /// with this error and changes nothing.
    pub fail_at: Option<(usize, io::ErrorKind)>,
    /// Sequential writes store at most this many bytes each, as some network
    /// filesystems do.
    pub max_write: Option<usize>,
}

/// One file in memory that a save writes into, and that the document being saved may
/// read from at the same time, as an in-place save does. It remembers what was synced,
/// so a crash can be simulated as "everything since the last sync is lost".
#[derive(Clone, Debug)]
pub struct SimDisk(std::sync::Arc<std::sync::Mutex<DiskState>>);

#[derive(Debug)]
struct DiskState {
    bytes: Vec<u8>,
    durable: Vec<u8>,
    faults: Faults,
    ops: usize,
    /// Where sequential writes go.
    cursor: u64,
}

impl SimDisk {
    #[must_use]
    pub fn new(bytes: &[u8], faults: Faults) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(DiskState {
            bytes: bytes.to_vec(),
            durable: bytes.to_vec(),
            faults,
            ops: 0,
            cursor: 0,
        })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, DiskState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The content now.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        self.state().bytes.clone()
    }

    /// The content after a power loss now.
    #[must_use]
    pub fn after_crash(&self) -> Vec<u8> {
        self.state().durable.clone()
    }

    /// Writes, `set_len`s and syncs so far, failed ones included.
    #[must_use]
    pub fn operations(&self) -> usize {
        self.state().ops
    }

    /// The file opened for reading, with its size as it is now.
    #[must_use]
    pub fn reader(&self) -> SimDiskReader {
        let size = self.state().bytes.len() as u64;
        SimDiskReader {
            disk: self.clone(),
            size,
        }
    }
}

impl DiskState {
    /// Counts an operation, and fails it if that is planned.
    fn begin(&mut self) -> io::Result<()> {
        let op = self.ops;
        self.ops += 1;
        match self.faults.fail_at {
            Some((at, kind)) if at == op => Err(kind.into()),
            _ => Ok(()),
        }
    }

    /// Stores what fits of `bytes` at `offset`, and tells how much that was.
    fn store(&mut self, offset: u64, bytes: &[u8]) -> usize {
        let limit = self.faults.capacity.unwrap_or(u64::MAX);
        let fits = limit.saturating_sub(offset).min(bytes.len() as u64) as usize;
        let end = offset as usize + fits;
        if self.bytes.len() < end {
            self.bytes.resize(end, 0);
        }
        self.bytes[offset as usize..end].copy_from_slice(&bytes[..fits]);
        fits
    }
}

impl otworz_storage::save::Target for SimDisk {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.state();
        state.begin()?;
        if state.store(offset, bytes) < bytes.len() {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        let mut state = self.state();
        state.begin()?;
        state.bytes.resize(len as usize, 0);
        Ok(())
    }

    fn sync_all(&mut self) -> io::Result<()> {
        let mut state = self.state();
        state.begin()?;
        state.durable = state.bytes.clone();
        Ok(())
    }
}

impl io::Write for SimDisk {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self.state();
        state.begin()?;
        let len = bytes
            .len()
            .min(state.faults.max_write.unwrap_or(usize::MAX));
        let at = state.cursor;
        // A partial write is a success; the next one reports the full disk.
        let n = state.store(at, &bytes[..len]);
        if n == 0 && len > 0 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        state.cursor += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A [`SimDisk`] opened for reading: it sees every write at once.
#[derive(Debug)]
pub struct SimDiskReader {
    disk: SimDisk,
    size: u64,
}

impl FileHandle for SimDiskReader {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, _io: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let state = self.disk.state();
        let len = state.bytes.len() as u64;
        let start = offset.min(len) as usize;
        let n = buf.len().min(len as usize - start);
        buf[..n].copy_from_slice(&state.bytes[start..start + n]);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use proptest::strategy::{Strategy, ValueTree};
    use proptest::test_runner::TestRunner;

    use super::*;

    /// The first values a property test with this configuration sees.
    fn first_values(config: Config) -> Vec<u64> {
        let mut runner = TestRunner::new(config);
        let strategy = proptest::num::u64::ANY;
        (0..8)
            .map(|_| strategy.new_tree(&mut runner).unwrap().current())
            .collect()
    }

    // covers: NFR-ENG-4
    #[test]
    fn a_seed_gives_the_same_cases_again() {
        assert_eq!(
            first_values(seeded(5, Some(7))),
            first_values(seeded(5, Some(7)))
        );
        assert_ne!(
            first_values(seeded(5, Some(7))),
            first_values(seeded(5, Some(8)))
        );
        // Without one, each run has its own.
        assert_ne!(first_values(seeded(5, None)), first_values(seeded(5, None)));
        assert_eq!(seeded(5, None).cases, 5);
    }
}

//! Bounded page cache with CLOCK eviction (docs/architecture.md §4.2).

use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use otworz_storage::{FileHandle, IoCtx};

#[derive(Debug)]
struct Slot {
    page: u64,
    data: Box<[u8]>,
    referenced: bool,
}

/// Memory shared by the caches of all open files (docs/architecture.md §9).
#[derive(Debug)]
pub struct CacheBudget {
    total: usize,
    used: AtomicUsize,
}

impl CacheBudget {
    #[must_use]
    pub fn new(total: usize) -> Arc<Self> {
        Arc::new(Self {
            total,
            used: AtomicUsize::new(0),
        })
    }

    #[must_use]
    pub fn used(&self) -> usize {
        self.used.load(Relaxed)
    }

    fn reserve(&self, bytes: usize) -> bool {
        let grow = |used: usize| used.checked_add(bytes).filter(|sum| *sum <= self.total);
        self.used.try_update(Relaxed, Relaxed, grow).is_ok()
    }

    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Relaxed);
    }
}

/// Pages every cache may hold even if others have used up the budget. Enough for the
/// pages around a screen.
pub const MIN_PAGES: usize = 8;

/// Reads of one file through fixed-size pages. Holds [`MIN_PAGES`] pages, plus what it
/// gets from the shared budget.
#[derive(Debug)]
pub struct PageCache {
    file: Arc<dyn FileHandle>,
    page_size: usize,
    budget: Arc<CacheBudget>,
    reserved: usize,
    slots: Vec<Slot>,
    by_page: HashMap<u64, usize>,
    hand: usize,
}

impl PageCache {
    #[must_use]
    pub fn new(file: Arc<dyn FileHandle>, page_size: usize, budget: Arc<CacheBudget>) -> Self {
        assert!(page_size > 0, "page size must be positive");
        Self {
            file,
            page_size,
            budget,
            reserved: 0,
            slots: Vec::new(),
            by_page: HashMap::new(),
            hand: 0,
        }
    }

    #[must_use]
    pub fn resident_bytes(&self) -> usize {
        self.slots.iter().map(|s| s.data.len()).sum()
    }

    /// Gives all memory back, for a file that is not on the screen.
    pub fn clear(&mut self) {
        self.slots = Vec::new();
        self.by_page = HashMap::new();
        self.hand = 0;
        self.budget.release(std::mem::take(&mut self.reserved));
    }

    /// The bytes of `range`, which is clamped to the file size.
    pub fn read(&mut self, io: &IoCtx, range: Range<u64>) -> io::Result<Vec<u8>> {
        let end = range.end.min(self.file.size());
        let mut out = Vec::with_capacity(end.saturating_sub(range.start) as usize);
        let mut at = range.start;
        while at < end {
            let page = at / self.page_size as u64;
            let start = page * self.page_size as u64;
            let data = self.page(io, page)?;
            let take = &data[(at - start) as usize..data.len().min((end - start) as usize)];
            out.extend_from_slice(take);
            at += take.len() as u64;
        }
        Ok(out)
    }

    fn page(&mut self, io: &IoCtx, page: u64) -> io::Result<&[u8]> {
        if let Some(&i) = self.by_page.get(&page) {
            self.slots[i].referenced = true;
            return Ok(&self.slots[i].data);
        }
        let start = page * self.page_size as u64;
        let len = (self.file.size() - start).min(self.page_size as u64) as usize;
        let mut data = vec![0; len].into_boxed_slice();
        // A failed or short read leaves the cache unchanged.
        self.file.read_exact_at(io, start, &mut data)?;
        let slot = Slot {
            page,
            data,
            referenced: true,
        };
        let i = if self.slots.len() < MIN_PAGES || self.reserve_page() {
            self.slots.push(slot);
            self.slots.len() - 1
        } else {
            while std::mem::take(&mut self.slots[self.hand].referenced) {
                self.hand = (self.hand + 1) % self.slots.len();
            }
            let i = self.hand;
            self.hand = (i + 1) % self.slots.len();
            self.by_page.remove(&self.slots[i].page);
            self.slots[i] = slot;
            i
        };
        self.by_page.insert(page, i);
        Ok(&self.slots[i].data)
    }

    fn reserve_page(&mut self) -> bool {
        let reserved = self.budget.reserve(self.page_size);
        if reserved {
            self.reserved += self.page_size;
        }
        reserved
    }
}

impl Drop for PageCache {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otworz_testkit::SimFile;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(256))]
        /// Reads equal the reference bytes, and the budget holds, for any access order.
        #[test]
        fn matches_reference(
            bytes in prop::collection::vec(any::<u8>(), 0..2000),
            reads in prop::collection::vec((0..2100u64, 0..300u64), 1..40),
            page in 1..80usize,
            short in 1..50usize,
        ) {
            let io = IoCtx::for_background_thread();
            let file = Arc::new(SimFile::new(&bytes).with_short_reads(short));
            let budget = CacheBudget::new(page * 3);
            let mut cache = PageCache::new(file, page, budget);
            for (at, len) in reads {
                let lo = (at as usize).min(bytes.len());
                let hi = ((at + len) as usize).min(bytes.len());
                prop_assert_eq!(cache.read(&io, at..at + len).unwrap(), &bytes[lo..hi]);
                prop_assert!(cache.resident_bytes() <= page * (3 + MIN_PAGES));
            }
        }
    }

    #[test]
    fn truncated_file_is_an_error_and_is_not_cached() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::new(&[7; 100]));
        let mut cache = PageCache::new(file.clone(), 64, CacheBudget::new(1024));
        file.truncate(10);
        let err = cache.read(&io, 0..20).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(cache.resident_bytes(), 0);
        file.truncate(100);
        assert_eq!(cache.read(&io, 0..20).unwrap(), [7; 20]);
    }

    // covers: NFR-RES-2
    #[test]
    fn files_share_one_budget_and_give_it_back() {
        let io = IoCtx::for_background_thread();
        let bytes = [7; 100 * 64];
        let budget = CacheBudget::new(20 * 64);
        let open = || PageCache::new(Arc::new(SimFile::new(&bytes)), 64, budget.clone());
        let (mut a, mut b) = (open(), open());
        a.read(&io, 0..6400).unwrap();
        b.read(&io, 0..6400).unwrap();
        assert_eq!(a.resident_bytes(), (20 + MIN_PAGES) * 64);
        assert_eq!(b.resident_bytes(), MIN_PAGES * 64, "nothing left for it");
        a.clear();
        assert_eq!((a.resident_bytes(), budget.used()), (0, 0));
        assert_eq!(a.read(&io, 10..20).unwrap(), [7; 10]);
        b.read(&io, 0..6400).unwrap();
        assert_eq!(budget.used(), 20 * 64);
        drop(b);
        assert_eq!(budget.used(), 0);
    }

    // covers: NFR-RES-5
    #[test]
    fn memory_pressure_releases_cache_and_stays_within_budget() {
        let io = IoCtx::for_background_thread();
        let data: Vec<u8> = (0..128 * 64).map(|i| (i % 251) as u8).collect();
        let limit = 16 * 64;
        let budget = CacheBudget::new(limit);
        let mut caches: Vec<_> = (0..4)
            .map(|_| PageCache::new(Arc::new(SimFile::new(&data)), 64, budget.clone()))
            .collect();

        // Heavy churn across 4 files never exceeds the shared budget.
        for round in 0..8 {
            for (idx, cache) in caches.iter_mut().enumerate() {
                let start = ((round * 7 + idx * 13) % 100) as u64 * 64;
                let got = cache.read(&io, start..start + 256).unwrap();
                assert_eq!(got, &data[start as usize..start as usize + 256]);
                assert!(budget.used() <= limit);
            }
        }
        assert!(budget.used() > 0);

        // Simulated OS memory pressure: releasing memory drops all resident pages to 0.
        for cache in &mut caches {
            cache.clear();
            assert_eq!(cache.resident_bytes(), 0);
        }
        assert_eq!(budget.used(), 0);

        // Reads continue working cleanly after release.
        assert_eq!(caches[0].read(&io, 0..64).unwrap(), &data[0..64]);
        assert!(budget.used() <= limit);
    }
}

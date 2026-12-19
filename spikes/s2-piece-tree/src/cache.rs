//! Bounded page cache with CLOCK eviction (docs/architecture.md §4.2).

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

#[derive(Debug)]
struct Slot {
    page: u64,
    data: Arc<[u8]>,
    referenced: bool,
}

#[derive(Debug)]
pub struct PageCache {
    page_size: usize,
    capacity: usize,
    slots: Vec<Slot>,
    map: HashMap<u64, usize>,
    hand: usize,
    pub hits: u64,
    pub misses: u64,
}

impl PageCache {
    pub fn new(page_size: usize, budget_bytes: usize) -> Self {
        assert!(page_size.is_power_of_two());
        let capacity = (budget_bytes / page_size).max(1);
        Self {
            page_size,
            capacity,
            slots: Vec::with_capacity(capacity),
            map: HashMap::with_capacity(capacity),
            hand: 0,
            hits: 0,
            misses: 0,
        }
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    pub fn resident_bytes(&self) -> usize {
        self.slots.iter().map(|s| s.data.len()).sum()
    }

    /// Returns the page, loading it with `load` on a miss.
    pub fn get(
        &mut self,
        page: u64,
        load: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> io::Result<Arc<[u8]>> {
        if let Some(&i) = self.map.get(&page) {
            self.hits += 1;
            self.slots[i].referenced = true;
            return Ok(self.slots[i].data.clone());
        }
        self.misses += 1;
        let data: Arc<[u8]> = load()?.into();
        let slot = Slot { page, data: data.clone(), referenced: true };
        if self.slots.len() < self.capacity {
            self.map.insert(page, self.slots.len());
            self.slots.push(slot);
            return Ok(data);
        }
        while self.slots[self.hand].referenced {
            self.slots[self.hand].referenced = false;
            self.hand = (self.hand + 1) % self.capacity;
        }
        let i = self.hand;
        self.map.remove(&self.slots[i].page);
        self.slots[i] = slot;
        self.map.insert(page, i);
        self.hand = (i + 1) % self.capacity;
        Ok(data)
    }
}

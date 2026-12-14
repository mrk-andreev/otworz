//! Append-only store for inserted bytes. Chunks are reference-counted so that a
//! snapshot is a cheap clone; appending after a snapshot copies at most one chunk.

use std::sync::Arc;

pub const CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug, Default)]
pub struct AddLog {
    chunks: Vec<Arc<Vec<u8>>>,
    len: u64,
}

impl AddLog {
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends `bytes` and returns their start offset in the log.
    pub fn append(&mut self, mut bytes: &[u8]) -> u64 {
        let start = self.len;
        while !bytes.is_empty() {
            if self.chunks.last().is_none_or(|c| c.len() == CHUNK) {
                self.chunks.push(Arc::new(Vec::with_capacity(CHUNK)));
            }
            let last = Arc::make_mut(self.chunks.last_mut().expect("chunk was just ensured"));
            let n = (CHUNK - last.len()).min(bytes.len());
            last.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            self.len += n as u64;
        }
        start
    }

    /// Calls `f` with each contiguous slice of `[start, start + len)`.
    pub fn for_each_slice(&self, start: u64, len: u64, mut f: impl FnMut(&[u8])) {
        let (mut off, end) = (start, start + len);
        while off < end {
            let chunk = &self.chunks[(off / CHUNK as u64) as usize];
            let within = (off % CHUNK as u64) as usize;
            let n = ((end - off) as usize).min(chunk.len() - within);
            f(&chunk[within..within + n]);
            off += n as u64;
        }
    }

    pub fn read(&self, start: u64, buf: &mut [u8]) {
        let mut at = 0;
        self.for_each_slice(start, buf.len() as u64, |s| {
            buf[at..at + s.len()].copy_from_slice(s);
            at += s.len();
        });
    }

    pub fn count_newlines(&self, start: u64, len: u64) -> u64 {
        let mut n = 0;
        self.for_each_slice(start, len, |s| n += memchr::memchr_iter(b'\n', s).count() as u64);
        n
    }

    /// Heap bytes held (chunk capacity), counting shared chunks once per log.
    pub fn memory_bytes(&self) -> usize {
        self.chunks.iter().map(|c| c.capacity() + 40).sum::<usize>() + self.chunks.capacity() * 8
    }
}

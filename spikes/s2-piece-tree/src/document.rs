//! A document: piece tree + add log over an original source read through a shared
//! page cache.

use std::io;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use crate::add_log::AddLog;
use crate::cache::PageCache;
use crate::source::ByteSource;
use crate::tree::{Piece, Source, Tree, UNKNOWN};

fn newline_fn(add: &AddLog) -> impl Fn(Source, u64, u64) -> u64 + '_ {
    move |src, start, len| match src {
        Source::Added => add.count_newlines(start, len),
        // Original ranges are counted by the background line index, not here.
        Source::Original => UNKNOWN,
    }
}

pub struct Document {
    original: Arc<dyn ByteSource>,
    cache: Arc<Mutex<PageCache>>,
    tree: Tree,
    add: AddLog,
}

#[derive(Clone)]
pub struct Snapshot {
    original: Arc<dyn ByteSource>,
    cache: Arc<Mutex<PageCache>>,
    tree: Tree,
    add: AddLog,
}

impl Document {
    pub fn open(original: Arc<dyn ByteSource>, cache: Arc<Mutex<PageCache>>, fanout: usize) -> Self {
        let mut tree = Tree::new(fanout);
        let len = original.len();
        if len > 0 {
            tree.insert(0, Piece::new(Source::Original, 0, len, UNKNOWN), &|_, _, _| UNKNOWN);
        }
        Self { original, cache, tree, add: AddLog::default() }
    }

    pub fn len(&self) -> u64 {
        self.tree.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn add_log(&self) -> &AddLog {
        &self.add
    }

    pub fn insert(&mut self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let start = self.add.append(bytes);
        let nl = memchr::memchr_iter(b'\n', bytes).count() as u64;
        let piece = Piece::new(Source::Added, start, bytes.len() as u64, nl);
        let add = &self.add;
        self.tree.insert(offset, piece, &newline_fn(add));
    }

    pub fn delete(&mut self, range: Range<u64>) {
        let add = &self.add;
        self.tree.delete(range.start, range.end, &newline_fn(add));
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            original: self.original.clone(),
            cache: self.cache.clone(),
            tree: self.tree.clone(),
            add: self.add.clone(),
        }
    }
}

impl Snapshot {
    pub fn len(&self) -> u64 {
        self.tree.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// Newlines in the whole document, if every original range has been counted.
    pub fn newlines(&self) -> Option<u64> {
        Some(self.tree.summary().newlines).filter(|&n| n != UNKNOWN)
    }

    /// Reads `[offset, offset + buf.len())`, clamped to the document; returns bytes read.
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let end = (offset + buf.len() as u64).min(self.len());
        if offset >= end {
            return Ok(0);
        }
        let mut at = 0usize;
        let mut result = Ok(());
        self.tree.for_each_in(offset, end, &mut |piece, from, len| {
            if result.is_err() {
                return;
            }
            let dst = &mut buf[at..at + len as usize];
            match piece.source() {
                Source::Added => self.add.read(piece.start() + from, dst),
                Source::Original => result = self.read_original(piece.start() + from, dst),
            }
            at += len as usize;
        });
        result.map(|()| at)
    }

    pub fn to_vec(&self) -> io::Result<Vec<u8>> {
        let mut v = vec![0; self.len() as usize];
        let n = self.read(0, &mut v)?;
        v.truncate(n);
        Ok(v)
    }

    fn read_original(&self, offset: u64, dst: &mut [u8]) -> io::Result<()> {
        let mut cache = self.cache.lock().map_err(|_| io::Error::other("page cache poisoned"))?;
        let ps = cache.page_size() as u64;
        let mut done = 0usize;
        while done < dst.len() {
            let pos = offset + done as u64;
            let page = pos / ps;
            let data = cache.get(page, || load_page(&*self.original, page * ps, ps))?;
            let within = (pos - page * ps) as usize;
            let n = (dst.len() - done).min(data.len() - within);
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "original shrank"));
            }
            dst[done..done + n].copy_from_slice(&data[within..within + n]);
            done += n;
        }
        Ok(())
    }
}

fn load_page(src: &dyn ByteSource, offset: u64, page_size: u64) -> io::Result<Vec<u8>> {
    let len = page_size.min(src.len().saturating_sub(offset)) as usize;
    let mut v = vec![0; len];
    let mut got = 0;
    while got < len {
        match src.read_at(offset + got as u64, &mut v[got..])? {
            0 => break, // short file: caller sees a short page
            n => got += n,
        }
    }
    v.truncate(got);
    Ok(v)
}

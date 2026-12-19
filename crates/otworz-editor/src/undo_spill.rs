//! Bounded disk spill for undo history beyond the in-memory budget (FR-EDIT-2).
//!
//! When [`History`](crate::edit::History) grows past its in-memory step limit, the
//! oldest step is serialized to a temporary file in the system temp directory instead of
//! being discarded. When the user undoes back past the oldest in-memory step, steps are
//! popped back in LIFO order and reconstructed via [`Document::version_from_parts`].
//! All disk I/O takes `&IoCtx` so it never runs on the UI thread (NFR-RES-1).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use otworz_storage::IoCtx;
use otworz_text::charset::Charset;
use otworz_text::document::{Document, Part, Source, Version};
use otworz_text::transform::TransformRef;

use crate::edit::{Change, Kind, Selection, Step};

/// Maximum number of undo steps spilled to disk for one document.
const MAX_SPILLED_STEPS: usize = 50_000;
/// Maximum size of one document's undo spill file (128 MiB).
const MAX_SPILL_BYTES: u64 = 128 << 20;
/// Maximum single serialized step record (16 MiB).
const MAX_RECORD_BYTES: usize = 16 << 20;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
pub(crate) struct SpillLog {
    file: Option<(File, PathBuf)>,
    /// Start byte offset of each spilled step in `file` (LIFO stack).
    offsets: Vec<u64>,
    /// Current logical write offset in `file`.
    end: u64,
    /// Side-table of transforms referenced by spilled steps.
    transforms: Vec<TransformRef>,
}

impl Drop for SpillLog {
    fn drop(&mut self) {
        if let Some((file, path)) = self.file.take() {
            // Close the handle before unlinking (required on Windows).
            drop(file);
            let _ = fs::remove_file(path);
        }
    }
}

impl SpillLog {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.offsets.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    /// Spills one step to disk. Returns `Ok(false)` if the spill budget is exhausted.
    pub(crate) fn push(&mut self, _io: &IoCtx, step: &Step) -> io::Result<bool> {
        if self.offsets.len() >= MAX_SPILLED_STEPS || self.end >= MAX_SPILL_BYTES {
            return Ok(false);
        }
        let mut buf = Vec::with_capacity(256);
        self.encode_step(step, &mut buf);
        let Ok(len) = u32::try_from(buf.len()) else {
            return Ok(false);
        };
        if buf.len() > MAX_RECORD_BYTES
            || self.end.saturating_add(4 + buf.len() as u64) > MAX_SPILL_BYTES
        {
            return Ok(false);
        }
        let pos = self.end;
        let file = self.ensure_file()?;
        file.seek(SeekFrom::Start(pos))?;
        file.write_all(&len.to_le_bytes())?;
        file.write_all(&buf)?;
        self.offsets.push(pos);
        self.end = pos + 4 + buf.len() as u64;
        Ok(true)
    }

    /// Pops the most recently spilled step from disk.
    pub(crate) fn pop(&mut self, io: &IoCtx, doc: &Document) -> io::Result<Option<Step>> {
        let Some(offset) = self.offsets.pop() else {
            return Ok(None);
        };
        let Some((file, _)) = self.file.as_mut() else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(offset))?;
        let mut len_bytes = [0u8; 4];
        file.read_exact(&mut len_bytes)?;
        let len = u32::from_le_bytes(len_bytes) as usize;
        if len > MAX_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "undo spill record exceeds limit",
            ));
        }
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf)?;
        self.end = offset;
        let step = self.decode_step(io, doc, &buf)?;
        Ok(Some(step))
    }

    fn ensure_file(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            let pid = std::process::id();
            let dir = std::env::temp_dir();
            for _ in 0..32 {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let path = dir.join(format!("otworz-undo-{pid}-{id}.bin"));
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(file) => {
                        self.file = Some((file, path));
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        self.file
            .as_mut()
            .map(|(f, _)| f)
            .ok_or_else(|| io::Error::other("could not create undo spill file"))
    }

    fn intern_transform(&mut self, t: &TransformRef) -> u32 {
        let id = self.transforms.len() as u32;
        self.transforms.push(t.clone());
        id
    }

    fn encode_step(&mut self, step: &Step, out: &mut Vec<u8>) {
        out.push(match step.kind {
            Kind::Typing { after_space: false } => 0,
            Kind::Typing { after_space: true } => 1,
            Kind::Deleting => 2,
            Kind::Other => 3,
        });
        put_u32(out, step.changes.len() as u32);
        for c in &step.changes {
            put_u64(out, c.at);
            put_u64(out, c.old);
            put_u64(out, c.new);
        }
        self.encode_version(&step.before.0, out);
        put_selection(out, step.before.1);
        self.encode_version(&step.after.0, out);
        put_selection(out, step.after.1);
        put_u32(out, step.before_extra.len() as u32);
        for &s in &step.before_extra {
            put_selection(out, s);
        }
        put_u32(out, step.after_extra.len() as u32);
        for &s in &step.after_extra {
            put_selection(out, s);
        }
        match step.charset {
            None => out.push(0),
            Some((before, after)) => {
                out.push(1);
                out.push(charset_index(before));
                out.push(charset_index(after));
            }
        }
    }

    fn encode_version(&mut self, version: &Version, out: &mut Vec<u8>) {
        put_u64(out, version.number());
        let transforms = version.transforms();
        put_u32(out, transforms.len() as u32);
        for t in transforms {
            let id = self.intern_transform(t);
            put_u32(out, id);
        }
        let parts = version.parts();
        put_u32(out, parts.len() as u32);
        for p in parts {
            match p.source {
                Source::Original => out.push(0),
                Source::Added => out.push(1),
                Source::Transformed(idx) => {
                    out.push(2);
                    out.extend_from_slice(&idx.to_le_bytes());
                }
            }
            put_u64(out, p.start);
            put_u64(out, p.len);
        }
    }

    fn decode_step(&self, io: &IoCtx, doc: &Document, buf: &[u8]) -> io::Result<Step> {
        let mut r = Reader(buf);
        let kind = match r.u8()? {
            0 => Kind::Typing { after_space: false },
            1 => Kind::Typing { after_space: true },
            2 => Kind::Deleting,
            3 => Kind::Other,
            _ => return Err(corrupt()),
        };
        let change_count = r.u32()? as usize;
        let mut changes = Vec::with_capacity(change_count.min(1024));
        for _ in 0..change_count {
            changes.push(Change {
                at: r.u64()?,
                old: r.u64()?,
                new: r.u64()?,
            });
        }
        let before_ver = self.decode_version(io, doc, &mut r)?;
        let before_sel = r.selection()?;
        let after_ver = self.decode_version(io, doc, &mut r)?;
        let after_sel = r.selection()?;
        let before_extra_len = r.u32()? as usize;
        let mut before_extra = Vec::with_capacity(before_extra_len.min(1024));
        for _ in 0..before_extra_len {
            before_extra.push(r.selection()?);
        }
        let after_extra_len = r.u32()? as usize;
        let mut after_extra = Vec::with_capacity(after_extra_len.min(1024));
        for _ in 0..after_extra_len {
            after_extra.push(r.selection()?);
        }
        let charset = match r.u8()? {
            0 => None,
            1 => Some((charset_from_index(r.u8()?)?, charset_from_index(r.u8()?)?)),
            _ => return Err(corrupt()),
        };
        Ok(Step {
            kind,
            changes,
            before: (before_ver, before_sel),
            after: (after_ver, after_sel),
            before_extra,
            after_extra,
            charset,
        })
    }

    fn decode_version(
        &self,
        io: &IoCtx,
        doc: &Document,
        r: &mut Reader<'_>,
    ) -> io::Result<Version> {
        let number = r.u64()?;
        let t_count = r.u32()? as usize;
        let mut transforms = Vec::with_capacity(t_count.min(64));
        for _ in 0..t_count {
            let id = r.u32()? as usize;
            let t = self.transforms.get(id).ok_or_else(corrupt)?;
            transforms.push(t.clone());
        }
        let p_count = r.u32()? as usize;
        let mut parts = Vec::with_capacity(p_count.min(1024));
        for _ in 0..p_count {
            let source = match r.u8()? {
                0 => Source::Original,
                1 => Source::Added,
                2 => Source::Transformed(r.u16()?),
                _ => return Err(corrupt()),
            };
            parts.push(Part {
                source,
                start: r.u64()?,
                len: r.u64()?,
            });
        }
        doc.version_from_parts(io, &parts, &transforms, number)
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_selection(out: &mut Vec<u8>, s: Selection) {
    put_u64(out, s.anchor);
    put_u64(out, s.head);
}

fn charset_index(c: Charset) -> u8 {
    Charset::ALL.iter().position(|x| *x == c).unwrap_or(0) as u8
}

fn charset_from_index(idx: u8) -> io::Result<Charset> {
    Charset::ALL
        .get(usize::from(idx))
        .copied()
        .ok_or_else(corrupt)
}

fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "corrupt undo spill record")
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if self.0.len() < n {
            return Err(corrupt());
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> io::Result<u16> {
        let bytes: [u8; 2] = self.take(2)?.try_into().map_err(|_| corrupt())?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> io::Result<u32> {
        let bytes: [u8; 4] = self.take(4)?.try_into().map_err(|_| corrupt())?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> io::Result<u64> {
        let bytes: [u8; 8] = self.take(8)?.try_into().map_err(|_| corrupt())?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn selection(&mut self) -> io::Result<Selection> {
        Ok(Selection {
            anchor: self.u64()?,
            head: self.u64()?,
        })
    }
}

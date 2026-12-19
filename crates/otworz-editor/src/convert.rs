//! Lazy whole-file conversions for line endings and one-byte encodings (FR-ENC-8,
//! ADR-0035).
//!
//! Works like `ReplaceAll` (ADR-0028): scans an immutable [`Snapshot`] in bounded chunks,
//! keeping a bounded checkpoint table so output reads and newline queries touch only the
//! enclosing chunk and memory never grows with file size.

use std::any::Any;
use std::io;
use std::sync::Arc;

use otworz_storage::IoCtx;
use otworz_text::charset::Charset;
use otworz_text::snapshot::Snapshot;
use otworz_text::transform::Transform;

/// Input bytes processed per step.
const CHUNK: u64 = 64 << 10;
/// Maximum checkpoints kept per conversion (~512 KiB). When reached, the stride doubles.
const MAX_CHECKPOINTS: usize = 16_384;

/// A whole-file byte conversion requested by the user (FR-ENC-8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversion {
    /// Convert CRLF and lone CR to LF.
    ToLf,
    /// Convert LF and lone CR to CRLF.
    ToCrLf,
    /// Decode a one-byte charset to UTF-8.
    ToUtf8(Charset),
}

impl Conversion {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ToLf => "Convert Line Endings to LF",
            Self::ToCrLf => "Convert Line Endings to CRLF",
            Self::ToUtf8(_) => "Convert Encoding to UTF-8",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Checkpoint {
    in_offset: u64,
    out_offset: u64,
    newlines: u64,
    pending_cr: bool,
}

/// Resumable, budgeted job that builds a [`Converted`] transform over a [`Snapshot`].
#[derive(Debug)]
pub struct ConvertJob {
    input: Snapshot,
    conversion: Conversion,
    in_pos: u64,
    out_pos: u64,
    newlines: u64,
    pending_cr: bool,
    stride: u64,
    next_checkpoint: u64,
    checkpoints: Vec<Checkpoint>,
    in_buf: Vec<u8>,
    buf: Vec<u8>,
}

impl ConvertJob {
    #[must_use]
    pub fn new(input: Snapshot, conversion: Conversion) -> Self {
        Self {
            input,
            conversion,
            in_pos: 0,
            out_pos: 0,
            newlines: 0,
            pending_cr: false,
            stride: CHUNK,
            next_checkpoint: CHUNK,
            checkpoints: vec![Checkpoint {
                in_offset: 0,
                out_offset: 0,
                newlines: 0,
                pending_cr: false,
            }],
            in_buf: Vec::new(),
            buf: Vec::new(),
        }
    }

    /// Processes one chunk. Returns `true` while more work remains.
    pub fn step(&mut self, io: &IoCtx) -> io::Result<bool> {
        let size = self.input.size();
        if self.in_pos >= size {
            if self.pending_cr {
                let (added, nl) = flush_cr(self.conversion, &mut self.buf);
                self.out_pos += added as u64;
                self.newlines += nl;
                self.pending_cr = false;
            }
            return Ok(false);
        }
        let end = self.in_pos.saturating_add(CHUNK).min(size);
        self.in_buf.clear();
        self.input.read(io, self.in_pos, end, &mut self.in_buf)?;
        self.buf.clear();
        let nl = convert_chunk(
            self.conversion,
            &self.in_buf,
            &mut self.pending_cr,
            &mut self.buf,
        );
        self.in_pos = end;
        self.out_pos += self.buf.len() as u64;
        self.newlines += nl;
        if self.in_pos >= size && self.pending_cr {
            self.buf.clear();
            let (added, extra_nl) = flush_cr(self.conversion, &mut self.buf);
            self.out_pos += added as u64;
            self.newlines += extra_nl;
            self.pending_cr = false;
        }
        if self.in_pos >= self.next_checkpoint && self.in_pos < size {
            self.push_checkpoint();
        }
        Ok(self.in_pos < size)
    }

    fn push_checkpoint(&mut self) {
        if self.checkpoints.len() >= MAX_CHECKPOINTS {
            // Keep index 0 and every even entry; double the stride so memory stays bounded.
            let mut keep = 0;
            for i in 0..self.checkpoints.len() {
                if i % 2 == 0 {
                    self.checkpoints[keep] = self.checkpoints[i];
                    keep += 1;
                }
            }
            self.checkpoints.truncate(keep);
            self.stride *= 2;
        }
        self.checkpoints.push(Checkpoint {
            in_offset: self.in_pos,
            out_offset: self.out_pos,
            newlines: self.newlines,
            pending_cr: self.pending_cr,
        });
        self.next_checkpoint = self.in_pos + self.stride;
    }

    #[must_use]
    pub fn finish(self) -> Arc<Converted> {
        Arc::new(Converted {
            input: self.input,
            conversion: self.conversion,
            total_out: self.out_pos,
            total_newlines: self.newlines,
            checkpoints: self.checkpoints,
        })
    }
}

/// A finished lazy conversion that implements [`Transform`].
#[derive(Debug)]
pub struct Converted {
    input: Snapshot,
    conversion: Conversion,
    total_out: u64,
    total_newlines: u64,
    checkpoints: Vec<Checkpoint>,
}

impl Converted {
    #[must_use]
    pub fn conversion(&self) -> Conversion {
        self.conversion
    }

    fn checkpoint_for_out(&self, out_offset: u64) -> Checkpoint {
        let i = self
            .checkpoints
            .partition_point(|cp| cp.out_offset <= out_offset)
            .saturating_sub(1);
        self.checkpoints[i]
    }
}

impl Transform for Converted {
    fn len(&self) -> u64 {
        self.total_out
    }

    fn read(&self, io: &IoCtx, start: u64, buf: &mut [u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let cp = self.checkpoint_for_out(start);
        let mut in_pos = cp.in_offset;
        let mut out_pos = cp.out_offset;
        let mut pending_cr = cp.pending_cr;
        let mut written = 0usize;
        let size = self.input.size();
        let mut chunk = Vec::new();
        let mut tmp = Vec::new();
        while written < buf.len() {
            tmp.clear();
            if in_pos < size {
                let end = in_pos.saturating_add(CHUNK).min(size);
                chunk.clear();
                self.input.read(io, in_pos, end, &mut chunk)?;
                convert_chunk(self.conversion, &chunk, &mut pending_cr, &mut tmp);
                in_pos = end;
                if in_pos >= size && pending_cr {
                    flush_cr(self.conversion, &mut tmp);
                    pending_cr = false;
                }
            } else if pending_cr {
                flush_cr(self.conversion, &mut tmp);
                pending_cr = false;
            } else {
                break;
            }
            let chunk_end = out_pos + tmp.len() as u64;
            let want_start = start + written as u64;
            if chunk_end > want_start {
                let from = (want_start - out_pos) as usize;
                let take = (buf.len() - written).min(tmp.len() - from);
                buf[written..written + take].copy_from_slice(&tmp[from..from + take]);
                written += take;
            }
            out_pos = chunk_end;
        }
        Ok(())
    }

    fn newlines_before(&self, io: &IoCtx, at: u64) -> io::Result<u64> {
        let at = at.min(self.total_out);
        let cp = self.checkpoint_for_out(at);
        let mut in_pos = cp.in_offset;
        let mut out_pos = cp.out_offset;
        let mut newlines = cp.newlines;
        let mut pending_cr = cp.pending_cr;
        let size = self.input.size();
        let mut chunk = Vec::new();
        let mut tmp = Vec::new();
        while out_pos < at {
            tmp.clear();
            if in_pos < size {
                let end = in_pos.saturating_add(CHUNK).min(size);
                chunk.clear();
                self.input.read(io, in_pos, end, &mut chunk)?;
                convert_chunk(self.conversion, &chunk, &mut pending_cr, &mut tmp);
                in_pos = end;
                if in_pos >= size && pending_cr {
                    flush_cr(self.conversion, &mut tmp);
                    pending_cr = false;
                }
            } else if pending_cr {
                flush_cr(self.conversion, &mut tmp);
                pending_cr = false;
            } else {
                break;
            }
            let take = ((at - out_pos) as usize).min(tmp.len());
            newlines += memchr::memchr_iter(b'\n', &tmp[..take]).count() as u64;
            out_pos += tmp.len() as u64;
        }
        Ok(newlines)
    }

    fn newline(&self, io: &IoCtx, n: u64) -> io::Result<Option<u64>> {
        if n == 0 || n > self.total_newlines {
            return Ok(None);
        }
        let i = self
            .checkpoints
            .partition_point(|cp| cp.newlines < n)
            .saturating_sub(1);
        let cp = self.checkpoints[i];
        let mut in_pos = cp.in_offset;
        let mut out_pos = cp.out_offset;
        let mut seen = cp.newlines;
        let mut pending_cr = cp.pending_cr;
        let size = self.input.size();
        let mut chunk = Vec::new();
        let mut tmp = Vec::new();
        loop {
            tmp.clear();
            if in_pos < size {
                let end = in_pos.saturating_add(CHUNK).min(size);
                chunk.clear();
                self.input.read(io, in_pos, end, &mut chunk)?;
                convert_chunk(self.conversion, &chunk, &mut pending_cr, &mut tmp);
                in_pos = end;
                if in_pos >= size && pending_cr {
                    flush_cr(self.conversion, &mut tmp);
                    pending_cr = false;
                }
            } else if pending_cr {
                flush_cr(self.conversion, &mut tmp);
                pending_cr = false;
            } else {
                return Ok(None);
            }
            for pos in memchr::memchr_iter(b'\n', &tmp) {
                seen += 1;
                if seen == n {
                    return Ok(Some(out_pos + pos as u64));
                }
            }
            out_pos += tmp.len() as u64;
        }
    }

    fn input(&self) -> &Snapshot {
        &self.input
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn flush_cr(conversion: Conversion, out: &mut Vec<u8>) -> (usize, u64) {
    match conversion {
        Conversion::ToLf => {
            out.push(b'\n');
            (1, 1)
        }
        Conversion::ToCrLf => {
            out.extend_from_slice(b"\r\n");
            (2, 1)
        }
        Conversion::ToUtf8(_) => (0, 0),
    }
}

fn convert_chunk(
    conversion: Conversion,
    chunk: &[u8],
    pending_cr: &mut bool,
    out: &mut Vec<u8>,
) -> u64 {
    match conversion {
        Conversion::ToLf => {
            let mut nl = 0u64;
            let mut i = 0;
            if *pending_cr {
                *pending_cr = false;
                out.push(b'\n');
                nl += 1;
                if chunk.first() == Some(&b'\n') {
                    i = 1;
                }
            }
            while i < chunk.len() {
                match chunk[i] {
                    b'\r' => {
                        if i + 1 == chunk.len() {
                            *pending_cr = true;
                            break;
                        }
                        if chunk[i + 1] == b'\n' {
                            i += 1;
                        }
                        out.push(b'\n');
                        nl += 1;
                    }
                    b'\n' => {
                        out.push(b'\n');
                        nl += 1;
                    }
                    b => out.push(b),
                }
                i += 1;
            }
            nl
        }
        Conversion::ToCrLf => {
            let mut nl = 0u64;
            let mut i = 0;
            if *pending_cr {
                *pending_cr = false;
                out.extend_from_slice(b"\r\n");
                nl += 1;
                if chunk.first() == Some(&b'\n') {
                    i = 1;
                }
            }
            while i < chunk.len() {
                match chunk[i] {
                    b'\r' => {
                        if i + 1 == chunk.len() {
                            *pending_cr = true;
                            break;
                        }
                        if chunk[i + 1] == b'\n' {
                            i += 1;
                        }
                        out.extend_from_slice(b"\r\n");
                        nl += 1;
                    }
                    b'\n' => {
                        out.extend_from_slice(b"\r\n");
                        nl += 1;
                    }
                    b => out.push(b),
                }
                i += 1;
            }
            nl
        }
        Conversion::ToUtf8(charset) => {
            let mut nl = 0u64;
            let mut buf = [0u8; 4];
            for (c, _) in charset.chars(chunk) {
                let ch = c.unwrap_or('\u{FFFD}');
                if ch == '\n' {
                    nl += 1;
                }
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            nl
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use otworz_testkit::SimFile;
    use otworz_text::cache::CacheBudget;
    use otworz_text::document::Document;

    use super::*;

    fn run(bytes: &[u8], conversion: Conversion) -> Arc<Converted> {
        let io = IoCtx::for_background_thread();
        let doc = Document::new(Arc::new(SimFile::new(bytes)), CacheBudget::new(1 << 20));
        let mut job = ConvertJob::new(doc.snapshot(), conversion);
        while job.step(&io).unwrap() {}
        job.finish()
    }

    fn read_all(t: &Converted) -> Vec<u8> {
        let io = IoCtx::for_background_thread();
        let mut out = vec![0u8; t.len() as usize];
        t.read(&io, 0, &mut out).unwrap();
        out
    }

    // covers: FR-ENC-8
    #[test]
    fn converts_line_endings_across_chunk_boundaries_and_queries_newlines() {
        let io = IoCtx::for_background_thread();
        // Place a CRLF right across the 64 KiB chunk boundary.
        let mut src = vec![b'a'; CHUNK as usize - 1];
        src.extend_from_slice(b"\r\nb\rc\n\r");
        let lf = run(&src, Conversion::ToLf);
        let got = read_all(&lf);
        let mut expected = vec![b'a'; CHUNK as usize - 1];
        expected.extend_from_slice(b"\nb\nc\n\n");
        assert_eq!(got, expected);
        assert_eq!(lf.newlines_before(&io, lf.len()).unwrap(), 4);
        assert_eq!(lf.newline(&io, 1).unwrap(), Some(CHUNK - 1));
        assert_eq!(lf.newline(&io, 2).unwrap(), Some(CHUNK + 1));

        let crlf = run(&src, Conversion::ToCrLf);
        let got = read_all(&crlf);
        let mut expected = vec![b'a'; CHUNK as usize - 1];
        expected.extend_from_slice(b"\r\nb\r\nc\r\n\r\n");
        assert_eq!(got, expected);
        assert_eq!(crlf.newlines_before(&io, crlf.len()).unwrap(), 4);
        assert_eq!(crlf.newline(&io, 1).unwrap(), Some(CHUNK));
    }

    // covers: FR-ENC-8
    #[test]
    fn converts_one_byte_charset_to_utf8() {
        // "Привет\r\n" in Windows-1251
        let win1251 = b"\xcf\xf0\xe8\xe2\xe5\xf2\r\n";
        let converted = run(win1251, Conversion::ToUtf8(Charset::Windows1251));
        assert_eq!(read_all(&converted), "Привет\r\n".as_bytes());
    }
}

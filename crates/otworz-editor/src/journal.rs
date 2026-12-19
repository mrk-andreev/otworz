//! The crash journal (ADR-0025): what goes into it, and how a document comes back from
//! it. The files themselves are `otworz_storage::journal`'s.
//!
//! A journal describes the document as parts of a file and of the bytes inserted into it.
//! Up to the first save, that file is the one that was opened. A save puts another file
//! at the path, and the document goes on reading the old one, which is no longer there
//! after a crash. So from then on, parts of the old file are translated into parts of the
//! saved one, and bytes that the save left out are copied into the journal.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use std::sync::Arc;

use otworz_search::{Needle, ReplaceAll, Replaced, Replacement};
use otworz_storage::journal::{JournalFile, Leftover, leftovers};
use otworz_storage::{FileHandle, IoCtx};
use otworz_text::charset::Charset;
use otworz_text::document::{MAX_ADDED, Part, Source, Version};
use otworz_text::snapshot::Snapshot;
use otworz_text::transform::TransformRef;

use crate::view::FileView;

const MAGIC: &[u8; 8] = b"OTWZJRNL";
/// Version 2 adds transforms (ADR-0028). Version 1 is still read.
const FORMAT: u16 = 2;

const HEADER: u8 = 1;
const INSERTED: u8 = 2;
const STATE: u8 = 3;
const COPIED: u8 = 4;
const TRANSFORM: u8 = 5;

const FROM_FILE: u8 = 0;
const FROM_INSERTED: u8 = 1;
const FROM_COPIED: u8 = 2;
/// Such a part is followed by the number of the transform (u64).
const FROM_TRANSFORM: u8 = 3;

const REGEX: u8 = 1;
const IGNORE_CASE: u8 = 2;

const UNTITLED: u8 = 1;
/// Kind, length and checksum.
const OVERHEAD: usize = 1 + 4 + 8;
const PART_SIZE: usize = 1 + 8 + 8;

/// Read from each end of the file for its fingerprint.
const FINGERPRINT_SPAN: u64 = 64 << 10;
/// Larger journals are not read. The writer keeps them well below this.
pub const MAX_JOURNAL: u64 = 1 << 30;
/// Bytes that a save left out but an undo brought back, copied into the journal.
const MAX_COPIED: u64 = 64 << 20;
const MAX_COPIES: usize = 4096;
/// A journal is written again from scratch when it is this many times larger than what
/// it describes, plus [`SLACK`].
const GROWTH: u64 = 2;
const SLACK: u64 = 1 << 20;

/// Tells whether a file is the one a journal was written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub size: u64,
    /// Seconds and nanoseconds since 1970.
    pub modified: Option<(u64, u32)>,
    /// Of the size and of the first and last 64 KiB.
    pub fingerprint: u64,
}

impl Identity {
    /// Reads at most 128 KiB.
    pub fn of_file(
        io: &IoCtx,
        file: &dyn FileHandle,
        modified: Option<SystemTime>,
    ) -> io::Result<Self> {
        Self::read(file.size(), modified, |at, buf| {
            file.read_exact_at(io, at, buf)
        })
    }

    /// Of the file that `doc` was saved to.
    pub fn of_saved(io: &IoCtx, doc: &Snapshot, modified: Option<SystemTime>) -> io::Result<Self> {
        let mut bytes = Vec::new();
        Self::read(doc.size(), modified, |at, buf| {
            doc.read(io, at, at + buf.len() as u64, &mut bytes)?;
            buf.copy_from_slice(&bytes);
            Ok(())
        })
    }

    fn read(
        size: u64,
        modified: Option<SystemTime>,
        mut read: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut hash = Fnv::new();
        hash.write(&size.to_le_bytes());
        let head = size.min(FINGERPRINT_SPAN);
        let tail = (size - head).min(FINGERPRINT_SPAN);
        for (at, len) in [(0, head), (size - tail, tail)] {
            let mut buf = vec![0; len as usize];
            read(at, &mut buf)?;
            hash.write(&buf);
        }
        let modified = modified
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map(|d| (d.as_secs(), d.subsec_nanos()));
        Ok(Self {
            size,
            modified,
            fingerprint: hash.finish(),
        })
    }
}

/// What a journal is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Name {
    File(PathBuf),
    /// A document in no file yet, and what its tab is called.
    Untitled(PathBuf),
}

/// What a journal holds.
#[derive(Debug)]
pub struct Recovered {
    pub name: Name,
    /// Of the file the parts are in, `None` for an untitled document.
    pub identity: Option<Identity>,
    /// The inserted bytes, then the copied ones.
    bytes: Vec<u8>,
    /// `None` if no state was complete.
    parts: Option<Vec<Kept>>,
    /// In the order in which they were made.
    transforms: Vec<RecoveredTransform>,
}

/// A part as recovered: of the file, of the inserted and copied bytes, or of the
/// transform with this number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kept {
    transform: Option<u64>,
    inserted: bool,
    start: u64,
    len: u64,
}

/// A Replace All to do again (ADR-0028).
#[derive(Debug)]
struct RecoveredTransform {
    id: u64,
    regex: bool,
    ignore_case: bool,
    charset: Charset,
    text: String,
    replacement: String,
    /// What it replaced in.
    parts: Vec<Kept>,
}

impl Recovered {
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.parts.is_some()
    }

    /// Returns the unsaved inserted byte regions in document order, bounded by
    /// [`MAX_COPIED`] (M5, architecture.md §6.8). Used when the original file changed
    /// after a crash so the user can still recover what they typed.
    #[must_use]
    pub fn edited_regions(&self) -> Vec<Vec<u8>> {
        let Some(parts) = &self.parts else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut total = 0u64;
        for part in parts {
            if !part.inserted || part.transform.is_some() || part.len == 0 {
                continue;
            }
            let Ok(start) = usize::try_from(part.start) else {
                continue;
            };
            let Ok(len) = usize::try_from(part.len) else {
                continue;
            };
            let Some(end) = start.checked_add(len) else {
                continue;
            };
            let Some(slice) = self.bytes.get(start..end) else {
                continue;
            };
            if total.saturating_add(part.len) > MAX_COPIED {
                break;
            }
            total += part.len;
            out.push(slice.to_vec());
        }
        out
    }

    /// Formats [`edited_regions`](Self::edited_regions) as UTF-8 text separated by
    /// `\n---\n`, or `None` if no inserted bytes were recorded.
    #[must_use]
    pub fn edited_text(&self) -> Option<String> {
        let regions = self.edited_regions();
        if regions.is_empty() {
            return None;
        }
        let text = regions
            .iter()
            .map(|r| String::from_utf8_lossy(r))
            .collect::<Vec<_>>()
            .join("\n---\n");
        (!text.is_empty()).then_some(text)
    }
}

/// Reads a journal. Stops at the first record that is incomplete or damaged: what comes
/// before it counts.
pub fn decode(bytes: &[u8]) -> io::Result<Recovered> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "not a journal of Otworz");
    let rest = bytes.strip_prefix(MAGIC).ok_or_else(invalid)?;
    let mut records = Records(rest);
    let (name, identity) = match records.next() {
        Some((HEADER, payload)) => parse_header(payload).ok_or_else(invalid)?,
        _ => return Err(invalid()),
    };
    let file_size = identity.map_or(0, |i| i.size);
    let (mut inserted, mut copied) = (Vec::new(), Vec::new());
    let mut state = None;
    let mut transforms: Vec<(RecoveredTransform, Vec<RawPart>)> = Vec::new();
    for (kind, payload) in records {
        let lens = [file_size, inserted.len() as u64, copied.len() as u64];
        let known = |id| transforms.iter().any(|(t, _)| t.id == id);
        let complete = match kind {
            INSERTED => append_at(&mut inserted, payload),
            COPIED => append_at(&mut copied, payload),
            STATE => parse_parts(payload, lens, known).map(|parts| state = Some(parts)),
            TRANSFORM => parse_transform(payload, lens, known).map(|t| transforms.push(t)),
            _ => None,
        };
        if complete.is_none() {
            break;
        }
    }
    let shift = inserted.len() as u64;
    let part = |(source, start, len, id): RawPart| Kept {
        transform: (source == FROM_TRANSFORM).then_some(id),
        inserted: matches!(source, FROM_INSERTED | FROM_COPIED),
        start: if source == FROM_COPIED {
            start + shift
        } else {
            start
        },
        len,
    };
    let parts = state.map(|parts: Vec<RawPart>| parts.into_iter().map(part).collect());
    let transforms = transforms
        .into_iter()
        .map(|(t, parts)| RecoveredTransform {
            parts: parts.into_iter().map(part).collect(),
            ..t
        })
        .collect();
    inserted.extend_from_slice(&copied);
    Ok(Recovered {
        name,
        identity,
        bytes: inserted,
        parts,
        transforms,
    })
}

/// A part as a journal has it: where from, start, length, and the number of its
/// transform (0 if it is of none).
type RawPart = (u8, u64, u64, u64);

/// The parts and transforms of a version: each transform once, in the order of use.
fn version_parts(
    kept: &[Kept],
    made: &[(u64, TransformRef)],
) -> io::Result<(Vec<Part>, Vec<TransformRef>)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "a damaged journal");
    let mut transforms: Vec<TransformRef> = Vec::new();
    let mut parts = Vec::with_capacity(kept.len());
    for k in kept {
        let source = match k.transform {
            Some(id) => {
                let (_, made) = made.iter().find(|(i, _)| *i == id).ok_or_else(invalid)?;
                let n = match transforms.iter().position(|t| t.id == made.id) {
                    Some(n) => n,
                    None => {
                        transforms.push(made.clone());
                        transforms.len() - 1
                    }
                };
                Source::Transformed(u16::try_from(n).map_err(|_| invalid())?)
            }
            None if k.inserted => Source::Added,
            None => Source::Original,
        };
        parts.push(Part {
            source,
            start: k.start,
            len: k.len,
        });
    }
    Ok((parts, transforms))
}

/// The most a header takes, with the longest path a system allows.
const MAX_HEADER: u64 = 8 + OVERHEAD as u64 + (128 << 10);

/// A leftover journal, locked until it is dropped, and what it is about.
#[derive(Debug)]
pub struct Found {
    pub leftover: Leftover,
    pub name: Name,
    /// Of the file its parts are in, `None` for an untitled document.
    pub identity: Option<Identity>,
}

impl Found {
    /// Reads the changes.
    pub fn read(&mut self, io: &IoCtx) -> io::Result<Recovered> {
        decode(&self.leftover.read(io, MAX_JOURNAL)?)
    }
}

/// Leftover journals in `dir`, by what their headers say. Reads only the headers. A
/// journal that is not one is left alone.
pub fn find(io: &IoCtx, dir: &Path) -> io::Result<Vec<Found>> {
    let mut found = Vec::new();
    for mut leftover in leftovers(io, dir)? {
        let Ok(start) = leftover.read_start(io, MAX_HEADER) else {
            continue;
        };
        let header = start
            .strip_prefix(MAGIC)
            .and_then(|rest| match Records(rest).next() {
                Some((HEADER, payload)) => parse_header(payload),
                _ => None,
            });
        if let Some((name, identity)) = header {
            found.push(Found {
                leftover,
                name,
                identity,
            });
        }
    }
    Ok(found)
}

impl FileView {
    /// Makes a document that was just opened into the one the journal describes, with
    /// unsaved changes. The caller has checked that it is the right file.
    ///
    /// A Replace All that the changes need is done again first, which reads all that it
    /// replaced in (ADR-0028).
    pub fn apply(&mut self, io: &IoCtx, recovered: &Recovered) -> io::Result<()> {
        let Some(parts) = &recovered.parts else {
            return Ok(());
        };
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "a damaged journal");
        // Only those that the state needs, from the last back.
        let uses = |parts: &[Kept], id: u64| parts.iter().any(|p| p.transform == Some(id));
        let mut needed = vec![false; recovered.transforms.len()];
        for (i, t) in recovered.transforms.iter().enumerate().rev() {
            let later = recovered.transforms[i + 1..].iter().zip(&needed[i + 1..]);
            let used_later = later
                .into_iter()
                .any(|(l, needed)| *needed && uses(&l.parts, t.id));
            needed[i] = uses(parts, t.id) || used_later;
        }
        self.doc.restore_inserted(&recovered.bytes)?;
        // By their numbers in the journal.
        let mut made: Vec<(u64, TransformRef)> = Vec::new();
        for (t, needed) in recovered.transforms.iter().zip(needed) {
            if !needed {
                continue;
            }
            let (input, transforms) = version_parts(&t.parts, &made)?;
            let input = self.doc.snapshot_of(io, &input, &transforms)?;
            let needle = if t.regex {
                Needle::regex(&t.text, t.ignore_case, t.charset)
            } else {
                Needle::new(&t.text, t.ignore_case, t.charset)
            };
            let needle = Arc::new(needle.map_err(|_| invalid())?);
            let replacement = Replacement::new(&t.replacement, needle).map_err(|_| invalid())?;
            let mut job = ReplaceAll::new(input, Arc::new(replacement));
            while job.step(io)? {}
            made.push((t.id, self.doc.new_transform(job.finish())));
        }
        let (parts, transforms) = version_parts(parts, &made)?;
        self.doc.restore_parts(io, &parts, &transforms)?;
        let size = self.doc.size();
        self.after_change(0, self.doc.original().size(), size);
        Ok(())
    }

    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.history.is_modified(&self.doc)
    }
}

/// Keeps the journal of one document up to date. Lives with the document.
#[derive(Debug)]
pub struct Journal {
    dir: PathBuf,
    name: Name,
    identity: Option<Identity>,
    /// Where the saved file has its bytes from. `None` before the first save.
    layout: Option<Layout>,
    /// Ranges of the opened file or of transforms copied into the journal: `(source,
    /// start, length, offset among the copied bytes)`, the source as in [`Layout`].
    copies: Vec<(u64, u64, u64, u64)>,
    copied: u64,
    writer: Option<Writer>,
    /// A journal of an earlier run that this one replaces once it has a state.
    leftover: Option<Leftover>,
}

/// After a save, where the bytes of the opened file and of the transforms are in the
/// saved one.
#[derive(Debug)]
struct Layout {
    /// `(source, start in it, length, start in the saved file)`, in the order of the
    /// source and the start. The source is 0 for the opened file and `id + 1` for a
    /// transform.
    parts: Vec<(u64, u64, u64, u64)>,
    /// Transforms numbered below this were made before the save, and their input is
    /// not in the files the journal names any more. Those made later are described by
    /// their records.
    before: u64,
}

/// The source of a part, as [`Layout`] has it.
fn source_key(source: Source, transforms: &[TransformRef]) -> u64 {
    match source {
        Source::Transformed(n) => transforms.get(usize::from(n)).map_or(0, |t| t.id + 1),
        _ => 0,
    }
}

#[derive(Debug)]
struct Writer {
    file: JournalFile,
    /// Transforms that the file describes, by number.
    transforms: Vec<u64>,
    /// Inserted bytes in the file.
    inserted: u64,
    /// The size of the header, the bytes and the last state: what a new file would need.
    live: u64,
    /// The version described last.
    last: Option<Version>,
    /// The size of the record of that state.
    last_state: u64,
    /// The header is out of date, or writing failed: the next update starts again.
    stale: bool,
}

impl Journal {
    /// No file is made until the first change.
    #[must_use]
    pub fn new(dir: PathBuf, name: Name, identity: Option<Identity>) -> Self {
        Self {
            dir,
            name,
            identity,
            layout: None,
            copies: Vec::new(),
            copied: 0,
            writer: None,
            leftover: None,
        }
    }

    /// Whether the identity of the file must be found out before the next update.
    #[must_use]
    pub fn wants_identity(&self) -> bool {
        matches!(self.name, Name::File(_)) && self.identity.is_none()
    }

    pub fn set_identity(&mut self, identity: Identity) {
        self.identity = Some(identity);
        if let Some(writer) = &mut self.writer {
            writer.stale = true;
        }
    }

    /// Takes over from a journal whose changes were applied: it is removed once this
    /// one has written them again.
    pub fn replaces(&mut self, leftover: Leftover) {
        self.leftover = Some(leftover);
    }

    /// The document is in this file now. Its transforms were numbered below `before`
    /// then.
    pub fn saved(&mut self, name: Name, identity: Identity, version: &Version, before: u64) {
        let mut parts = Vec::new();
        let mut at = 0;
        for part in version.parts() {
            if part.source != Source::Added {
                let key = source_key(part.source, version.transforms());
                parts.push((key, part.start, part.len, at));
            }
            at += part.len;
        }
        parts.sort_unstable();
        self.name = name;
        self.identity = Some(identity);
        self.layout = Some(Layout { parts, before });
        if let Some(writer) = &mut self.writer {
            writer.stale = true;
        }
    }

    /// Whether [`update`](Self::update) would write something.
    #[must_use]
    pub fn is_behind(&self, view: &FileView) -> bool {
        let modified = view.is_modified();
        match &self.writer {
            None => modified || self.leftover.is_some(),
            Some(_) if !modified => true,
            Some(w) => w.stale || !w.last.as_ref().is_some_and(|l| l.is_same(&view.version())),
        }
    }

    /// Writes the current version and syncs it, or removes the journal if nothing is
    /// unsaved.
    pub fn update(&mut self, io: &IoCtx, view: &FileView) -> io::Result<()> {
        if !view.is_modified() {
            return self.remove(io);
        }
        if !self.is_behind(view) {
            return Ok(());
        }
        let result = self.write(io, view);
        if result.is_err()
            && let Some(writer) = &mut self.writer
        {
            writer.stale = true;
        }
        result?;
        if let Some(leftover) = self.leftover.take() {
            leftover.remove(io)?;
        }
        Ok(())
    }

    fn write(&mut self, io: &IoCtx, view: &FileView) -> io::Result<()> {
        let doc = &view.doc;
        let version = doc.version();
        let fresh = self
            .writer
            .as_ref()
            .is_none_or(|w| w.stale || w.file.len() > GROWTH * w.live + SLACK);
        let mut out = Vec::new();
        let mut described = match &self.writer {
            Some(w) if !fresh => w.transforms.clone(),
            _ => Vec::new(),
        };
        let (mut live, from) = match &self.writer {
            Some(w) if !fresh => (w.live, w.inserted),
            _ => {
                self.copies.clear();
                self.copied = 0;
                out.extend_from_slice(MAGIC);
                record(&mut out, HEADER, &self.header());
                (out.len() as u64, 0)
            }
        };
        let inserted = doc.inserted_since(from);
        if !inserted.is_empty() {
            let at = out.len();
            record_at(&mut out, INSERTED, from, &inserted);
            live += (out.len() - at) as u64;
        }
        let before = out.len();
        let (parts, transforms) = (version.parts(), version.transforms());
        let parts = self.rebase(io, view, &parts, transforms, &mut described, &mut out)?;
        live += (out.len() - before) as u64;
        let mut state = Vec::with_capacity(parts.len() * PART_SIZE);
        push_parts(&mut state, &parts);
        let at = out.len();
        record(&mut out, STATE, &state);
        let state_len = (out.len() - at) as u64;
        let total = doc.inserted_len();
        match &mut self.writer {
            Some(writer) if !fresh => {
                writer.file.append(io, &out)?;
                writer.file.sync(io)?;
                // Earlier states are not needed for a new file.
                writer.live = live + state_len - writer.last_state;
            }
            Some(writer) => {
                writer.file.replace(io, &out)?;
                writer.live = live + state_len;
            }
            None => {
                let mut file = JournalFile::create(io, &self.dir)?;
                file.append(io, &out)?;
                file.sync(io)?;
                self.writer = Some(Writer {
                    file,
                    transforms: Vec::new(),
                    inserted: 0,
                    live: live + state_len,
                    last: None,
                    last_state: 0,
                    stale: false,
                });
            }
        }
        if let Some(writer) = &mut self.writer {
            writer.transforms = described;
            writer.inserted = total;
            writer.last = Some(version);
            writer.stale = false;
            writer.last_state = state_len;
        }
        Ok(())
    }

    /// The parts of `parts` in the file at the path, the inserted bytes, the copied
    /// ones and the transforms. `transforms` are those that `parts` name. Appends what
    /// had to be copied, and the transforms not `described` yet, to `out`.
    fn rebase(
        &mut self,
        io: &IoCtx,
        view: &FileView,
        parts: &[Part],
        transforms: &[TransformRef],
        described: &mut Vec<u64>,
        out: &mut Vec<u8>,
    ) -> io::Result<Vec<RawPart>> {
        // Out of `self` while copying, which changes `self`.
        let layout = self.layout.take();
        let rebased = self.rebase_on(io, view, parts, transforms, layout.as_ref(), described, out);
        self.layout = layout;
        rebased
    }

    #[allow(clippy::too_many_arguments)] // the same as `rebase`, and the layout
    fn rebase_on(
        &mut self,
        io: &IoCtx,
        view: &FileView,
        parts: &[Part],
        transforms: &[TransformRef],
        layout: Option<&Layout>,
        described: &mut Vec<u64>,
        out: &mut Vec<u8>,
    ) -> io::Result<Vec<RawPart>> {
        let mut rebased = Vec::with_capacity(parts.len());
        for part in parts {
            let transform = match part.source {
                Source::Added => {
                    rebased.push((FROM_INSERTED, part.start, part.len, 0));
                    continue;
                }
                Source::Transformed(n) => {
                    Some(transforms.get(usize::from(n)).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "a part of no transform")
                    })?)
                }
                Source::Original => None,
            };
            if let Some(t) = transform.filter(|t| layout.is_none_or(|l| t.id >= l.before)) {
                self.describe(io, view, t, layout, described, out)?;
                rebased.push((FROM_TRANSFORM, part.start, part.len, t.id));
                continue;
            }
            let Some(layout) = layout else {
                rebased.push((FROM_FILE, part.start, part.len, 0));
                continue;
            };
            let key = transform.map_or(0, |t| t.id + 1);
            let saved = &layout.parts;
            let (mut at, end) = (part.start, part.start + part.len);
            let mut i = saved.partition_point(|&(k, start, len, _)| (k, start + len) <= (key, at));
            while at < end {
                match saved.get(i).filter(|p| p.0 == key) {
                    Some(&(_, start, len, saved)) if start <= at => {
                        let n = (start + len).min(end) - at;
                        rebased.push((FROM_FILE, saved + (at - start), n, 0));
                        at += n;
                        i += 1;
                    }
                    next => {
                        let to = next.map_or(end, |&(_, start, _, _)| start.min(end));
                        let offset = self.copy(io, view, transform, at, to - at, out)?;
                        rebased.push((FROM_COPIED, offset, to - at, 0));
                        at = to;
                    }
                }
            }
        }
        Ok(rebased)
    }

    /// Appends a record of `transform` to `out`, unless the file has one, after those
    /// of the transforms it needs.
    fn describe(
        &mut self,
        io: &IoCtx,
        view: &FileView,
        transform: &TransformRef,
        layout: Option<&Layout>,
        described: &mut Vec<u64>,
        out: &mut Vec<u8>,
    ) -> io::Result<()> {
        if described.contains(&transform.id) {
            return Ok(());
        }
        let replaced = transform
            .transform
            .as_any()
            .downcast_ref::<Replaced>()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a transform the journal cannot describe",
                )
            })?;
        let input = transform.transform.input();
        let (parts, transforms) = (input.parts(), input.transforms());
        let input = self.rebase_on(io, view, &parts, transforms, layout, described, out)?;
        let replacement = replaced.replacement();
        let needle = replacement.needle();
        let mut payload = transform.id.to_le_bytes().to_vec();
        let mut flags = 0;
        if needle.is_regex() {
            flags |= REGEX;
        }
        if needle.ignores_case() {
            flags |= IGNORE_CASE;
        }
        payload.push(flags);
        let charset = needle.charset().name();
        payload.push(charset.len() as u8);
        payload.extend_from_slice(charset.as_bytes());
        for text in [needle.text(), replacement.text()] {
            payload.extend_from_slice(&(text.len() as u32).to_le_bytes());
            payload.extend_from_slice(text.as_bytes());
        }
        push_parts(&mut payload, &input);
        record(out, TRANSFORM, &payload);
        described.push(transform.id);
        Ok(())
    }

    /// Where `len` bytes of the opened file, or of `transform`, from `start` are among
    /// the copied bytes.
    fn copy(
        &mut self,
        io: &IoCtx,
        view: &FileView,
        transform: Option<&TransformRef>,
        start: u64,
        len: u64,
        out: &mut Vec<u8>,
    ) -> io::Result<u64> {
        let key = transform.map_or(0, |t| t.id + 1);
        let known = self
            .copies
            .iter()
            .find(|&&(k, from, l, _)| k == key && from <= start && start + len <= from + l);
        if let Some(&(_, from, _, offset)) = known {
            return Ok(offset + (start - from));
        }
        let room = self.copied + len <= MAX_COPIED
            && view.doc.inserted_len() + self.copied + len <= MAX_ADDED
            && self.copies.len() < MAX_COPIES;
        if !room {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "too much text that the last save removed was brought back to keep it in \
                 the crash journal: save to keep it safe",
            ));
        }
        let mut bytes = vec![0; len as usize];
        match transform {
            Some(t) => t.transform.read(io, start, &mut bytes)?,
            None => view.doc.original().read_exact_at(io, start, &mut bytes)?,
        }
        let offset = self.copied;
        record_at(out, COPIED, offset, &bytes);
        self.copies.push((key, start, len, offset));
        self.copied += len;
        Ok(offset)
    }

    fn header(&self) -> Vec<u8> {
        let mut header = FORMAT.to_le_bytes().to_vec();
        let (kind, path) = match &self.name {
            Name::File(path) => (0, path),
            Name::Untitled(name) => (UNTITLED, name),
        };
        header.push(kind);
        let path = path_bytes(path);
        header.extend_from_slice(&(path.len() as u32).to_le_bytes());
        header.extend_from_slice(&path);
        if let Some(identity) = &self.identity {
            header.push(1);
            header.extend_from_slice(&identity.size.to_le_bytes());
            let (secs, nanos) = identity.modified.unwrap_or((u64::MAX, u32::MAX));
            header.extend_from_slice(&secs.to_le_bytes());
            header.extend_from_slice(&nanos.to_le_bytes());
            header.extend_from_slice(&identity.fingerprint.to_le_bytes());
        } else {
            header.push(0);
        }
        header
    }

    /// Removes the journal: nothing is unsaved, or the user gave it up.
    pub fn remove(&mut self, io: &IoCtx) -> io::Result<()> {
        let writer = self.writer.take().map(|w| w.file.remove(io));
        let leftover = self.leftover.take().map(|l| l.remove(io));
        writer.unwrap_or(Ok(())).and(leftover.unwrap_or(Ok(())))
    }

    /// Where the journal is, if it is written yet.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.writer.as_ref().map(|w| w.file.path())
    }

    /// What the journal holds, if it is written yet. Read through its own handle,
    /// because on Windows its lock keeps other handles out.
    #[cfg(test)]
    pub fn written(&mut self, io: &IoCtx) -> io::Result<Option<Vec<u8>>> {
        self.writer
            .as_mut()
            .map(|w| w.file.read_start(io, MAX_JOURNAL))
            .transpose()
    }
}

fn parse_header(payload: &[u8]) -> Option<(Name, Option<Identity>)> {
    let mut r = Reader(payload);
    if !(1..=FORMAT).contains(&r.u16()?) {
        return None;
    }
    let kind = r.u8()?;
    let len = r.u32()? as usize;
    let path = path_from_bytes(r.take(len)?)?;
    let name = if kind == UNTITLED {
        Name::Untitled(path)
    } else {
        Name::File(path)
    };
    let identity = match r.u8()? {
        0 => None,
        _ => {
            let size = r.u64()?;
            let (secs, nanos) = (r.u64()?, r.u32()?);
            let modified = (secs != u64::MAX).then_some((secs, nanos));
            let fingerprint = r.u64()?;
            Some(Identity {
                size,
                modified,
                fingerprint,
            })
        }
    };
    Some((name, identity))
}

fn push_parts(out: &mut Vec<u8>, parts: &[RawPart]) {
    for (source, start, len, id) in parts {
        out.push(*source);
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        if *source == FROM_TRANSFORM {
            out.extend_from_slice(&id.to_le_bytes());
        }
    }
}

/// Parts whose sources are at most `lens` long: the file, the inserted bytes and the
/// copied ones; or of a transform that is `known`, whose length is not known yet.
fn parse_parts(
    payload: &[u8],
    lens: [u64; 3],
    known: impl Fn(u64) -> bool,
) -> Option<Vec<RawPart>> {
    let mut r = Reader(payload);
    let mut parts = Vec::with_capacity(payload.len() / PART_SIZE);
    while !r.0.is_empty() {
        let (source, start, len) = (r.u8()?, r.u64()?, r.u64()?);
        let (id, limit) = match source {
            FROM_TRANSFORM => {
                let id = r.u64()?;
                known(id).then_some(())?;
                (id, u64::MAX)
            }
            _ => (0, *lens.get(source as usize)?),
        };
        if len == 0 || start.checked_add(len)? > limit {
            return None;
        }
        parts.push((source, start, len, id));
    }
    Some(parts)
}

fn parse_transform(
    payload: &[u8],
    lens: [u64; 3],
    known: impl Fn(u64) -> bool,
) -> Option<(RecoveredTransform, Vec<RawPart>)> {
    let mut r = Reader(payload);
    let id = r.u64()?;
    if known(id) {
        return None;
    }
    let flags = r.u8()?;
    let charset_len = r.u8()?;
    let charset = std::str::from_utf8(r.take(usize::from(charset_len))?).ok()?;
    let charset = Charset::ALL.into_iter().find(|c| c.name() == charset)?;
    let mut text = || -> Option<String> {
        let len = r.u32()? as usize;
        String::from_utf8(r.take(len)?.to_vec()).ok()
    };
    let (text, replacement) = (text()?, text()?);
    let parts = parse_parts(r.0, lens, known)?;
    let transform = RecoveredTransform {
        id,
        regex: flags & REGEX != 0,
        ignore_case: flags & IGNORE_CASE != 0,
        charset,
        text,
        replacement,
        parts: Vec::new(),
    };
    Some((transform, parts))
}

/// Bytes that continue `log` exactly.
fn append_at(log: &mut Vec<u8>, payload: &[u8]) -> Option<()> {
    let mut r = Reader(payload);
    let at = r.u64()?;
    (at == log.len() as u64 && log.len() as u64 + r.0.len() as u64 <= MAX_ADDED).then(|| {
        log.extend_from_slice(r.0);
    })
}

fn record(out: &mut Vec<u8>, kind: u8, payload: &[u8]) {
    let start = out.len();
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    let checksum = Fnv::of(&out[start..]);
    out.extend_from_slice(&checksum.to_le_bytes());
}

fn record_at(out: &mut Vec<u8>, kind: u8, at: u64, bytes: &[u8]) {
    let mut payload = Vec::with_capacity(8 + bytes.len());
    payload.extend_from_slice(&at.to_le_bytes());
    payload.extend_from_slice(bytes);
    record(out, kind, &payload);
}

/// Complete records whose checksum is right.
struct Records<'a>(&'a [u8]);

impl<'a> Iterator for Records<'a> {
    type Item = (u8, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let mut r = Reader(self.0);
        let (kind, len) = (r.u8()?, r.u32()? as usize);
        let payload = r.take(len)?;
        let checksum = r.u64()?;
        let whole = &self.0[..OVERHEAD - 8 + len];
        if Fnv::of(whole) != checksum {
            return None;
        }
        self.0 = r.0;
        Some((kind, payload))
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2)?.try_into().ok().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take(8)?.try_into().ok().map(u64::from_le_bytes)
    }
}

/// FNV-1a, 64 bits: enough to notice a torn write, and no dependency.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }

    fn of(bytes: &[u8]) -> u64 {
        let mut hash = Self::new();
        hash.write(bytes);
        hash.finish()
    }
}

/// The path as the system has it: bytes on Unix, UTF-16 on Windows.
fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(std::ffi::OsStr::from_bytes(bytes).into())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let (pairs, rest) = bytes.as_chunks::<2>();
        if !rest.is_empty() {
            return None;
        }
        let wide: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        Some(std::ffi::OsString::from_wide(&wide).into())
    }
    #[cfg(not(any(unix, windows)))]
    {
        String::from_utf8(bytes.to_vec()).ok().map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests;

//! Writes a version of the document to disk (docs/architecture.md §6.6).

use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use otworz_storage::save::{Expected, SaveError, Target, overwrite, replace};
use otworz_storage::{IoCtx, Stamp};
use otworz_text::charset::Utf16;
use otworz_text::snapshot::{Run, Snapshot};

const CHUNK: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveMode {
    /// Puts a new file in place of the old one. Fails with a conflict if the file there
    /// is not `expected`, or has other names.
    Replace {
        expected: Expected,
        /// Fail with a conflict too if there seems to be too little free space.
        check_space: bool,
    },
    /// Changes the existing file, after the user has confirmed it. `opened` is the file
    /// that the document was opened from: `None` for a new document, which reads from no
    /// file.
    Overwrite { opened: Option<Stamp> },
}

/// Shared with the UI while a save runs.
#[derive(Debug, Default)]
pub struct SaveProgress {
    written: AtomicU64,
    cancelled: AtomicBool,
}

impl SaveProgress {
    #[must_use]
    pub fn written(&self) -> u64 {
        self.written.load(Relaxed)
    }

    /// Has no effect on overwriting, which would leave a damaged file.
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }

    fn add(&self, bytes: u64) {
        self.written.fetch_add(bytes, Relaxed);
    }
}

pub fn save(
    io: &IoCtx,
    doc: &Snapshot,
    path: &Path,
    mode: &SaveMode,
    progress: &SaveProgress,
) -> Result<Stamp, SaveError> {
    match mode {
        SaveMode::Replace {
            expected,
            check_space,
        } => replace(
            io,
            path,
            expected,
            check_space.then(|| doc.size()),
            |file| write_new(io, doc, file, progress),
        ),
        SaveMode::Overwrite { opened } => Ok(overwrite(io, path, |file, now| {
            // If another file is at this path now, nothing read from the opened one can
            // be overwritten.
            let opened_size = opened.as_ref().filter(|o| now.id == o.id).map(|o| o.size);
            write_in_place(io, doc, file, now.size, opened_size, progress)
        })?),
    }
}

/// Saves a small UTF-16 document back to disk in its original UTF-16 encoding with BOM
/// (FR-ENC-3).
pub fn save_utf16(
    io: &IoCtx,
    doc: &Snapshot,
    path: &Path,
    mode: &SaveMode,
    utf16: Utf16,
    progress: &SaveProgress,
) -> Result<Stamp, SaveError> {
    let mut utf8 = Vec::with_capacity(doc.size() as usize);
    let mut at = 0;
    let mut buf = Vec::new();
    while at < doc.size() {
        let end = doc.size().min(at + CHUNK);
        doc.read(io, at, end, &mut buf)?;
        utf8.extend_from_slice(&buf);
        at = end;
    }
    let encoded = utf16.encode(&utf8);
    let len = encoded.len() as u64;
    match mode {
        SaveMode::Replace {
            expected,
            check_space,
        } => replace(io, path, expected, check_space.then_some(len), |file| {
            file.write_all(&encoded)?;
            progress.add(len);
            Ok(())
        }),
        SaveMode::Overwrite { .. } => Ok(overwrite(io, path, |file, _| {
            file.write_at(0, &encoded)?;
            file.set_len(len)?;
            progress.add(len);
            Ok(())
        })?),
    }
}

/// Writes the whole document, from the start, into a new file.
fn write_new(
    io: &IoCtx,
    doc: &Snapshot,
    out: &mut impl Write,
    progress: &SaveProgress,
) -> io::Result<()> {
    let mut buf = Vec::new();
    let mut at = 0;
    while at < doc.size() {
        if progress.cancelled.load(Relaxed) {
            return Err(io::Error::other("saving was cancelled"));
        }
        let end = doc.size().min(at + CHUNK);
        doc.read(io, at, end, &mut buf)?;
        out.write_all(&buf)?;
        progress.add(end - at);
        at = end;
    }
    Ok(())
}

/// Writes the document into the file at its path, which is `size` bytes long now.
/// `opened_size` is the size it had when the document was opened from it, if it is
/// that file: then the document reads from it while it is written.
fn write_in_place(
    io: &IoCtx,
    doc: &Snapshot,
    file: &mut impl Target,
    size: u64,
    opened_size: Option<u64>,
    progress: &SaveProgress,
) -> io::Result<()> {
    let runs = match opened_size {
        Some(opened) if size < opened => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "another program made the file shorter, so parts of it are lost; \
                 use Save As to keep the rest",
            ));
        }
        // Replace All reads the whole file again, so no byte of it can be written over
        // before the end (ADR-0028).
        Some(_) if doc.is_transformed() => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "after Replace All, the file cannot be written in place: use Save As to \
                 save it as a new file",
            ));
        }
        Some(_) => in_place_order(doc.runs()),
        None => doc.runs(),
    };
    reserve(file, size, doc.size())?;
    for run in runs {
        copy(io, doc, file, run, progress)?;
    }
    file.set_len(doc.size())
}

/// The order in which the parts of a document can be written into the file they come
/// from, so that no byte is overwritten before it is read.
///
/// Parts of the file are in the same order in the document, and do not overlap in
/// either. So a part that moves towards the start can only overwrite parts before it,
/// which move towards the start too: those go first, in order. A part that moves towards
/// the end can only overwrite parts after it, so those go last to first. By then every
/// part of the file is in its place, and inserted text can fill the gaps.
fn in_place_order(runs: Vec<Run>) -> Vec<Run> {
    let towards_start = |r: &&Run| r.original.is_some_and(|from| from > r.at);
    let towards_end = |r: &&Run| r.original.is_some_and(|from| from < r.at);
    let mut order: Vec<Run> = runs.iter().filter(towards_start).copied().collect();
    order.extend(runs.iter().rev().filter(towards_end));
    order.extend(runs.iter().filter(|r| r.original.is_none()));
    order
}

/// Makes the file longer before anything in it changes, because that is when the disk
/// can be full.
fn reserve(file: &mut impl Target, old: u64, new: u64) -> io::Result<()> {
    let zeros = vec![0; CHUNK as usize];
    let mut at = old;
    while at < new {
        let len = (new - at).min(CHUNK);
        if let Err(e) = file.write_at(at, &zeros[..len as usize]) {
            file.set_len(old)?;
            return Err(e);
        }
        at += len;
    }
    if new > old {
        file.sync_all()?;
    }
    Ok(())
}

fn copy(
    io: &IoCtx,
    doc: &Snapshot,
    file: &mut impl Target,
    run: Run,
    progress: &SaveProgress,
) -> io::Result<()> {
    let chunks = run.len.div_ceil(CHUNK);
    let backwards = run.original.is_some_and(|from| from < run.at);
    let mut buf = Vec::new();
    for i in 0..chunks {
        let i = if backwards { chunks - 1 - i } else { i };
        let from = run.at + i * CHUNK;
        let to = (run.at + run.len).min(from + CHUNK);
        doc.read(io, from, to, &mut buf)?;
        file.write_at(from, &buf)?;
        progress.add(to - from);
    }
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use otworz_storage::OsFile;
    use otworz_text::cache::CacheBudget;
    use otworz_text::document::Document;
    use proptest::prelude::*;

    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(bytes: &[u8]) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "otworz-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn open(io: &IoCtx, path: &Path) -> (Document, Stamp) {
        let file = OsFile::open(io, path).unwrap();
        let stamp = file.stamp().clone();
        (
            Document::new(Arc::new(file), CacheBudget::new(1 << 20)),
            stamp,
        )
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(60))]
        // covers: FR-SAVE-2, FR-SAVE-3, FR-ENC-1
        #[test]
        fn every_way_of_saving_writes_the_document(
            size in 0..3_500_000_usize,
            edits in prop::collection::vec(
                (any::<prop::sample::Index>(), 0..1_200_000_usize, 0..1_200_000_usize, any::<bool>()),
                0..7,
            ),
        ) {
            let io = IoCtx::for_background_thread();
            // Every 4 bytes are different, so misplaced ones are noticed.
            let words = |from: u32, len: usize| -> Vec<u8> {
                (from..).flat_map(u32::to_le_bytes).take(len).collect()
            };
            let mut model = words(0, size);
            let (file, replaced) = (Temp::new(&model), Temp::new(b"another file"));
            let (mut doc, opened) = open(&io, &file.0);
            for (i, (at, old, new, small)) in edits.iter().enumerate() {
                let scale = if *small { 50_000 } else { 1 };
                let start = at.index(model.len() + 1);
                let end = (start + old / scale).min(model.len());
                let bytes = words((i as u32 + 1) << 28, new / scale);
                doc.replace(&io, start as u64..end as u64, &bytes).unwrap();
                model.splice(start..end, bytes);
            }
            let progress = SaveProgress::default();
            let mode = SaveMode::Overwrite { opened: Some(opened.clone()) };
            // A file that is not the opened one gets everything.
            save(&io, &doc.snapshot(), &replaced.0, &mode, &progress).unwrap();
            prop_assert!(std::fs::read(&replaced.0).unwrap() == model);
            prop_assert_eq!(progress.written(), model.len() as u64);
            // So does any file, if the document was opened from none.
            let unopened = Temp::new(b"x");
            let new = SaveMode::Overwrite { opened: None };
            save(&io, &doc.snapshot(), &unopened.0, &new, &SaveProgress::default()).unwrap();
            prop_assert!(std::fs::read(&unopened.0).unwrap() == model);

            let copy = Temp::new(b"");
            let as_new = SaveMode::Replace { expected: Expected::Anything, check_space: true };
            save(&io, &doc.snapshot(), &copy.0, &as_new, &progress).unwrap();
            prop_assert!(std::fs::read(&copy.0).unwrap() == model);

            let stamp = save(&io, &doc.snapshot(), &file.0, &mode, &progress).unwrap();
            prop_assert!(std::fs::read(&file.0).unwrap() == model);
            prop_assert_eq!(stamp.id, opened.id);
        }
    }

    // covers: FR-SAVE-2, FR-EDIT-2
    #[test]
    fn the_document_still_works_after_its_file_was_replaced() {
        let io = IoCtx::for_background_thread();
        let file = Temp::new(b"one two");
        let (mut doc, opened) = open(&io, &file.0);
        let before = doc.version();
        doc.replace(&io, 0..3, b"1").unwrap();
        let progress = SaveProgress::default();
        let mode = SaveMode::Replace {
            expected: Expected::File(opened),
            check_space: true,
        };
        let stamp = save(&io, &doc.snapshot(), &file.0, &mode, &progress).unwrap();
        assert_eq!(std::fs::read(&file.0).unwrap(), b"1 two");
        doc.restore(&before);
        let mode = SaveMode::Replace {
            expected: Expected::File(stamp),
            check_space: true,
        };
        save(&io, &doc.snapshot(), &file.0, &mode, &progress).unwrap();
        assert_eq!(std::fs::read(&file.0).unwrap(), b"one two");
    }

    // covers: FR-SAVE-3, FR-SAVE-5, NFR-REL-3
    #[test]
    fn overwriting_is_refused_when_content_is_lost_already() {
        let io = IoCtx::for_background_thread();
        let file = Temp::new(b"one two");
        let (doc, opened) = open(&io, &file.0);
        std::fs::write(&file.0, b"one").unwrap();
        let mode = SaveMode::Overwrite {
            opened: Some(opened),
        };
        let saved = save(
            &io,
            &doc.snapshot(),
            &file.0,
            &mode,
            &SaveProgress::default(),
        );
        assert!(saved.is_err());
        assert_eq!(std::fs::read(&file.0).unwrap(), b"one");
    }

    // covers: FR-SAVE-1
    #[test]
    fn cancelling_leaves_the_file_alone() {
        let io = IoCtx::for_background_thread();
        let file = Temp::new(b"one two");
        let (doc, opened) = open(&io, &file.0);
        let progress = SaveProgress::default();
        progress.cancel();
        let mode = SaveMode::Replace {
            expected: Expected::File(opened.clone()),
            check_space: true,
        };
        assert!(save(&io, &doc.snapshot(), &file.0, &mode, &progress).is_err());
        assert_eq!(Stamp::of(&io, &file.0).unwrap(), opened);
    }
}

/// The same writing code against a simulated disk that fails on purpose
/// (docs/testing.md §5, §7.3).
#[cfg(test)]
mod faults {
    use std::sync::Arc;

    use otworz_testkit::{Faults, SimDisk};
    use otworz_text::cache::CacheBudget;
    use otworz_text::document::Document;
    use proptest::prelude::*;

    use super::*;

    /// Every 4 bytes differ, so a misplaced byte is noticed.
    fn words(from: u32, len: usize) -> Vec<u8> {
        (from..).flat_map(u32::to_le_bytes).take(len).collect()
    }

    /// A document read from `disk`, with `edits` applied, and what it must contain.
    fn edited(disk: &SimDisk, edits: &[(usize, usize, usize)]) -> (Document, Vec<u8>) {
        let io = IoCtx::for_background_thread();
        let mut model = disk.bytes();
        // The smallest cache, so that most reads reach the disk while it is written.
        let mut doc = Document::new(Arc::new(disk.reader()), CacheBudget::new(0));
        for (i, (at, old, new)) in edits.iter().enumerate() {
            let start = at % (model.len() + 1);
            let end = (start + old).min(model.len());
            let bytes = words((i as u32 + 1) << 28, *new);
            doc.replace(&io, start as u64..end as u64, &bytes).unwrap();
            model.splice(start..end, bytes);
        }
        (doc, model)
    }

    fn edits() -> impl Strategy<Value = Vec<(usize, usize, usize)>> {
        prop::collection::vec(
            (any::<usize>(), 0..1_500_000_usize, 0..1_500_000_usize),
            0..6,
        )
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(64))]

        // covers: FR-SAVE-3, FR-SAVE-5, NFR-REL-1
        #[test]
        fn an_in_place_save_survives_any_failed_operation(
            size in 0..4_000_000_usize,
            edits in edits(),
            fail_at in any::<prop::sample::Index>(),
            kind in prop::sample::select(vec![io::ErrorKind::Other, io::ErrorKind::StorageFull]),
        ) {
            let io = IoCtx::for_background_thread();
            let original = words(0, size);
            // Counts the operations of a save that does not fail.
            let disk = SimDisk::new(&original, Faults::default());
            let (doc, model) = edited(&disk, &edits);
            let snapshot = doc.snapshot();
            let mut target = disk.clone();
            let progress = SaveProgress::default();
            let size = size as u64;
            write_in_place(&io, &snapshot, &mut target, size, Some(size), &progress).unwrap();
            prop_assert!(disk.bytes() == model, "the in-place order loses bytes");
            let operations = disk.operations();

            let fail_at = fail_at.index(operations);
            let faults = Faults { fail_at: Some((fail_at, kind)), ..Faults::default() };
            let disk = SimDisk::new(&original, faults);
            let (doc, _) = edited(&disk, &edits);
            let mut target = disk.clone();
            let result = write_in_place(
                &io, &doc.snapshot(), &mut target, size, Some(size), &SaveProgress::default(),
            );
            prop_assert_eq!(result.unwrap_err().kind(), kind);
            // Growing comes first, in writes and a sync, and a failure there is taken
            // back. Only after that does the file change.
            let growing = (model.len() as u64).saturating_sub(size).div_ceil(CHUNK) as usize;
            if fail_at < growing {
                prop_assert!(disk.bytes() == original, "a failure while growing is taken back");
                prop_assert_eq!(disk.operations(), fail_at + 2, "nothing but the undo follows");
            } else {
                prop_assert_eq!(disk.operations(), fail_at + 1, "nothing follows a failure");
            }
        }

        // covers: FR-SAVE-5, NFR-REL-1
        #[test]
        fn a_full_disk_stops_an_in_place_save_before_anything_changes(
            size in 0..3_000_000_usize,
            edits in edits(),
            room in any::<prop::sample::Index>(),
        ) {
            let io = IoCtx::for_background_thread();
            let original = words(0, size);
            let disk = SimDisk::new(&original, Faults::default());
            let (_, model) = edited(&disk, &edits);
            prop_assume!(model.len() > size);
            let capacity = (size + room.index(model.len() - size)) as u64;
            let disk = SimDisk::new(&original, Faults { capacity: Some(capacity), ..Faults::default() });
            let (doc, _) = edited(&disk, &edits);
            let mut target = disk.clone();
            let size = size as u64;
            let result = write_in_place(
                &io, &doc.snapshot(), &mut target, size, Some(size), &SaveProgress::default(),
            );
            prop_assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
            prop_assert!(disk.bytes() == original);
        }

        // covers: FR-SAVE-2, FR-SAVE-5
        #[test]
        fn a_new_file_gets_every_byte_through_short_writes_or_reports_a_full_disk(
            size in 0..3_000_000_usize,
            max_write in 1..100_000_usize,
            capacity in prop::option::of(0..3_000_000_u64),
        ) {
            let io = IoCtx::for_background_thread();
            let content = words(7, size);
            let source = SimDisk::new(&content, Faults::default());
            let doc = Document::new(Arc::new(source.reader()), CacheBudget::new(1 << 20));
            let faults = Faults { capacity, max_write: Some(max_write), ..Faults::default() };
            let disk = SimDisk::new(b"", faults);
            let mut out = disk.clone();
            let progress = SaveProgress::default();
            match write_new(&io, &doc.snapshot(), &mut out, &progress) {
                Ok(()) => {
                    prop_assert!(disk.bytes() == content);
                    prop_assert_eq!(progress.written(), size as u64);
                }
                Err(e) => {
                    prop_assert_eq!(e.kind(), io::ErrorKind::StorageFull);
                    prop_assert!(capacity.is_some_and(|c| c < size as u64));
                }
            }
        }
    }

    // covers: FR-SAVE-5, FR-FIND-4
    #[test]
    fn after_replace_all_only_a_new_file_is_written() {
        use otworz_search::{Needle, ReplaceAll, Replacement};
        use otworz_text::charset::Charset;

        let io = IoCtx::for_background_thread();
        let original = b"one two one".to_vec();
        let disk = SimDisk::new(&original, Faults::default());
        let (mut doc, _) = edited(&disk, &[]);
        let needle = Arc::new(Needle::new("one", false, Charset::Utf8).unwrap());
        let replacement = Arc::new(Replacement::new("1", needle).unwrap());
        let mut job = ReplaceAll::new(doc.snapshot(), replacement);
        while job.step(&io).unwrap() {}
        assert!(
            doc.apply_transform(&io, &doc.version(), job.finish())
                .unwrap()
        );

        let mut target = disk.clone();
        let size = original.len() as u64;
        let progress = SaveProgress::default();
        let refused = write_in_place(
            &io,
            &doc.snapshot(),
            &mut target,
            size,
            Some(size),
            &progress,
        );
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(disk.operations(), 0, "nothing was written");

        let mut new = Vec::new();
        write_new(&io, &doc.snapshot(), &mut new, &progress).unwrap();
        assert_eq!(new, b"1 two 1");
    }

    // covers: FR-SAVE-3
    #[test]
    fn growing_is_durable_before_the_first_byte_of_the_file_changes() {
        let io = IoCtx::for_background_thread();
        let original = words(0, 300_000);
        let insert = [(0, 0, 2_500_000)];
        // Fails the first write after growing, which takes 3 writes of zeros and a sync.
        let faults = Faults {
            fail_at: Some((4, io::ErrorKind::Other)),
            ..Faults::default()
        };
        let disk = SimDisk::new(&original, faults);
        let (doc, model) = edited(&disk, &insert);
        let mut target = disk.clone();
        let size = original.len() as u64;
        let progress = SaveProgress::default();
        let result = write_in_place(
            &io,
            &doc.snapshot(),
            &mut target,
            size,
            Some(size),
            &progress,
        );
        assert!(result.is_err());
        let mut grown = original;
        grown.resize(model.len(), 0);
        assert!(
            disk.after_crash() == grown,
            "a crash now finds the old bytes, then zeros"
        );
    }
}

use std::sync::Arc;

use otworz_testkit::SimFile;
use proptest::prelude::*;

use super::*;
use crate::CacheBudget;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "otworz-editor-journal-{}-{name}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn io() -> IoCtx {
    IoCtx::for_background_thread()
}

fn view_of(file: &Arc<SimFile>) -> FileView {
    FileView::new(file.clone(), CacheBudget::new(1 << 20))
}

fn identity(file: &SimFile) -> Identity {
    Identity::of_file(&io(), file, None).unwrap()
}

fn content(view: &mut FileView) -> Vec<u8> {
    let size = view.size();
    view.doc.read(&io(), 0..size).unwrap()
}

/// What a crash leaves, recovered on top of `file`.
fn recover(bytes: &[u8], file: &Arc<SimFile>) -> Option<Vec<u8>> {
    let recovered = decode(bytes).unwrap();
    assert_eq!(recovered.identity, Some(identity(file)));
    let mut view = view_of(file);
    view.apply(&io(), &recovered).unwrap();
    recovered.has_changes().then(|| content(&mut view))
}

fn text(max: usize) -> impl Strategy<Value = Vec<u8>> {
    let byte = prop_oneof![2 => Just(b'\n'), 8 => any::<u8>()];
    prop::collection::vec(byte, 0..max)
}

#[derive(Clone, Debug)]
enum Op {
    Replace(usize, usize, Vec<u8>),
    Remember,
    Restore(usize),
    /// Writes the journal.
    Update,
    Save,
    /// Replace All, of a regex with groups or of a text.
    ReplaceAll(bool),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        10 => (any::<usize>(), 0..40_usize, text(16))
            .prop_map(|(at, len, bytes)| Op::Replace(at, len, bytes)),
        2 => Just(Op::Remember),
        2 => any::<usize>().prop_map(Op::Restore),
        4 => Just(Op::Update),
        1 => Just(Op::Save),
        1 => any::<bool>().prop_map(Op::ReplaceAll),
    ]
}

proptest! {
    #![proptest_config(otworz_testkit::proptest_config(64))]

    // covers: FR-SAVE-7, FR-FIND-4
    #[test]
    fn a_journal_brings_back_what_was_last_written(
        original in text(2000),
        ops in prop::collection::vec(op(), 1..60),
        cut in any::<usize>(),
    ) {
        let dir = Dir::new("random");
        let opened = Arc::new(SimFile::new(&original));
        let mut view = view_of(&opened);
        let name = Name::File("/a/file.txt".into());
        let mut journal = Journal::new(dir.0.clone(), name.clone(), Some(identity(&opened)));
        // The file at the path, and the bytes each written state describes.
        let mut on_disk = opened.clone();
        let mut model = original.clone();
        let mut versions = vec![(view.version(), model.clone())];
        let mut written: Vec<Vec<u8>> = Vec::new();
        for op in ops {
            match op {
                Op::Replace(at, len, bytes) => {
                    let start = at % (model.len() + 1);
                    let end = (start + len).min(model.len());
                    view.doc.replace(&io(), start as u64..end as u64, &bytes).unwrap();
                    model.splice(start..end, bytes);
                }
                Op::Remember => versions.push((view.version(), model.clone())),
                // Also back past a save: those bytes are copied into the journal.
                Op::Restore(i) => {
                    let (version, bytes) = &versions[i % versions.len()];
                    view.doc.restore(version);
                    model.clone_from(bytes);
                }
                Op::Update => {
                    journal.update(&io(), &view).unwrap();
                    match journal.written(&io()).unwrap() {
                        Some(bytes) => {
                            prop_assert_eq!(recover(&bytes, &on_disk), Some(model.clone()));
                            written.push(bytes);
                        }
                        None => prop_assert_eq!(&model, &content_of(&on_disk)),
                    }
                }
                Op::ReplaceAll(regex) => {
                    let (pattern, with) = if regex { (r"(\n)(.)", "$2$1$1") } else { ("\n", "") };
                    let needle = if regex {
                        Needle::regex(pattern, false, Charset::Utf8)
                    } else {
                        Needle::new(pattern, false, Charset::Utf8)
                    };
                    let replacement = Replacement::new(with, Arc::new(needle.unwrap())).unwrap();
                    let replacement = Arc::new(replacement);
                    let mut job = ReplaceAll::new(view.snapshot(), replacement.clone());
                    while job.step(&io()).unwrap() {}
                    let version = view.version();
                    prop_assert!(view.replace_all(&io(), &version, job.finish()).unwrap());
                    model = replace_all(&replacement, &model);
                }
                Op::Save => {
                    on_disk = Arc::new(SimFile::new(&model));
                    let version = view.version();
                    view.history.saved(version.clone());
                    journal.saved(name.clone(), identity(&on_disk), &version, view.next_transform_id());
                    written.clear();
                }
            }
        }
        // A crash can tear the last write: an earlier state comes back, or none.
        if let Some(last) = written.last() {
            let cut = cut % (last.len() + 1);
            let torn = &last[..cut];
            if let Ok(recovered) = decode(torn) {
                let mut again = view_of(&on_disk);
                again.apply(&io(), &recovered).unwrap();
                if recovered.has_changes() {
                    let bytes = content(&mut again);
                    let earlier = written.iter().any(|w| recover(w, &on_disk) == Some(bytes.clone()));
                    prop_assert!(earlier, "a state that was written");
                }
            }
        }
        journal.remove(&io()).unwrap();
        prop_assert_eq!(std::fs::read_dir(&dir.0).map_or(0, Iterator::count), 0);
    }
}

/// Replacing in the whole text at once.
fn replace_all(replacement: &Replacement, text: &[u8]) -> Vec<u8> {
    let needle = replacement.needle();
    let mut scratch = otworz_search::Scratch::default();
    let mut groups = replacement.groups();
    let hay = needle.hay(text, &mut scratch);
    let (mut out, mut at) = (Vec::new(), 0);
    while let Some(m) = needle.find_within(&hay, at, &mut u64::MAX.clone()).unwrap() {
        out.extend_from_slice(&text[at..m.start]);
        at = m.end;
        replacement.expand(&mut groups, &hay, m, &mut out);
    }
    out.extend_from_slice(&text[at..]);
    out
}

fn content_of(file: &SimFile) -> Vec<u8> {
    let mut bytes = vec![0; file.size() as usize];
    file.read_exact_at(&io(), 0, &mut bytes).unwrap();
    bytes
}

// covers: FR-SAVE-7
#[test]
fn a_damaged_record_ends_the_journal_and_a_changed_file_is_noticed() {
    let dir = Dir::new("damaged");
    let file = Arc::new(SimFile::new(b"hello world"));
    let mut view = view_of(&file);
    let mut journal = Journal::new(dir.0.clone(), Name::File("f".into()), Some(identity(&file)));
    view.doc.replace(&io(), 0..5, b"HELLO").unwrap();
    journal.update(&io(), &view).unwrap();
    let first = journal.written(&io()).unwrap().unwrap();
    view.doc.replace(&io(), 6..11, b"there").unwrap();
    journal.update(&io(), &view).unwrap();
    let mut both = journal.written(&io()).unwrap().unwrap();
    assert_eq!(recover(&both, &file).unwrap(), b"HELLO there");
    let last = both.len() - 1;
    both[last] ^= 1;
    assert_eq!(
        recover(&both, &file).unwrap(),
        b"HELLO world",
        "the checksum"
    );
    assert_eq!(recover(&first, &file).unwrap(), b"HELLO world");

    let header_only = &first[..first.len() - 60];
    let recovered = decode(header_only).unwrap();
    assert!(!recovered.has_changes());
    assert_eq!(recovered.name, Name::File("f".into()));
    assert!(decode(b"OTWZJRNX").is_err());
    assert!(decode(&first[..10]).is_err(), "no header");

    let changed = SimFile::new(b"hello World");
    assert_ne!(
        identity(&changed),
        identity(&file),
        "same size, other bytes"
    );
    let touched = Identity::of_file(&io(), &*file, Some(UNIX_EPOCH)).unwrap();
    assert_ne!(touched, identity(&file), "same bytes, other time");
}

// covers: FR-SAVE-7
#[test]
fn the_journal_goes_when_nothing_is_unsaved_and_stays_small() {
    let dir = Dir::new("small");
    let file = Arc::new(SimFile::new(&[b'x'; 100_000]));
    let mut view = view_of(&file);
    let mut journal = Journal::new(dir.0.clone(), Name::File("f".into()), Some(identity(&file)));
    journal.update(&io(), &view).unwrap();
    assert!(journal.path().is_none(), "nothing to keep yet");
    let saved = view.version();
    let mut model = content(&mut view);
    let mut largest = 0;
    for i in 0..3000_u64 {
        // Many pieces, so that every state is large.
        let at = (i * 7919) % model.len() as u64;
        view.doc.replace(&io(), at..at + 1, b"y").unwrap();
        model[at as usize] = b'y';
        assert!(journal.is_behind(&view));
        journal.update(&io(), &view).unwrap();
        assert!(!journal.is_behind(&view));
        largest = largest.max(std::fs::metadata(journal.path().unwrap()).unwrap().len());
    }
    let path = journal.path().unwrap().to_owned();
    assert_eq!(
        recover(&journal.written(&io()).unwrap().unwrap(), &file).unwrap(),
        model
    );
    let last_state = 6000 * PART_SIZE as u64;
    assert!(
        largest < 3 * last_state + SLACK,
        "written again from scratch: {largest}"
    );

    view.doc.restore(&saved);
    journal.update(&io(), &view).unwrap();
    assert!(
        journal.path().is_none() && !path.exists(),
        "undone to what is saved"
    );
}

// covers: FR-SAVE-7
#[test]
fn an_untitled_document_is_journalled_too() {
    let dir = Dir::new("untitled");
    let nothing = Arc::new(SimFile::new(b""));
    let mut view = view_of(&nothing);
    let name = Name::Untitled("Untitled 2".into());
    let mut journal = Journal::new(dir.0.clone(), name.clone(), None);
    view.doc.replace(&io(), 0..0, b"notes").unwrap();
    journal.update(&io(), &view).unwrap();
    let bytes = journal.written(&io()).unwrap().unwrap();
    let recovered = decode(&bytes).unwrap();
    assert_eq!((recovered.name.clone(), recovered.identity), (name, None));
    let mut again = view_of(&nothing);
    again.apply(&io(), &recovered).unwrap();
    assert_eq!(content(&mut again), b"notes");
    assert!(again.is_modified());
}

// covers: FR-SAVE-7
#[test]
fn bringing_back_too_much_that_a_save_removed_is_reported() {
    let dir = Dir::new("copied");
    let big = vec![b'z'; (MAX_COPIED + 10) as usize];
    let file = Arc::new(SimFile::new(&big));
    let mut view = view_of(&file);
    let mut journal = Journal::new(dir.0.clone(), Name::File("f".into()), Some(identity(&file)));
    let before = view.version();
    view.doc.replace(&io(), 0..MAX_COPIED + 5, b"").unwrap();
    let version = view.version();
    view.history.saved(version.clone());
    let saved = SimFile::new(b"zzzzz");
    journal.saved(Name::File("f".into()), identity(&saved), &version, 0);
    view.doc.restore(&before);
    let error = journal.update(&io(), &view).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::QuotaExceeded);
    view.doc.restore(&version);
    journal.update(&io(), &view).unwrap();
    assert!(journal.path().is_none());
}

// covers: FR-SAVE-7
#[test]
fn leftovers_are_found_by_their_headers() {
    let dir = Dir::new("find");
    let file = Arc::new(SimFile::new(b"abc"));
    let mut view = view_of(&file);
    let name = Name::File("/some/where/abc.txt".into());
    let mut journal = Journal::new(dir.0.clone(), name.clone(), None);
    assert!(journal.wants_identity());
    journal.set_identity(identity(&file));
    view.doc.replace(&io(), 3..3, b"d").unwrap();
    journal.update(&io(), &view).unwrap();
    std::fs::write(dir.0.join("other.journal"), b"OTWZJRNL nonsense").unwrap();
    assert!(
        find(&io(), &dir.0).unwrap().is_empty(),
        "held by its document"
    );
    drop(journal); // as in a crash
    let mut found = find(&io(), &dir.0).unwrap();
    assert_eq!(found.len(), 1, "not the nonsense");
    let found = &mut found[0];
    assert_eq!(
        (&found.name, found.identity),
        (&name, Some(identity(&file)))
    );
    let recovered = found.read(&io()).unwrap();
    let mut again = view_of(&file);
    again.apply(&io(), &recovered).unwrap();
    assert_eq!(content(&mut again), b"abcd");
}

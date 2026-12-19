//! Differential test: the piece tree must behave exactly like `Vec<u8>`.

use std::sync::{Arc, Mutex};

use proptest::prelude::*;
use s2_piece_tree::cache::PageCache;
use s2_piece_tree::{Document, MemSource, Snapshot};

#[derive(Clone, Debug)]
enum Op {
    Insert { at: f64, bytes: Vec<u8> },
    Delete { at: f64, len: u64 },
    Snapshot,
}

fn op() -> impl Strategy<Value = Op> {
    // Bytes biased towards '\n', '\r' and invalid UTF-8 to hit boundary cases.
    let byte = prop_oneof![
        4 => b'a'..=b'z',
        2 => Just(b'\n'),
        1 => Just(b'\r'),
        1 => Just(0xFFu8),
        1 => Just(0xE2u8),
    ];
    prop_oneof![
        6 => (0.0..=1.0f64, prop::collection::vec(byte, 1..12))
            .prop_map(|(at, bytes)| Op::Insert { at, bytes }),
        3 => (0.0..=1.0f64, 1..40u64).prop_map(|(at, len)| Op::Delete { at, len }),
        1 => Just(Op::Snapshot),
    ]
}

fn run(original: Vec<u8>, ops: Vec<Op>, fanout: usize, page: usize) {
    let cache = Arc::new(Mutex::new(PageCache::new(page, page * 3)));
    let mut doc = Document::open(Arc::new(MemSource(original.clone())), cache, fanout);
    let mut model = original;
    let mut snapshots: Vec<(Snapshot, Vec<u8>)> = Vec::new();
    for op in ops {
        match op {
            Op::Insert { at, bytes } => {
                let pos = (at * model.len() as f64) as usize;
                doc.insert(pos as u64, &bytes);
                model.splice(pos..pos, bytes);
            }
            Op::Delete { at, len } => {
                let pos = (at * model.len() as f64) as usize;
                let end = (pos + len as usize).min(model.len());
                doc.delete(pos as u64..end as u64);
                model.drain(pos..end);
            }
            Op::Snapshot => snapshots.push((doc.snapshot(), model.clone())),
        }
        doc.tree().check_invariants().unwrap();
        assert_eq!(doc.len(), model.len() as u64);
    }
    let snap = doc.snapshot();
    assert_eq!(snap.to_vec().unwrap(), model);
    // Newline counts are exact once no original bytes remain unscanned.
    if let Some(n) = snap.newlines() {
        assert_eq!(n, model.iter().filter(|&&b| b == b'\n').count() as u64);
    }
    // Every partial read matches.
    for start in (0..model.len()).step_by(7) {
        let mut buf = vec![0; 13];
        let n = snap.read(start as u64, &mut buf).unwrap();
        assert_eq!(&buf[..n], &model[start..(start + 13).min(model.len())]);
    }
    // Snapshots are immutable.
    for (s, expected) in snapshots {
        assert_eq!(s.to_vec().unwrap(), expected);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    /// Small fan-out and pages force splits, merges and page-boundary reads.
    #[test]
    fn matches_vec_small_fanout(
        original in prop::collection::vec(any::<u8>(), 0..300),
        ops in prop::collection::vec(op(), 0..200),
    ) {
        run(original, ops, 4, 16);
    }

    #[test]
    fn matches_vec_default_fanout(
        original in prop::collection::vec(any::<u8>(), 0..2000),
        ops in prop::collection::vec(op(), 0..400),
    ) {
        run(original, ops, 64, 64);
    }
}

#[test]
fn newlines_known_for_added_only_documents() {
    let cache = Arc::new(Mutex::new(PageCache::new(16, 64)));
    let mut doc = Document::open(Arc::new(MemSource(Vec::new())), cache, 4);
    for i in 0..1000u64 {
        doc.insert(i * 2 / 3, if i % 3 == 0 { b"\n" } else { b"x" });
    }
    let snap = doc.snapshot();
    let model = snap.to_vec().unwrap();
    assert_eq!(snap.newlines(), Some(model.iter().filter(|&&b| b == b'\n').count() as u64));
    doc.delete(100..900);
    let snap = doc.snapshot();
    let model = snap.to_vec().unwrap();
    assert_eq!(snap.newlines(), Some(model.iter().filter(|&&b| b == b'\n').count() as u64));
}

#[test]
fn typing_coalesces_into_one_piece() {
    let cache = Arc::new(Mutex::new(PageCache::new(4096, 1 << 20)));
    let mut doc = Document::open(Arc::new(MemSource(vec![b'.'; 10_000])), cache, 64);
    for i in 0..100_000u64 {
        doc.insert(5_000 + i, b"k");
    }
    // Original split in two around one typed run.
    assert_eq!(doc.tree().piece_count(), 3);
}

#[test]
fn delete_everything_then_insert() {
    let cache = Arc::new(Mutex::new(PageCache::new(16, 64)));
    let mut doc = Document::open(Arc::new(MemSource(b"hello world".to_vec())), cache, 4);
    for i in 0..200u64 {
        doc.insert(i % 7, b"ab");
    }
    let len = doc.len();
    doc.delete(0..len);
    doc.tree().check_invariants().unwrap();
    assert!(doc.is_empty());
    doc.insert(0, b"x");
    assert_eq!(doc.snapshot().to_vec().unwrap(), b"x");
}

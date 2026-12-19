//! Kills a process at random points while it saves, and checks that the file is always
//! entirely old or entirely new (docs/testing.md §7.4).
//!
//! `KILLS=500` sets how often, `SEED=<n>` repeats the choice of moments. The moments
//! themselves also depend on the machine, so a failure may need several runs to return.
//! This is about killed processes. It says nothing about power loss.

// The helpers here are test code too, which `allow-unwrap-in-tests` does not see.
#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use otworz_editor::{SaveMode, SaveProgress, save};
use otworz_storage::save::Expected;
use otworz_storage::{IoCtx, OsFile, Stamp};
use otworz_text::cache::CacheBudget;
use otworz_text::document::Document;

const BLOCKS: u64 = 128;
/// In every version, one of so many blocks is new.
const AGE: u64 = 8;

/// Set for the process that saves, to the directory and the version of the file in it.
const CHILD_DIR: &str = "OTWORZ_TEST_KILLED_SAVES_DIR";
const CHILD_VERSION: &str = "OTWORZ_TEST_KILLED_SAVES_VERSION";

fn mix(n: u64) -> u64 {
    let n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    n ^ (n >> 31)
}

/// Block `i` of a version. Blocks change at different times and have different lengths,
/// so a save moves old parts of the file and puts new ones between them.
fn block(version: u64, i: u64) -> Vec<u8> {
    let id = mix(i << 32 | ((version + i) / AGE));
    let words = 6_000 + id % 4_000;
    (0..words)
        .flat_map(|w| (id.wrapping_add(w)).to_le_bytes())
        .collect()
}

fn content(version: u64) -> Vec<u8> {
    let mut bytes = version.to_le_bytes().to_vec();
    (0..BLOCKS).for_each(|i| bytes.extend(block(version, i)));
    bytes
}

/// The process that is killed. Does nothing when it runs as an ordinary test.
#[test]
fn saves_until_it_is_killed() {
    let (Some(dir), Ok(version)) = (
        std::env::var_os(CHILD_DIR).map(PathBuf::from),
        std::env::var(CHILD_VERSION),
    ) else {
        return;
    };
    let mut version: u64 = version.parse().unwrap();
    let io = IoCtx::for_background_thread();
    let path = dir.join("file");
    let mut stamp = Stamp::of(&io, &path).unwrap();
    let file = Arc::new(OsFile::open(&io, &path).unwrap());
    let mut doc = Document::new(file, CacheBudget::new(1 << 20));
    loop {
        // The same document is saved again and again, as in the app.
        let mut at = 8;
        for i in 0..BLOCKS {
            let (old, new) = (block(version, i), block(version + 1, i));
            if old != new {
                doc.replace(&io, at..at + old.len() as u64, &new).unwrap();
            }
            at += new.len() as u64;
        }
        version += 1;
        doc.replace(&io, 0..8, &version.to_le_bytes()).unwrap();
        let mode = SaveMode::Replace {
            expected: Expected::File(stamp),
            check_space: true,
        };
        let progress = SaveProgress::default();
        let doc = doc.snapshot();
        tell("saving", version);
        stamp = save(&io, &doc, &path, &mode, &progress).unwrap();
        tell("saved", version);
    }
}

fn tell(what: &str, version: u64) {
    let mut out = std::io::stdout().lock();
    // The test harness may have left an unfinished line.
    writeln!(out, "\n{what} {version}").unwrap();
    out.flush().unwrap();
}

struct Child {
    process: std::process::Child,
    reader: std::thread::JoinHandle<()>,
    /// The last versions that the process reported.
    saving: Arc<AtomicU64>,
    saved: Arc<AtomicU64>,
    ended: Arc<AtomicBool>,
}

impl Child {
    fn start(dir: &Path, version: u64) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "saves_until_it_is_killed", "--nocapture"])
            .env(CHILD_DIR, dir)
            .env(CHILD_VERSION, version.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let saving = Arc::new(AtomicU64::new(version));
        let saved = Arc::new(AtomicU64::new(version));
        let ended = Arc::new(AtomicBool::new(false));
        let out = BufReader::new(process.stdout.take().unwrap());
        let reader = std::thread::spawn({
            let (saving, saved, ended) = (saving.clone(), saved.clone(), ended.clone());
            move || {
                for line in out.lines() {
                    let line = line.unwrap();
                    if let Some(version) = line.strip_prefix("saved ") {
                        saved.store(version.parse().unwrap(), SeqCst);
                    } else if let Some(version) = line.strip_prefix("saving ") {
                        saving.store(version.parse().unwrap(), SeqCst);
                    }
                }
                ended.store(true, SeqCst);
            }
        });
        Self {
            process,
            reader,
            saving,
            saved,
            ended,
        }
    }

    /// Waits until `version` is reported. Returns how many turns of the loop that took,
    /// which serves as a clock.
    fn wait_for(&self, reported: &AtomicU64, version: u64) -> u64 {
        let mut turns = 0;
        while reported.load(SeqCst) < version {
            assert!(!self.ended.load(SeqCst), "the saving process has failed");
            std::hint::spin_loop();
            turns += 1;
        }
        turns
    }

    /// Returns the last version reported as saved.
    fn kill(mut self) -> u64 {
        assert!(!self.ended.load(SeqCst), "the saving process has failed");
        self.process.kill().unwrap();
        self.process.wait().unwrap();
        self.reader.join().unwrap();
        self.saved.load(SeqCst)
    }
}

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |n| n.parse().unwrap())
}

// covers: NFR-REL-1, FR-SAVE-2
#[test]
fn a_killed_save_leaves_the_old_or_the_new_file() {
    let kills = number("KILLS", 20);
    let seed = number("SEED", u64::from(std::process::id()));
    let dir = Temp(std::env::temp_dir().join(format!("otworz-killed-{}", std::process::id())));
    std::fs::create_dir(&dir.0).unwrap();
    let path = dir.0.join("file");
    let mut version = 0;
    std::fs::write(&path, content(version)).unwrap();

    // Where the kills hit, as seen from what they left behind.
    let (mut before, mut partly, mut written, mut after) = (0, 0, 0, 0);
    for kill in 0..kills {
        let child = Child::start(&dir.0, version);
        child.wait_for(&child.saving, version + 1);
        let one_save = child.wait_for(&child.saved, version + 1);
        child.wait_for(&child.saving, version + 2);
        // A bit longer than a save, to also hit its end.
        let wait = mix(seed.wrapping_mul(1_000_003).wrapping_add(kill)) % (one_save * 5 / 4 + 1);
        for _ in 0..wait {
            // The same work as in `wait_for`, so that it takes as long.
            assert!(!child.ended.load(SeqCst) && child.saved.load(SeqCst) > 0);
            std::hint::spin_loop();
        }
        let reported = child.kill();

        let found = std::fs::read(&path).unwrap();
        let place = format!("kill {kill} with SEED={seed}, after version {reported}");
        assert!(found.len() > 8, "{place}: the file is cut off");
        version = u64::from_le_bytes(found[..8].try_into().unwrap());
        assert!(
            version == reported || version == reported + 1,
            "{place}: the file has version {version}"
        );
        assert!(found == content(version), "{place}: the file is damaged");

        let others: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|other| *other != path)
            .collect();
        assert!(others.len() <= 1, "{place}: {others:?}");
        match others.first() {
            Some(other) => {
                let full = content(reported + 1).len() as u64;
                if std::fs::metadata(other).unwrap().len() < full {
                    partly += 1;
                } else {
                    written += 1;
                }
            }
            None if version > reported => after += 1,
            None => before += 1,
        }
        // It stays there: the next process has to remove it, or there are two next time.
    }
    let mut report = String::new();
    write!(
        report,
        "{kills} kills: {before} outside a save, {partly} while writing, \
         {written} between writing and renaming, {after} after renaming (SEED={seed})"
    )
    .unwrap();
    writeln!(std::io::stdout(), "{report}").unwrap();
    // Otherwise the test has not shown what it should.
    assert!(partly + written > 0, "no kill hit a save: {report}");
}

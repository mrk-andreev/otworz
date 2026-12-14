//! Background threads of one open file. The UI thread only exchanges messages with
//! them, so slow or hung storage never freezes the window (ADR-0008).
//!
//! Both directions are single slots in which the newest value wins, so nothing grows
//! when one side is slower than the other. Locks are never held during I/O.

use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{Receiver, Sender, channel};
use otworz_editor::journal::{self, Identity, Journal, Name};
use otworz_editor::{
    Action, CacheBudget, CaretPosition, Charset, Conversion, ConvertJob, Converted, Copied,
    FileScan, FileView, Format, Found, LineIndex, Position, ReplaceAll, Replaced, Replacement,
    Request, SaveMode, SaveProgress, SearchCommand, SearchStep, SearchTask, Snapshot, UTF16_LIMIT,
    Utf16, Version, Viewport, save, save_utf16,
};
use otworz_storage::folder::tidy;
use otworz_storage::save::{Expected, SaveError};
use otworz_storage::{FileHandle, IoCtx, OsFile, Stamp};

use crate::args::FileArg;

/// Shared by all tabs and windows (docs/architecture.md §9).
static CACHE_BUDGET: LazyLock<Arc<CacheBudget>> = LazyLock::new(|| CacheBudget::new(64 << 20));

/// Keys pressed while the storage does not answer. More are refused.
const MAX_ACTIONS: usize = 1000;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// How often the crash journal is written while the user edits (ADR-0025). Tests write
/// it as soon as the reader has nothing else to do, so that they need no clock.
const JOURNAL_INTERVAL: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(1)
};

/// Looking for leftover journals locks them for a moment, which must not make another
/// tab miss its own.
static LOOKING_FOR_JOURNALS: Mutex<()> = Mutex::new(());

/// The leftover journals, looked for as the app does, so that tests running side by side
/// do not hide them from each other.
#[cfg(test)]
pub fn leftover_journals(io: &IoCtx) -> Vec<journal::Found> {
    let Some(dir) = journal_dir() else {
        return Vec::new();
    };
    let _looking = lock(&LOOKING_FOR_JOURNALS);
    journal::find(io, &dir).unwrap_or_default()
}

/// News for the UI since it last looked.
#[derive(Debug, Default)]
pub struct Events {
    pub opened: Option<Opened>,
    pub viewport: Option<Result<Viewport, io::Error>>,
    pub details: Option<Details>,
    /// Opening failed, or counting lines did.
    pub open_error: Option<io::Error>,
    pub scan_error: Option<io::Error>,
    /// The answer to the search request with this id.
    pub found: Option<(u64, Option<Found>)>,
    pub search_error: Option<io::Error>,
    /// Text for the clipboard.
    pub copied: Option<Copied>,
    /// The selection, to find it.
    pub to_find: Option<String>,
    /// What the user asked for could not be done, and nothing has changed.
    pub action_error: Option<io::Error>,
    pub saved: Option<Saved>,
    /// The answer to [`Session::check`].
    pub on_disk: Option<io::Result<Stamp>>,
    /// Unsaved changes are not safe from a crash any more.
    pub journal_error: Option<io::Error>,
    /// Replace All is over: how many matches it replaced, or why it did not.
    pub replaced: Option<io::Result<u64>>,
    /// A whole-file conversion finished (FR-ENC-8, ADR-0035).
    pub converted: Option<io::Result<Conversion>>,
}

impl Events {
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        // Every field, so that a new one is not forgotten here.
        let Self {
            opened,
            viewport,
            details,
            open_error,
            scan_error,
            found,
            search_error,
            copied,
            to_find,
            action_error,
            saved,
            on_disk,
            journal_error,
            replaced,
            converted,
        } = self;
        opened.is_none()
            && viewport.is_none()
            && details.is_none()
            && open_error.is_none()
            && scan_error.is_none()
            && found.is_none()
            && search_error.is_none()
            && copied.is_none()
            && to_find.is_none()
            && action_error.is_none()
            && saved.is_none()
            && on_disk.is_none()
            && journal_error.is_none()
            && replaced.is_none()
            && converted.is_none()
    }
}

/// Shared with the UI while Replace All runs (ADR-0028).
#[derive(Debug, Default)]
pub struct ReplaceProgress {
    done: AtomicU64,
    cancelled: AtomicBool,
}

impl ReplaceProgress {
    /// Bytes of the document gone through.
    pub fn done(&self) -> u64 {
        self.done.load(Relaxed)
    }

    /// Nothing is replaced.
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
}

/// What became of the changes that a crash left for this document (ADR-0025).
#[derive(Debug)]
pub enum Recovery {
    /// They are back, not saved.
    Applied,
    /// The file has changed since. The journal stays where it is; `edited` holds the
    /// recovered inserted regions so the user can still inspect or copy them (M5).
    Refused {
        journal: PathBuf,
        edited: Option<String>,
    },
    Failed(io::Error),
}

/// For the status bar. Comes after the screen, because it can need more of the file.
#[derive(Clone, Copy, Debug)]
pub struct Details {
    pub caret: CaretPosition,
    /// `None` while it is being looked at.
    pub format: Option<Format>,
    pub charset: Charset,
    /// The charset was found out, not chosen.
    pub is_detected: bool,
}

/// Writes the document as it is when the save starts.
#[derive(Debug)]
pub struct SaveRequest {
    pub path: PathBuf,
    pub how: SaveHow,
    pub progress: Arc<SaveProgress>,
}

/// See [`SaveMode`].
#[derive(Clone, Debug)]
pub enum SaveHow {
    Replace {
        expected: Expected,
        check_space: bool,
    },
    /// The user has confirmed to write into the existing file.
    Overwrite,
}

#[derive(Debug)]
pub struct Saved {
    pub path: PathBuf,
    pub how: SaveHow,
    pub result: Result<Stamp, SaveError>,
    /// The file that the document reads from has changed, so it must be opened again.
    pub reopen: bool,
}

#[derive(Debug)]
pub struct Opened {
    pub path: PathBuf,
    /// Where the command line asked to go.
    pub at: Option<Position>,
    /// `None` for a new document, which is in no file yet.
    pub stamp: Option<Stamp>,
    pub size: u64,
    pub index: Arc<LineIndex>,
    pub recovery: Option<Recovery>,
    /// Set when a small file (< 10 MiB) was decoded from a UTF-16 BOM (FR-ENC-3).
    pub utf16: Option<Utf16>,
}

/// Dropping the session stops its threads. They also close the file, because closing
/// can block on network filesystems.
#[derive(Debug)]
pub struct Session {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    inbox: Mutex<Inbox>,
    /// Wakes the reader and the search thread, which each take their own field.
    wake_workers: Condvar,
    events: Mutex<Events>,
    /// Capacity for one wake-up: if one is queued already, the UI will see everything.
    wake_ui: Mutex<Sender<()>>,
    #[cfg(test)]
    stalled: Mutex<bool>,
    #[cfg(test)]
    unstalled: Condvar,
    /// Told when the reader has finished, journal removed.
    finished: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    /// The next jobs that fail with a bug.
    #[cfg(test)]
    bugs: Mutex<Vec<&'static str>>,
    /// For the screens from the next one on, to make the lexer look slow.
    #[cfg(test)]
    lexer_budget: Mutex<Option<otworz_editor::LexerBudget>>,
    /// The reader ends as if the process had crashed: it leaves the journal.
    #[cfg(test)]
    crashed: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
struct Unstall(Arc<Shared>);

#[cfg(test)]
impl Drop for Unstall {
    fn drop(&mut self) {
        *lock(&self.0.stalled) = false;
        self.0.unstalled.notify_all();
    }
}

#[derive(Debug, Default)]
struct Inbox {
    /// At most [`MAX_ACTIONS`].
    actions: VecDeque<Action>,
    request: Option<Request>,
    search: Option<SearchCommand>,
    save: Option<SaveRequest>,
    /// This version is on the disk now.
    saved: Option<SavedTo>,
    /// When the journal is to be written next, if it is behind.
    journal_due: Option<Instant>,
    check: Option<PathBuf>,
    /// A new document was saved under this name, which may tell its language.
    named: Option<PathBuf>,
    /// Replace All, to start.
    replace_all: Option<(Arc<Replacement>, Arc<ReplaceProgress>)>,
    /// Replace All is done with this version of the document.
    replaced: Option<(Version, Arc<Replaced>, Arc<ReplaceProgress>)>,
    /// Whole-file conversion, to start (FR-ENC-8).
    convert: Option<Conversion>,
    /// Whole-file conversion is done with this version of the document.
    converted: Option<(Version, Arc<Converted>)>,
    /// A conversion thread runs. The reader is idle meanwhile, and stays free to show
    /// the document, so this is not [`Session::busy`].
    converting: bool,
    /// For the search thread, from the reader, which knows the edits.
    run_search: Option<SearchCommand>,
    /// What to search in from now on.
    document: Option<Snapshot>,
    /// The file left the screen, so its cached pages are not needed.
    release_memory: bool,
    /// From the reader to itself, for when nothing else is to do.
    describe: Option<Step>,
    closed: bool,
    /// The reader has nothing to do.
    idle: bool,
    /// Things the reader has done.
    finished: u64,
}

impl Inbox {
    /// The next thing for the reader.
    fn take_work(&mut self) -> Option<Work> {
        // Everything else is about the document after these.
        if !self.actions.is_empty() {
            return Some(Work::Act(std::mem::take(&mut self.actions)));
        }
        if let Some((from, replaced, progress)) = self.replaced.take() {
            return Some(Work::Replaced(from, replaced, progress));
        }
        if let Some((from, converted)) = self.converted.take() {
            return Some(Work::Converted(from, converted));
        }
        if let Some(saved) = self.saved.take() {
            return Some(Work::Saved(saved));
        }
        if let Some(path) = self.named.take() {
            return Some(Work::Named(path));
        }
        if let Some(request) = self.save.take() {
            return Some(Work::Save(request));
        }
        if let Some((replacement, progress)) = self.replace_all.take() {
            return Some(Work::ReplaceAll(replacement, progress));
        }
        if let Some(conversion) = self.convert.take() {
            return Some(Work::Convert(conversion));
        }
        if let Some(command) = self.search.take() {
            return Some(Work::Search(command));
        }
        if let Some(request) = self.request.take() {
            return Some(Work::Show(request));
        }
        if let Some(path) = self.check.take() {
            return Some(Work::Check(path));
        }
        if std::mem::take(&mut self.release_memory) {
            return Some(Work::ReleaseMemory);
        }
        self.describe.take().map(Work::Describe)
    }
}

enum Work {
    Act(VecDeque<Action>),
    Show(Request),
    Search(SearchCommand),
    Save(SaveRequest),
    Saved(SavedTo),
    Named(PathBuf),
    Check(PathBuf),
    ReleaseMemory,
    Describe(Step),
    Journal,
    ReplaceAll(Arc<Replacement>, Arc<ReplaceProgress>),
    Replaced(Version, Arc<Replaced>, Arc<ReplaceProgress>),
    Convert(Conversion),
    Converted(Version, Arc<Converted>),
}

/// A version is in this file now.
#[derive(Debug)]
struct SavedTo {
    version: Version,
    path: PathBuf,
    identity: io::Result<Identity>,
}

/// Of looking at the format, which takes a few.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    First,
    Next,
}

impl Session {
    /// Starts opening a file. The receiver yields whenever there are new [`Events`].
    pub fn open(file: FileArg) -> io::Result<(Self, Receiver<()>)> {
        Self::start(Source::File(file))
    }

    /// A new document, empty and in no file, called `name` until it is saved.
    pub fn untitled(name: PathBuf) -> io::Result<(Self, Receiver<()>)> {
        Self::start(Source::Untitled(name, None))
    }

    /// An untitled document that a crash left in `journal`.
    pub fn recover_untitled(name: PathBuf, journal: PathBuf) -> io::Result<(Self, Receiver<()>)> {
        Self::start(Source::Untitled(name, Some(journal)))
    }

    fn start(source: Source) -> io::Result<(Self, Receiver<()>)> {
        let (wake_ui, woken) = channel(0);
        let shared = Arc::new(Shared {
            inbox: Mutex::default(),
            wake_workers: Condvar::new(),
            events: Mutex::default(),
            wake_ui: Mutex::new(wake_ui),
            #[cfg(test)]
            stalled: Mutex::default(),
            #[cfg(test)]
            unstalled: Condvar::new(),
            finished: Mutex::default(),
            #[cfg(test)]
            bugs: Mutex::default(),
            #[cfg(test)]
            lexer_budget: Mutex::default(),
            #[cfg(test)]
            crashed: std::sync::atomic::AtomicBool::new(false),
        });
        let reader = shared.clone();
        thread::Builder::new()
            .name("otworz-read".to_owned())
            .spawn(move || reader.read(source))?;
        Ok((Self { shared }, woken))
    }

    pub fn request(&self, request: Request) {
        lock(&self.shared.inbox).request = Some(request);
        self.shared.wake_workers.notify_all();
    }

    /// Does something to the document, then shows the result. Returns `false` if too much
    /// is waiting already.
    pub fn act(&self, action: Action, show: Option<Request>) -> bool {
        let mut inbox = lock(&self.shared.inbox);
        if inbox.actions.len() == MAX_ACTIONS {
            return false;
        }
        inbox.actions.push_back(action);
        if show.is_some() {
            inbox.request = show;
        }
        drop(inbox);
        self.shared.wake_workers.notify_all();
        true
    }

    pub fn save(&self, request: SaveRequest) {
        lock(&self.shared.inbox).save = Some(request);
        self.shared.wake_workers.notify_all();
    }

    /// A new document is in this file now.
    pub fn named(&self, path: PathBuf) {
        lock(&self.shared.inbox).named = Some(path);
        self.shared.wake_workers.notify_all();
    }

    /// Looks whether the file on disk is still the same.
    pub fn check(&self, path: PathBuf) {
        lock(&self.shared.inbox).check = Some(path);
        self.shared.wake_workers.notify_all();
    }

    /// Replaces every match in the background, from the version the document has when
    /// the reader gets to it. The document must not change until the answer, which
    /// comes as [`Events::replaced`], or nothing comes if it is cancelled.
    pub fn replace_all(&self, replacement: Arc<Replacement>, progress: Arc<ReplaceProgress>) {
        lock(&self.shared.inbox).replace_all = Some((replacement, progress));
        self.shared.wake_workers.notify_all();
    }

    /// Converts line endings or encoding in the background as a lazy transform (FR-ENC-8).
    pub fn convert(&self, conversion: Conversion) {
        lock(&self.shared.inbox).convert = Some(conversion);
        self.shared.wake_workers.notify_all();
    }

    /// Call when the file is not on the screen any more.
    pub fn release_memory(&self) {
        lock(&self.shared.inbox).release_memory = true;
        self.shared.wake_workers.notify_all();
    }

    /// Replaces what the search thread is doing. Searching starts once the first screen
    /// is ready.
    pub fn search(&self, command: SearchCommand) {
        lock(&self.shared.inbox).search = Some(command);
        self.shared.wake_workers.notify_all();
    }

    /// `None` if everything asked for is done. Otherwise a number that stays the same for
    /// as long as the reader is busy with one thing.
    pub fn busy(&self) -> Option<u64> {
        let inbox = lock(&self.shared.inbox);
        let nothing_waits = inbox.actions.is_empty()
            && inbox.request.is_none()
            && inbox.search.is_none()
            && inbox.save.is_none()
            && inbox.replace_all.is_none()
            && inbox.replaced.is_none()
            && inbox.convert.is_none()
            && inbox.converted.is_none()
            && inbox.check.is_none();
        (!(inbox.idle && nothing_waits)).then_some(inbox.finished)
    }

    /// Everything asked for is done, and the UI knows the results.
    #[cfg(test)]
    pub fn is_quiet(&self) -> bool {
        // In this order: results are published before the reader becomes idle. A result
        // the UI has not taken yet, such as text for the clipboard, is not known to it:
        // the reader can go idle just after the UI last looked for wake-ups. A conversion
        // thread hands its result to the reader as it stops converting.
        !lock(&self.shared.inbox).converting
            && self.busy().is_none()
            && lock(&self.shared.inbox).journal_due.is_none()
            && lock(&self.shared.events).is_empty()
    }

    /// Ends the session as a crash would: the journal stays. Returns when the reader has
    /// let go of the journal, which then can be found.
    #[cfg(test)]
    pub fn crash(self) {
        let crashed = &self.shared.crashed;
        crashed.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = futures::executor::block_on(self.close());
    }

    /// The storage does not answer until the guard is dropped.
    #[cfg(test)]
    pub fn stall(&self) -> impl Sized + use<> {
        let shared = self.shared.clone();
        *lock(&shared.stalled) = true;
        Unstall(shared)
    }

    #[cfg(test)]
    pub fn plant_bugs(&self, jobs: &[&'static str]) {
        lock(&self.shared.bugs).extend(jobs);
    }

    /// Lexing for the next screens is timed with this budget and its clock.
    #[cfg(test)]
    pub fn set_lexer_budget(&self, budget: otworz_editor::LexerBudget) {
        *lock(&self.shared.lexer_budget) = Some(budget);
    }

    pub fn take_events(&self) -> Events {
        std::mem::take(&mut *lock(&self.shared.events))
    }
}

impl Session {
    /// Ends the session, as dropping it does. The receiver hears when its journal is
    /// removed, so that quitting can wait for that.
    pub fn close(self) -> futures::channel::oneshot::Receiver<()> {
        let (finished, closed) = futures::channel::oneshot::channel();
        *lock(&self.shared.finished) = Some(finished);
        closed
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        lock(&self.shared.inbox).closed = true;
        self.shared.wake_workers.notify_all();
    }
}

impl Shared {
    fn read(self: &Arc<Self>, source: Source) {
        let io = IoCtx::for_background_thread();
        let (path, at, file, stamp, wanted, utf16) = match source {
            Source::File(file) => {
                let (path, at, opened) = open(&io, file);
                match opened {
                    Ok(file) => {
                        // For the status bar, and for what the user opens from there.
                        let path = tidy(&io, &path);
                        let stamp = file.stamp().clone();
                        let utf16 = read_small_utf16(&io, &file);
                        let (file, utf16) = match utf16 {
                            Some((endian, decoded)) => (
                                Arc::new(MemoryFile(decoded.into())) as Arc<dyn FileHandle>,
                                Some(endian),
                            ),
                            None => (Arc::new(file) as Arc<dyn FileHandle>, None),
                        };
                        let wanted = Wanted::Name(Name::File(path.clone()));
                        (path, at, file, Some(stamp), wanted, utf16)
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound && parent_exists(&io, &path) => {
                        // Missing file in an existing folder opens as a new document that
                        // creates the file on save (FR-OPEN-4).
                        let path = tidy(&io, &path);
                        let nothing = Arc::new(Nothing) as Arc<dyn FileHandle>;
                        (path, None, nothing, None, Wanted::Nothing, None)
                    }
                    Err(e) => return self.publish(|events| events.open_error = Some(e)),
                }
            }
            Source::Untitled(name, journal) => {
                let wanted = journal.map_or(Wanted::Nothing, Wanted::Journal);
                let nothing = Arc::new(Nothing) as Arc<dyn FileHandle>;
                (name, None, nothing, None, wanted, None)
            }
        };
        let name = path.clone();
        let mut view = FileView::new(file.clone(), CACHE_BUDGET.clone());
        let journal_name = match (&wanted, &stamp) {
            (_, Some(_)) => Name::File(path.clone()),
            _ => Name::Untitled(path.clone()),
        };
        let mut journal = journal_dir().map(|dir| Journal::new(dir, journal_name, None));
        let recovery = journal.as_mut().and_then(|journal| {
            let looking = Looking {
                wanted: &wanted,
                file: &file,
                modified: stamp.as_ref().and_then(|s| s.modified),
            };
            self.recover(&io, &mut view, journal, &looking)
        });
        if matches!(recovery, Some(Recovery::Applied)) {
            lock(&self.inbox).journal_due = Some(Instant::now());
        }
        self.publish(|events| {
            events.opened = Some(Opened {
                path,
                at,
                stamp: stamp.clone(),
                size: view.size(),
                index: view.index(),
                recovery,
                utf16,
            });
        });
        // Without colours if this fails. Showing the file will say why.
        let _ = self.guard("detect", || view.detect_language(&io, &name));
        let mut scan = Some(view.scan());
        let mut journalled = None;
        let mut failing = false;
        while let Some(work) = self.next_work() {
            let request = match work {
                Work::Show(request) => request,
                Work::Act(actions) => {
                    self.act(&io, &mut view, actions);
                    if let Some(journal) = &journal {
                        self.journal_later(journal, &view, journalled);
                    }
                    continue;
                }
                Work::Journal => {
                    if let Some(journal) = &mut journal {
                        let written =
                            self.write_journal(&io, journal, &view, &file, stamp.as_ref());
                        if let Err(e) = written {
                            if !std::mem::replace(&mut failing, true) {
                                self.publish(|events| events.journal_error = Some(e));
                            }
                        } else {
                            failing = false;
                        }
                        journalled = Some(Instant::now());
                    }
                    continue;
                }
                Work::Search(command) => {
                    lock(&self.inbox).run_search = Some(command);
                    self.wake_workers.notify_all();
                    continue;
                }
                Work::Save(request) => {
                    self.save(&io, &view, request, stamp.as_ref(), utf16);
                    continue;
                }
                Work::ReplaceAll(replacement, progress) => {
                    let (shared, snapshot) = (self.clone(), view.snapshot());
                    let version = view.version();
                    let spawned = thread::Builder::new()
                        .name("otworz-replace".to_owned())
                        .spawn(move || {
                            shared.replace_all(snapshot, version, replacement, progress)
                        });
                    if let Err(e) = spawned {
                        self.publish(|events| events.replaced = Some(Err(e)));
                    }
                    continue;
                }
                // The user may have given it up since.
                Work::Replaced(_, _, progress) if progress.is_cancelled() => continue,
                Work::Replaced(from, replaced, _) => {
                    let count = replaced.replaced();
                    let result = self.guard("replace", || view.replace_all(&io, &from, replaced));
                    let result = match result {
                        Ok(true) => {
                            lock(&self.inbox).document = Some(view.snapshot());
                            if let Some(journal) = &journal {
                                self.journal_later(journal, &view, journalled);
                            }
                            Ok(count)
                        }
                        Ok(false) => Err(io::Error::other(
                            "the file changed while replacing, so nothing was replaced",
                        )),
                        Err(e) => Err(e),
                    };
                    self.publish(|events| events.replaced = Some(result));
                    continue;
                }
                Work::Convert(conversion) => {
                    let (shared, snapshot) = (self.clone(), view.snapshot());
                    let version = view.version();
                    lock(&self.inbox).converting = true;
                    let spawned = thread::Builder::new()
                        .name("otworz-convert".to_owned())
                        .spawn(move || shared.convert(snapshot, version, conversion));
                    if let Err(e) = spawned {
                        self.publish(|events| events.converted = Some(Err(e)));
                        lock(&self.inbox).converting = false;
                    }
                    continue;
                }
                Work::Converted(from, converted) => {
                    let conversion = converted.conversion();
                    let result =
                        self.guard("convert", || view.apply_conversion(&io, &from, converted));
                    let result = match result {
                        Ok(true) => {
                            lock(&self.inbox).document = Some(view.snapshot());
                            if let Some(journal) = &journal {
                                self.journal_later(journal, &view, journalled);
                            }
                            Ok(conversion)
                        }
                        Ok(false) => Err(io::Error::other(
                            "the file changed while converting, so nothing was converted",
                        )),
                        Err(e) => Err(e),
                    };
                    self.publish(|events| events.converted = Some(result));
                    continue;
                }
                Work::Named(path) => {
                    // Without colours if this fails, as when opening.
                    let _ = self.guard("detect", || view.detect_language(&io, &path));
                    continue;
                }
                Work::Saved(saved) => {
                    view.saved(saved.version.clone());
                    if let Some(journal) = &mut journal {
                        match saved.identity {
                            Ok(identity) => {
                                let transforms = view.next_transform_id();
                                let name = Name::File(saved.path);
                                journal.saved(name, identity, &saved.version, transforms);
                            }
                            // Without knowing the new file, the old journal is wrong.
                            Err(e) => {
                                let _ = journal.remove(&io);
                                self.publish(|events| events.journal_error = Some(e));
                            }
                        }
                        lock(&self.inbox).journal_due = Some(Instant::now());
                    }
                    continue;
                }
                Work::Check(path) => {
                    let stamp = Stamp::of(&io, &path);
                    self.publish(|events| events.on_disk = Some(stamp));
                    continue;
                }
                Work::ReleaseMemory => {
                    view.release_memory();
                    continue;
                }
                Work::Describe(step) => {
                    self.describe(&io, &mut view, step);
                    continue;
                }
            };
            #[cfg(test)]
            if let Some(budget) = lock(&self.lexer_budget).take() {
                view.set_lexer_budget(budget);
            }
            let viewport = self.show(&io, &mut view, &request);
            if viewport.is_ok() {
                lock(&self.inbox).describe = Some(Step::First);
            }
            self.publish(|events| events.viewport = Some(viewport));
            // Work on the whole file starts only after the first screen is ready.
            if let Some(scan) = scan.take() {
                let shared = self.clone();
                let spawned = thread::Builder::new()
                    .name("otworz-lines".to_owned())
                    .spawn(move || shared.count_lines(scan));
                if let Err(e) = spawned {
                    self.publish(|events| events.scan_error = Some(e));
                }
                let (shared, task) = (self.clone(), SearchTask::new(view.snapshot()));
                let spawned = thread::Builder::new()
                    .name("otworz-search".to_owned())
                    .spawn(move || shared.run_searches(task));
                if let Err(e) = spawned {
                    self.publish(|events| events.search_error = Some(e));
                }
            }
        }
        // The tab was closed, after its changes were saved or given up.
        #[cfg(test)]
        let crashed = self.crashed.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let crashed = false;
        if let Some(journal) = &mut journal
            && !crashed
        {
            let _ = journal.remove(&io);
        }
        // Its file is closed, and so unlocked, before anyone hears that the reader is done.
        drop(journal);
        if let Some(finished) = lock(&self.finished).take() {
            let _ = finished.send(());
        }
    }

    /// Changes that a crash left for this document, applied to `view`.
    fn recover(
        &self,
        io: &IoCtx,
        view: &mut FileView,
        journal: &mut Journal,
        looking: &Looking<'_>,
    ) -> Option<Recovery> {
        let dir = journal_dir()?;
        let _looking = lock(&LOOKING_FOR_JOURNALS);
        let leftovers = match journal::find(io, &dir) {
            Ok(leftovers) => leftovers,
            Err(e) => return Some(Recovery::Failed(e)),
        };
        let mut leftover = leftovers.into_iter().find(|f| match looking.wanted {
            Wanted::Nothing => false,
            Wanted::Name(name) => f.name == *name,
            Wanted::Journal(path) => f.leftover.path() == path,
        })?;
        if let Some(expected) = leftover.identity {
            match looking.identity(io) {
                Ok(identity) if identity == expected => journal.set_identity(identity),
                Ok(_) => {
                    let edited = leftover.read(io).ok().and_then(|r| r.edited_text());
                    return Some(Recovery::Refused {
                        journal: leftover.leftover.path().to_owned(),
                        edited,
                    });
                }
                Err(e) => return Some(Recovery::Failed(e)),
            }
        }
        let applied = self.guard("recover", || {
            let recovered = leftover.read(io)?;
            view.apply(io, &recovered)
        });
        match applied {
            Ok(()) if view.is_modified() => {
                journal.replaces(leftover.leftover);
                Some(Recovery::Applied)
            }
            // Nothing was written yet before the crash.
            Ok(()) => {
                let _ = leftover.leftover.remove(io);
                None
            }
            Err(e) => {
                // Half applied, perhaps: the document goes back to the file.
                *view = FileView::new(looking.file.clone(), CACHE_BUDGET.clone());
                Some(Recovery::Failed(e))
            }
        }
    }

    /// Writes the journal soon, if it is behind.
    fn journal_later(&self, journal: &Journal, view: &FileView, last: Option<Instant>) {
        if journal.is_behind(view) {
            let due = last.map_or_else(Instant::now, |last| last + JOURNAL_INTERVAL);
            lock(&self.inbox).journal_due.get_or_insert(due);
        }
    }

    fn write_journal(
        &self,
        io: &IoCtx,
        journal: &mut Journal,
        view: &FileView,
        file: &Arc<dyn FileHandle>,
        stamp: Option<&Stamp>,
    ) -> io::Result<()> {
        if journal.wants_identity() && view.is_modified() {
            let modified = stamp.and_then(|s| s.modified);
            journal.set_identity(Identity::of_file(io, &**file, modified)?);
        }
        self.guard("journal", || journal.update(io, view))
    }

    fn act(&self, io: &IoCtx, view: &mut FileView, actions: VecDeque<Action>) {
        let before = view.version();
        for action in actions {
            let to_find = action == Action::ReadSelection;
            let (version, selection) = (view.version(), view.selection());
            let mut finished = false;
            let result = self.guard("act", || {
                let result = view.act(io, action);
                // The worst moment: the change is made but not reported.
                #[cfg(test)]
                self.bug("after act");
                finished = true;
                result
            });
            if !finished {
                view.recover(&version, selection);
            }
            match result {
                Ok(None) => {}
                Ok(copied) if to_find => {
                    self.publish(|events| events.to_find = copied.map(|c| c.text))
                }
                Ok(copied) => self.publish(|events| events.copied = copied),
                Err(e) => {
                    self.publish(|events| events.action_error = Some(e));
                    // What follows was meant for a document in which this was done.
                    break;
                }
            }
        }
        if !view.version().is_same(&before) {
            lock(&self.inbox).document = Some(view.snapshot());
        }
    }

    fn show(&self, io: &IoCtx, view: &mut FileView, request: &Request) -> io::Result<Viewport> {
        let (version, selection) = (view.version(), view.selection());
        for _ in 0..2 {
            let shown = catch_unwind(AssertUnwindSafe(|| {
                #[cfg(test)]
                self.bug("show");
                view.viewport(io, request)
            }));
            match shown {
                Ok(result) => return result,
                // The second try is without colours and with an empty cache.
                Err(_) => view.recover(&version, selection),
            }
        }
        Err(internal_error())
    }

    /// One step of finding out what the status bar shows.
    fn describe(&self, io: &IoCtx, view: &mut FileView, step: Step) {
        let (version, selection) = (view.version(), view.selection());
        let mut finished = false;
        let details = self.guard("describe", || {
            // First, because the charset decides what a column is.
            let format = view.format(io);
            let caret = view.caret_position(io);
            finished = true;
            Ok((caret?, format?))
        });
        if !finished {
            view.recover(&version, selection);
        }
        // If the file cannot be read, the next screen says so.
        let Ok((caret, format)) = details else { return };
        if format.is_none() {
            lock(&self.inbox).describe = Some(Step::Next);
        }
        if format.is_some() || step == Step::First {
            let (charset, is_detected) = view.charset();
            let details = Details {
                caret,
                format,
                charset,
                is_detected,
            };
            self.publish(|events| events.details = Some(details));
        }
    }

    /// Turns a panic into an error. A bug must cost one job, not the unsaved changes
    /// (NFR-REL-4).
    fn guard<T>(&self, _job: &'static str, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)]
            self.bug(_job);
            work()
        }))
        .unwrap_or_else(|_| Err(internal_error()))
    }

    #[cfg(test)]
    fn bug(&self, job: &str) {
        let mut bugs = lock(&self.bugs);
        if let Some(i) = bugs.iter().position(|b| *b == job) {
            bugs.remove(i);
            drop(bugs);
            panic!("planted bug in {job}");
        }
    }

    fn save(
        self: &Arc<Self>,
        io: &IoCtx,
        view: &FileView,
        request: SaveRequest,
        opened: Option<&Stamp>,
        utf16: Option<Utf16>,
    ) {
        let (doc, version) = (view.snapshot(), view.version());
        if matches!(request.how, SaveHow::Overwrite) {
            // On this thread, so that nothing shows the file while it is half written.
            return self.write(io, &doc, version, request, opened.cloned(), utf16);
        }
        let (shared, opened) = (self.clone(), opened.cloned());
        let (path, how) = (request.path.clone(), request.how.clone());
        let spawned = thread::Builder::new()
            .name("otworz-save".to_owned())
            .spawn(move || {
                let io = IoCtx::for_background_thread();
                shared.write(&io, &doc, version, request, opened, utf16);
            });
        if let Err(e) = spawned {
            self.publish(|events| {
                events.saved = Some(Saved {
                    path,
                    how,
                    result: Err(e.into()),
                    reopen: false,
                });
            });
        }
    }

    fn write(
        &self,
        io: &IoCtx,
        doc: &Snapshot,
        version: Version,
        request: SaveRequest,
        opened: Option<Stamp>,
        utf16: Option<Utf16>,
    ) {
        let SaveRequest {
            path,
            how,
            progress,
        } = request;
        let opened_id = opened.as_ref().map(|opened| opened.id.clone());
        let (mode, overwrite) = match how.clone() {
            SaveHow::Overwrite => (SaveMode::Overwrite { opened }, true),
            SaveHow::Replace {
                expected,
                check_space,
            } => {
                let mode = SaveMode::Replace {
                    expected,
                    check_space,
                };
                (mode, false)
            }
        };
        let saving = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)]
            self.bug("save");
            match utf16 {
                Some(endian) => save_utf16(io, doc, &path, &mode, endian, &progress),
                None => save(io, doc, &path, &mode, &progress),
            }
        }));
        let result = saving.unwrap_or_else(|_| Err(internal_error().into()));
        let reopen = overwrite
            && result
                .as_ref()
                .is_ok_and(|s| Some(&s.id) == opened_id.as_ref());
        if let Ok(stamp) = &result {
            let identity = Identity::of_saved(io, doc, stamp.modified);
            lock(&self.inbox).saved = Some(SavedTo {
                version,
                path: path.clone(),
                identity,
            });
            self.wake_workers.notify_all();
        }
        self.publish(|events| {
            events.saved = Some(Saved {
                path,
                how,
                result,
                reopen,
            });
        });
    }

    fn count_lines(&self, mut scan: FileScan) {
        let io = IoCtx::for_background_thread();
        let mut last = Instant::now();
        while !lock(&self.inbox).closed {
            match self.guard("count", || scan.step(&io)) {
                Ok(true) => {
                    if last.elapsed() >= PROGRESS_INTERVAL {
                        last = Instant::now();
                        self.publish(|_| {});
                    }
                }
                Ok(false) => return self.publish(|_| {}),
                Err(e) => return self.publish(|events| events.scan_error = Some(e)),
            }
        }
    }

    /// Runs on a thread of its own, and hands the result to the reader.
    fn replace_all(
        &self,
        snapshot: Snapshot,
        version: Version,
        replacement: Arc<Replacement>,
        progress: Arc<ReplaceProgress>,
    ) {
        let io = IoCtx::for_background_thread();
        let mut job = ReplaceAll::new(snapshot, replacement);
        let mut last = Instant::now();
        loop {
            if progress.is_cancelled() || lock(&self.inbox).closed {
                return;
            }
            match self.guard("replace all", || job.step(&io)) {
                Ok(true) => {
                    progress.done.store(job.done(), Relaxed);
                    if last.elapsed() >= PROGRESS_INTERVAL {
                        last = Instant::now();
                        self.publish(|_| {});
                    }
                }
                Ok(false) => break,
                Err(e) => return self.publish(|events| events.replaced = Some(Err(e))),
            }
        }
        progress.done.store(job.done(), Relaxed);
        lock(&self.inbox).replaced = Some((version, job.finish(), progress));
        self.wake_workers.notify_all();
    }

    fn convert(&self, snapshot: Snapshot, version: Version, conversion: Conversion) {
        let converted = self.run_conversion(snapshot, conversion);
        // Under one lock with the result, so that nothing looks idle in between.
        let mut inbox = lock(&self.inbox);
        inbox.converting = false;
        if let Some(converted) = converted {
            inbox.converted = Some((version, converted));
            drop(inbox);
            self.wake_workers.notify_all();
        }
    }

    /// `None` if the session closed or the conversion failed, which is published.
    fn run_conversion(&self, snapshot: Snapshot, conversion: Conversion) -> Option<Arc<Converted>> {
        let io = IoCtx::for_background_thread();
        let mut job = ConvertJob::new(snapshot, conversion);
        loop {
            if lock(&self.inbox).closed {
                return None;
            }
            match self.guard("convert", || job.step(&io)) {
                Ok(true) => {}
                Ok(false) => return Some(job.finish()),
                Err(e) => {
                    self.publish(|events| events.converted = Some(Err(e)));
                    return None;
                }
            }
        }
    }

    fn run_searches(&self, mut task: SearchTask) {
        let io = IoCtx::for_background_thread();
        let mut last = Instant::now();
        let mut idle = true;
        loop {
            let command = {
                let mut inbox = lock(&self.inbox);
                while idle && !inbox.closed && inbox.run_search.is_none() {
                    inbox = self.wait(inbox);
                }
                if inbox.closed {
                    return;
                }
                let command = inbox.run_search.take();
                let document = command.as_ref().and_then(|_| inbox.document.take());
                command.map(|command| (command, document))
            };
            if let Some((command, document)) = command {
                if let Some(document) = document {
                    task.set_document(document);
                }
                task.set(command);
            }
            let step = self.guard("search", || task.step(&io));
            idle = matches!(step, Ok(SearchStep::Idle) | Err(_));
            match step {
                Ok(SearchStep::More) if last.elapsed() < PROGRESS_INTERVAL => {}
                Ok(SearchStep::More | SearchStep::Idle) => {
                    last = Instant::now();
                    self.publish(|_| {});
                }
                Ok(SearchStep::Found { id, found }) => {
                    self.publish(|events| events.found = Some((id, found)));
                }
                Err(e) => self.publish(|events| events.search_error = Some(e)),
            }
        }
    }

    fn wait<'a>(&self, inbox: MutexGuard<'a, Inbox>) -> MutexGuard<'a, Inbox> {
        self.wake_workers
            .wait(inbox)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for something to do. `None` means the session was dropped.
    fn next_work(&self) -> Option<Work> {
        let mut inbox = lock(&self.inbox);
        inbox.finished += 1;
        inbox.idle = true;
        let work = loop {
            if inbox.closed {
                break None;
            }
            if let Some(work) = inbox.take_work() {
                break Some(work);
            }
            if let Some(due) = inbox.journal_due {
                let now = Instant::now();
                if now >= due {
                    inbox.journal_due = None;
                    break Some(Work::Journal);
                }
                inbox = self
                    .wake_workers
                    .wait_timeout(inbox, due - now)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                continue;
            }
            inbox = self.wait(inbox);
        };
        inbox.idle = false;
        drop(inbox);
        #[cfg(test)]
        {
            let stalled = lock(&self.stalled);
            let waited = self.unstalled.wait_while(stalled, |stalled| *stalled);
            drop(waited.unwrap_or_else(PoisonError::into_inner));
        }
        work
    }

    fn publish(&self, update: impl FnOnce(&mut Events)) {
        update(&mut lock(&self.events));
        // Full: a wake-up is queued already. Disconnected: the window is closed.
        let _ = lock(&self.wake_ui).try_send(());
    }
}

fn internal_error() -> io::Error {
    io::Error::other("internal error in Otworz, your changes are kept")
}

/// What a command-line argument names, found without opening it.
#[derive(Debug)]
pub struct Resolved {
    pub file: FileArg,
    pub stamp: io::Result<Stamp>,
}

/// Blocks on storage, so it needs a background thread. The rule is that of [`open`].
pub fn resolve(io: &IoCtx, file: FileArg) -> Resolved {
    let stamp = Stamp::of(io, &file.path);
    match (&stamp, &file.at) {
        (Err(e), Some((path, _))) if e.kind() == io::ErrorKind::NotFound => Resolved {
            stamp: Stamp::of(io, path),
            file,
        },
        _ => Resolved {
            stamp,
            file: FileArg::exact(file.path),
        },
    }
}

/// A name that exists always wins over reading its end as a position.
fn open(io: &IoCtx, file: FileArg) -> (PathBuf, Option<Position>, io::Result<OsFile>) {
    let opened = OsFile::open(io, &file.path);
    match (opened, file.at) {
        (Err(e), Some((path, position))) if e.kind() == io::ErrorKind::NotFound => {
            let opened = OsFile::open(io, &path);
            (path, Some(position), opened)
        }
        (opened, _) => (file.path, None, opened),
    }
}

/// Whether `path`'s parent directory exists (so a missing file can be created on save).
fn parent_exists(_io: &IoCtx, path: &std::path::Path) -> bool {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.is_dir(),
        _ => true,
    }
}

enum Source {
    File(FileArg),
    /// And the journal to recover it from.
    Untitled(PathBuf, Option<PathBuf>),
}

/// Which leftover journal belongs to a document.
enum Wanted {
    Nothing,
    Name(Name),
    Journal(PathBuf),
}

/// The document a journal is looked for, and how to tell its file.
struct Looking<'a> {
    wanted: &'a Wanted,
    file: &'a Arc<dyn FileHandle>,
    modified: Option<std::time::SystemTime>,
}

impl Looking<'_> {
    /// Reads up to 128 KiB, so only once a journal is found.
    fn identity(&self, io: &IoCtx) -> io::Result<Identity> {
        Identity::of_file(io, &**self.file, self.modified)
    }
}

/// A document that a crash left unsaved changes for (ADR-0025).
#[derive(Debug, PartialEq, Eq)]
pub enum LeftBehind {
    /// The file is as it was, so the changes can be applied.
    File(PathBuf),
    /// An untitled document, and its journal.
    Untitled(PathBuf),
}

/// What to open at start, so that nothing a crash left has to be remembered. A file that
/// has changed since is not opened: it says so when the user opens it. Blocks on storage.
pub fn left_behind(io: &IoCtx) -> Vec<LeftBehind> {
    let Some(dir) = journal_dir() else {
        return Vec::new();
    };
    let _looking = lock(&LOOKING_FOR_JOURNALS);
    let Ok(found) = journal::find(io, &dir) else {
        return Vec::new();
    };
    let unchanged = |path: &PathBuf, expected: Option<Identity>| {
        let file = OsFile::open(io, path).ok()?;
        let modified = file.stamp().modified;
        let identity = Identity::of_file(io, &file, modified).ok();
        // Closing can block too, which is fine on this thread.
        drop(file);
        (identity.is_some() && identity == expected).then_some(())
    };
    found
        .into_iter()
        .filter_map(|f| match f.name {
            Name::File(path) => unchanged(&path, f.identity).map(|()| LeftBehind::File(path)),
            Name::Untitled(_) => Some(LeftBehind::Untitled(f.leftover.path().to_owned())),
        })
        .collect()
}

/// Where crash journals are kept: the user's data folder, or a folder of this process in
/// tests, so that they never touch the user's.
pub fn journal_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(
            std::env::temp_dir().join(format!("otworz-test-journals-{}", std::process::id())),
        );
    }
    crate::user_data::folder().map(|folder| folder.join("journals"))
}

/// What a new document reads from: nothing. Its text is all edits, kept in memory.
#[derive(Debug)]
struct Nothing;

impl FileHandle for Nothing {
    fn size(&self) -> u64 {
        0
    }

    fn read_at(&self, _: &IoCtx, _: u64, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

/// In-memory decoded UTF-8 buffer for a small UTF-16 file (< `UTF16_LIMIT`, FR-ENC-3).
#[derive(Debug)]
struct MemoryFile(Arc<[u8]>);

impl FileHandle for MemoryFile {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, _: &IoCtx, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = (offset as usize).min(self.0.len());
        let avail = &self.0[start..];
        let n = buf.len().min(avail.len());
        buf[..n].copy_from_slice(&avail[..n]);
        Ok(n)
    }
}

/// Decodes a file under `UTF16_LIMIT` if it starts with a UTF-16 LE or BE BOM (FR-ENC-3).
fn read_small_utf16(io: &IoCtx, file: &OsFile) -> Option<(Utf16, Vec<u8>)> {
    let size = file.size();
    if !(2..UTF16_LIMIT).contains(&size) {
        return None;
    }
    let mut head = [0u8; 2];
    if file.read_at(io, 0, &mut head).ok()? < 2 {
        return None;
    }
    let endian = Utf16::detect(&head)?;
    let mut raw = vec![0u8; size as usize];
    let mut read = 0usize;
    while read < raw.len() {
        let n = file.read_at(io, read as u64, &mut raw[read..]).ok()?;
        if n == 0 {
            break;
        }
        read += n;
    }
    raw.truncate(read);
    Some((endian, endian.decode(&raw)))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

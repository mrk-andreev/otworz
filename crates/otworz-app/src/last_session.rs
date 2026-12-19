//! Tabs of the last session, kept in `session` next to the settings (FR-UI-15, ADR-0036).
//!
//! Read on a background thread before the first window opens, and written on another
//! through [`Saver`]. Never performs blocking I/O on the UI thread (rule 1).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui::{App, AsyncApp, Global, Task};
use otworz_storage::IoCtx;

use crate::user_data::{self, Saver};

/// Maximum tabs kept in the session file.
pub const MAX_TABS: usize = 64;
/// Maximum session file size read.
const MAX_FILE: u64 = 256 << 10;
const LOAD_WAIT: Duration = Duration::from_millis(300);
const QUIT_WAIT: Duration = Duration::from_secs(1);
const HEADER: &str =
    "# Otworz last session: active tab index, then byte-offset<TAB>path per line.\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedTab {
    pub path: PathBuf,
    pub offset: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedSession {
    pub active: usize,
    pub tabs: Vec<SavedTab>,
}

#[derive(Default)]
struct State {
    /// `None` in tests, or where the system has no user-data folder.
    file: Option<PathBuf>,
    saver: Option<Arc<Saver<SavedSession>>>,
}

impl Global for State {}

/// Where the session file is kept.
pub fn file() -> Option<PathBuf> {
    user_data::folder().map(|folder| folder.join("session"))
}

pub type Loading = oneshot::Receiver<Result<SavedSession, String>>;

/// Starts reading the session file on a background thread.
pub fn load(file: Option<PathBuf>) -> Option<Loading> {
    let file = file?;
    let (tx, rx) = oneshot::channel();
    let spawned = thread::Builder::new()
        .name("otworz-session-load".to_owned())
        .spawn(move || {
            let io = IoCtx::for_background_thread();
            let result = match user_data::read(&io, &file, MAX_FILE) {
                Ok(bytes) => Ok(parse(&bytes)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(SavedSession::default()),
                Err(e) => Err(format!("cannot read {}: {e}", file.display())),
            };
            let _ = tx.send(result);
        });
    spawned.ok().map(|_| rx)
}

/// Waits briefly for `loading` to arrive. Returns `None` if it is slow or missing.
pub async fn arrive(loading: Option<Loading>, cx: &mut AsyncApp) -> Option<SavedSession> {
    let loading = loading?;
    let timer = cx.background_executor().timer(LOAD_WAIT);
    match select(loading, timer).await {
        Either::Left((Ok(Ok(session)), _)) => Some(session),
        Either::Left((Ok(Err(note)), _)) => {
            cx.update(|cx| user_data::report(note, cx));
            None
        }
        _ => None,
    }
}

/// Sets the file that future saves write to.
pub fn start(file: Option<PathBuf>, cx: &mut App) {
    cx.default_global::<State>().file = file;
}

/// Saves `session` asynchronously on a background thread.
pub fn save(session: SavedSession, cx: &mut App) {
    let notes = user_data::notes(cx);
    let state = cx.default_global::<State>();
    let Some(path) = state.file.clone() else {
        return;
    };
    if state.saver.is_none() {
        let write = move |io: &IoCtx, session: SavedSession| {
            let written = user_data::resolve(io, &path)
                .and_then(|file| user_data::replace(io, &file, &format(&session)));
            written.map_err(|e| format!("cannot save the session: {e}"))
        };
        match Saver::spawn("session", notes, write) {
            Ok(saver) => state.saver = Some(saver),
            Err(e) => {
                return user_data::report(format!("cannot save the session: {e}"), cx);
            }
        }
    }
    if let Some(saver) = &state.saver {
        saver.save(session);
    }
}

/// Waits briefly for the last session write to finish on quit.
pub fn flush(cx: &mut App) -> Task<()> {
    let saver = cx.default_global::<State>().saver.clone();
    cx.background_executor().spawn(async move {
        if let Some(saver) = saver {
            saver.wait(QUIT_WAIT);
        }
    })
}

/// Filters `session.tabs` on a background thread using `IoCtx`, returning the tabs whose
/// files still exist (with an adjusted active index) and how many files were missing.
pub async fn filter_existing(session: SavedSession, _cx: &AsyncApp) -> (SavedSession, usize) {
    let (tx, rx) = oneshot::channel();
    let spawned = thread::Builder::new()
        .name("otworz-session-check".to_owned())
        .spawn(move || {
            let io = IoCtx::for_background_thread();
            let _ = tx.send(filter_existing_sync(&io, session));
        });
    if spawned.is_err() {
        return (SavedSession::default(), 0);
    }
    rx.await.unwrap_or_default()
}

/// Synchronous helper for [`filter_existing`], run only on a background thread.
pub fn filter_existing_sync(io: &IoCtx, session: SavedSession) -> (SavedSession, usize) {
    let mut kept = Vec::with_capacity(session.tabs.len());
    let mut missing = 0usize;
    let mut active = 0usize;
    for (i, tab) in session.tabs.into_iter().enumerate() {
        if otworz_storage::Stamp::of(io, &tab.path).is_ok() {
            if i == session.active {
                active = kept.len();
            }
            kept.push(tab);
        } else {
            missing += 1;
        }
    }
    if active >= kept.len() {
        active = kept.len().saturating_sub(1);
    }
    (SavedSession { active, tabs: kept }, missing)
}

/// A human-readable note when files from the last session no longer exist.
#[must_use]
pub fn missing_note(missing: usize) -> Option<String> {
    match missing {
        0 => None,
        1 => Some("skipped 1 missing file from the last session".to_owned()),
        n => Some(format!("skipped {n} missing files from the last session")),
    }
}

#[must_use]
pub fn parse(bytes: &[u8]) -> SavedSession {
    let mut session = SavedSession::default();
    for raw in bytes.split(|&b| b == b'\n') {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if let Some(rest) = line.strip_prefix(b"active = ") {
            if let Ok(text) = std::str::from_utf8(rest)
                && let Ok(index) = text.trim().parse::<usize>()
            {
                session.active = index;
            }
            continue;
        }
        let Some(tab_pos) = line.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let Ok(offset_str) = std::str::from_utf8(&line[..tab_pos]) else {
            continue;
        };
        let Ok(offset) = offset_str.trim().parse::<u64>() else {
            continue;
        };
        let path_bytes = &line[tab_pos + 1..];
        let Some(path) = bytes_to_path(path_bytes) else {
            continue;
        };
        if path.as_os_str().is_empty() {
            continue;
        }
        session.tabs.push(SavedTab { path, offset });
        if session.tabs.len() >= MAX_TABS {
            break;
        }
    }
    if session.active >= session.tabs.len() {
        session.active = session.tabs.len().saturating_sub(1);
    }
    session
}

#[must_use]
pub fn format(session: &SavedSession) -> Vec<u8> {
    let mut out = Vec::from(HEADER.as_bytes());
    let tabs: Vec<&SavedTab> = session
        .tabs
        .iter()
        .filter(|t| path_is_safe(&t.path))
        .take(MAX_TABS)
        .collect();
    let active = session.active.min(tabs.len().saturating_sub(1));
    out.extend_from_slice(format!("active = {active}\n").as_bytes());
    for tab in tabs {
        if let Some(raw) = path_to_bytes(&tab.path) {
            out.extend_from_slice(format!("{}\t", tab.offset).as_bytes());
            out.extend_from_slice(&raw);
            out.push(b'\n');
        }
    }
    out
}

fn path_is_safe(path: &Path) -> bool {
    path_to_bytes(path)
        .is_some_and(|b| !b.is_empty() && !b.iter().any(|&c| matches!(c, b'\n' | b'\r' | 0)))
}

#[cfg(unix)]
fn path_to_bytes(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    Some(path.as_os_str().as_bytes().to_vec())
}

#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn path_to_bytes(path: &Path) -> Option<Vec<u8>> {
    path.to_str().map(|s| s.as_bytes().to_vec())
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: FR-UI-15
    #[test]
    fn session_round_trips_and_skips_missing_files() {
        let dir = std::env::temp_dir().join(format!("otworz-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let gone = dir.join("gone.txt");
        std::fs::write(&a, b"hello").unwrap();
        std::fs::write(&b, b"world").unwrap();

        let original = SavedSession {
            active: 2,
            tabs: vec![
                SavedTab {
                    path: a.clone(),
                    offset: 3,
                },
                SavedTab {
                    path: gone,
                    offset: 10,
                },
                SavedTab {
                    path: b.clone(),
                    offset: 5,
                },
            ],
        };
        let encoded = format(&original);
        assert_eq!(parse(&encoded), original);

        let io = IoCtx::for_background_thread();
        let (filtered, missing) = filter_existing_sync(&io, original);
        assert_eq!(missing, 1);
        assert_eq!(filtered.active, 1, "active index follows b.txt");
        assert_eq!(
            filtered.tabs,
            vec![
                SavedTab { path: a, offset: 3 },
                SavedTab { path: b, offset: 5 },
            ]
        );
        assert_eq!(
            missing_note(missing).as_deref(),
            Some("skipped 1 missing file from the last session")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

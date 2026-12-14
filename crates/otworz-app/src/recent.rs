//! The files opened last, for File › Open Recent and for empty windows (ADR-0024). They
//! are kept in `recent-files` next to the settings, one path a line, newest first.
//!
//! The list is read on a thread before the application starts and written on another.
//! Until it has been read, nothing is written, so that files opened in the first moments
//! do not replace the list; they are put before it when it arrives. A list that cannot be
//! read is never overwritten.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use futures::channel::oneshot;
use gpui::{App, Global, Task};

use otworz_storage::IoCtx;

use crate::user_data::{self, Saver};

/// In the menu and in the file.
pub const MAX_RECENT: usize = 15;
/// Enough for that many long paths.
const MAX_FILE: u64 = 256 << 10;
const QUIT_WAIT: Duration = Duration::from_secs(1);
const HEADER: &str = "# The files Otworz opened last, newest first: one path a line.\n";

#[derive(Default)]
struct Recent {
    /// Newest first, at most [`MAX_RECENT`], each once.
    paths: Vec<PathBuf>,
    /// `None` in tests, and where the system has no folder for settings.
    file: Option<PathBuf>,
    /// The file was read, or there is none yet: it can be written.
    loaded: bool,
    /// The list changed since it was read.
    changed: bool,
    saver: Option<Arc<Saver<Vec<PathBuf>>>>,
}

impl Global for Recent {}

/// Where the list is kept.
pub fn file() -> Option<PathBuf> {
    user_data::folder().map(|folder| folder.join("recent-files"))
}

/// The list as read, or why it could not be.
pub type Loading = oneshot::Receiver<Result<Vec<PathBuf>, String>>;

/// Starts reading the list, before the application starts.
pub fn load(file: Option<PathBuf>) -> Option<Loading> {
    let file = file?;
    let (loaded, loading) = oneshot::channel();
    let spawned = thread::Builder::new()
        .name("otworz-recent-load".to_owned())
        .spawn(move || {
            let io = IoCtx::for_background_thread();
            let paths = match user_data::read(&io, &file, MAX_FILE) {
                Ok(bytes) => Ok(parse(&bytes)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(e) => Err(format!("cannot read {}: {e}", file.display())),
            };
            let _ = loaded.send(paths);
        });
    spawned.ok().map(|_| loading)
}

/// The list is kept in `file` from now on, once `loading` arrives.
pub fn start(file: Option<PathBuf>, loading: Option<Loading>, cx: &mut App) {
    cx.default_global::<Recent>().file = file;
    let Some(loading) = loading else { return };
    cx.spawn(async move |cx| {
        let loaded = loading.await;
        cx.update(|cx| match loaded {
            Ok(Ok(older)) => {
                let recent = cx.default_global::<Recent>();
                recent.paths = merge(&recent.paths, older);
                recent.loaded = true;
                if recent.changed {
                    save(cx);
                }
            }
            Ok(Err(note)) => user_data::report(note, cx),
            // The thread is gone; the list stays as it is on the disk.
            Err(_) => {}
        });
    })
    .detach();
}

/// Newest first, at most [`MAX_RECENT`].
pub fn list(cx: &App) -> Vec<PathBuf> {
    cx.try_global::<Recent>()
        .map(|recent| recent.paths.clone())
        .unwrap_or_default()
}

/// A file was opened.
pub fn add(path: &Path, cx: &mut App) {
    if !path.is_absolute() {
        return;
    }
    let recent = cx.default_global::<Recent>();
    if recent.paths.first().is_some_and(|first| first == path) {
        return;
    }
    recent.paths = merge(&[path.to_owned()], std::mem::take(&mut recent.paths));
    recent.changed = true;
    save(cx);
}

pub fn clear(cx: &mut App) {
    let recent = cx.default_global::<Recent>();
    recent.paths.clear();
    recent.changed = true;
    save(cx);
}

fn save(cx: &mut App) {
    let notes = user_data::notes(cx);
    let recent = cx.default_global::<Recent>();
    let (Some(file), true) = (recent.file.clone(), recent.loaded) else {
        return;
    };
    if recent.saver.is_none() {
        let write = move |io: &IoCtx, paths: Vec<PathBuf>| {
            let written = user_data::resolve(io, &file)
                .and_then(|file| user_data::replace(io, &file, &format(&paths)));
            written.map_err(|e| format!("cannot keep the list of recent files: {e}"))
        };
        match Saver::spawn("recent", notes, write) {
            Ok(saver) => recent.saver = Some(saver),
            Err(e) => {
                let note = format!("cannot keep the list of recent files: {e}");
                return user_data::report(note, cx);
            }
        }
    }
    if let Some(saver) = &recent.saver {
        saver.save(recent.paths.clone());
    }
}

/// For quitting: waits until the list is on the disk, but not long.
pub fn flush(cx: &mut App) -> Task<()> {
    let saver = cx.default_global::<Recent>().saver.clone();
    cx.background_executor().spawn(async move {
        if let Some(saver) = saver {
            saver.wait(QUIT_WAIT);
        }
    })
}

/// `newer`, then what `older` has that `newer` has not, at most [`MAX_RECENT`].
fn merge(newer: &[PathBuf], older: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut paths = newer.to_vec();
    for path in older {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths.truncate(MAX_RECENT);
    paths
}

/// Lines that are not absolute paths, comments among them, are left out.
fn parse(bytes: &[u8]) -> Vec<PathBuf> {
    let paths = bytes
        .split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.starts_with(b"#"))
        .filter_map(path_of)
        .filter(|path| path.is_absolute());
    merge(&[], paths.collect())
}

fn format(paths: &[PathBuf]) -> Vec<u8> {
    let mut bytes = HEADER.as_bytes().to_vec();
    for line in paths.iter().filter_map(|path| line_of(path)) {
        bytes.extend_from_slice(&line);
        bytes.push(b'\n');
    }
    bytes
}

/// Paths are bytes on Unix, and need not be UTF-8 (FR-OPEN-1).
#[cfg(unix)]
fn path_of(line: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    (!line.is_empty()).then(|| std::ffi::OsStr::from_bytes(line).into())
}

#[cfg(unix)]
fn line_of(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    (!bytes.contains(&b'\n') && !bytes.ends_with(b"\r")).then(|| bytes.to_vec())
}

/// Windows paths that are not Unicode are not kept.
#[cfg(not(unix))]
fn path_of(line: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(line)
        .ok()
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
}

#[cfg(not(unix))]
fn line_of(path: &Path) -> Option<Vec<u8>> {
    let text = path.to_str()?;
    (!text.contains(['\n', '\r'])).then(|| text.as_bytes().to_vec())
}

#[cfg(test)]
mod tests;

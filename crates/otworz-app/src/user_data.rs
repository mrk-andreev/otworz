//! The folder where Otworz keeps what it learns about the user: the settings (ADR-0022) and
//! the files opened last (ADR-0024). How files there are read and written, and how
//! problems with them are shown.
//!
//! Nothing here runs on the UI thread except [`report`] and [`take_note`]. What blocks
//! takes an [`IoCtx`].

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::{Sender, channel};
use gpui::{App, Global};
use otworz_storage::IoCtx;

use crate::open;

/// In the folder for application settings of each system.
pub fn folder() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Application Support/Otworz"))
    } else if cfg!(windows) {
        var("APPDATA").map(|data| data.join("Otworz"))
    } else {
        var("XDG_CONFIG_HOME")
            .or_else(|| var("HOME").map(|home| home.join(".config")))
            .map(|config| config.join("otworz"))
    }
}

/// Reads a file of at most `max` bytes. A larger one is an error: it is not ours to
/// overwrite.
pub fn read(_io: &IoCtx, path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        let message = format!("larger than {} kB", max >> 10);
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(bytes)
}

/// Where to write `path`: where a link points to, as editors do, so that links into a
/// folder of dotfiles keep working.
pub fn resolve(_io: &IoCtx, path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(path.to_owned()),
        Err(e) => Err(e),
    }
}

/// Writes as a document is saved (ADR-0011): to a new file that is flushed and then put in
/// the place of the old one, so that a crash leaves the old file or the new one. `path`
/// comes from [`resolve`].
pub fn replace(_io: &IoCtx, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = folder.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = File::create(&temporary)?;
        file.write_all(bytes)?;
        if let Ok(old) = fs::metadata(path) {
            file.set_permissions(old.permissions())?;
        }
        // `F_FULLFSYNC` on macOS.
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written?;
    #[cfg(unix)]
    File::open(folder)?.sync_all()?;
    Ok(())
}

/// Writes one after the other on a thread of its own. Only the newest value waits, so a
/// change made ten times in a row is written at most twice.
pub struct Saver<T> {
    slot: Mutex<Slot<T>>,
    changed: Condvar,
}

struct Slot<T> {
    next: Option<T>,
    writing: bool,
}

impl<T: Send + 'static> Saver<T> {
    /// `write` returns the note to show when it fails.
    pub fn spawn(
        name: &str,
        notes: Sender<String>,
        write: impl FnMut(&IoCtx, T) -> Result<(), String> + Send + 'static,
    ) -> io::Result<Arc<Self>> {
        let saver = Arc::new(Self {
            slot: Mutex::new(Slot {
                next: None,
                writing: false,
            }),
            changed: Condvar::new(),
        });
        let serving = Arc::clone(&saver);
        thread::Builder::new()
            .name(format!("otworz-{name}-save"))
            .spawn(move || serving.serve(notes, write))?;
        Ok(saver)
    }

    fn lock(&self) -> MutexGuard<'_, Slot<T>> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn save(&self, value: T) {
        self.lock().next = Some(value);
        self.changed.notify_all();
    }

    fn serve(
        &self,
        mut notes: Sender<String>,
        mut write: impl FnMut(&IoCtx, T) -> Result<(), String>,
    ) {
        let io = IoCtx::for_background_thread();
        loop {
            let mut slot = self.lock();
            let value = loop {
                if let Some(value) = slot.next.take() {
                    break value;
                }
                slot = self
                    .changed
                    .wait(slot)
                    .unwrap_or_else(PoisonError::into_inner);
            };
            slot.writing = true;
            drop(slot);
            if let Err(note) = write(&io, value) {
                // A full channel has a note already.
                let _ = notes.try_send(note);
            }
            // After the note, so that whoever waits for the write finds it.
            self.lock().writing = false;
            self.changed.notify_all();
        }
    }

    /// Waits until what was asked for is on the disk, or for at most `limit`.
    pub fn wait(&self, limit: Duration) {
        let slot = self.lock();
        let busy = |slot: &mut Slot<T>| slot.writing || slot.next.is_some();
        let _ = self.changed.wait_timeout_while(slot, limit, busy);
    }
}

#[derive(Default)]
struct Notes {
    sender: Option<Sender<String>>,
    /// For the first window, which is not there yet.
    pending: Option<String>,
}

impl Global for Notes {}

/// Problems from saving are shown in a window from now on.
pub fn start(cx: &mut App) {
    let (sender, mut received) = channel::<String>(1);
    cx.spawn(async move |cx| {
        while let Some(note) = received.next().await {
            cx.update(|cx| report(note, cx));
        }
    })
    .detach();
    cx.default_global::<Notes>().sender = Some(sender);
}

/// Where savers send their problems. Before [`start`], and in tests that do not call it,
/// nowhere.
pub fn notes(cx: &mut App) -> Sender<String> {
    let notes = cx.default_global::<Notes>();
    notes.sender.clone().unwrap_or_else(|| channel(1).0)
}

/// Shows a problem in the window the user works in.
pub fn report(note: String, cx: &mut App) {
    match open::current_window(cx) {
        Some(window) => {
            let _ = window.update(cx, |tabs, _, cx| tabs.show_note(note, cx));
        }
        None => cx.default_global::<Notes>().pending = Some(note),
    }
}

/// A problem from before there was a window.
pub fn take_note(cx: &mut App) -> Option<String> {
    cx.default_global::<Notes>().pending.take()
}

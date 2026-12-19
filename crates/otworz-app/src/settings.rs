//! What the user chose in the settings menu, kept in a file between runs (FR-UI-3,
//! FR-UI-10, ADR-0022).
//!
//! The file is read and written on threads of its own, never on the UI thread. The first
//! window waits a moment for it, so that it does not open in the wrong theme; a slow disk
//! opens it with the defaults, and the settings follow when they arrive.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui::{App, AsyncApp, Global, Task};
use otworz_storage::IoCtx;

use crate::theme::{Theme, ThemeName};
use crate::user_data::{self, Saver};

pub const MIN_FONT_SIZE: u8 = 8;
pub const MAX_FONT_SIZE: u8 = 32;
pub const DEFAULT_FONT_SIZE: u8 = 13;
pub const MIN_TAB_WIDTH: u8 = 1;
pub const MAX_TAB_WIDTH: u8 = 16;
pub const DEFAULT_TAB_WIDTH: u8 = 4;
/// A settings file is a few lines. A larger one is not read, and so not overwritten.
const MAX_FILE: u64 = 64 << 10;
/// How long the first window waits for the settings.
const LOAD_WAIT: Duration = Duration::from_millis(300);
/// How long quitting waits for the settings to be on the disk.
const QUIT_WAIT: Duration = Duration::from_secs(1);
/// At the top of a file that this writes first.
const HEADER: &str = "# Otworz settings. The View menu (behind ☰ in the title bar) changes the
# lines it knows and keeps the others. Remove a line to go back to its default.
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub theme: ThemeName,
    /// Of the text of files, in pixels. Bars and menus keep their size.
    pub font_size: u8,
    /// Whether long lines wrap at the edge of the window (FR-VIEW-6, ADR-0033).
    pub soft_wrap: bool,
    /// Columns per tab stop (FR-EDIT-8).
    pub tab_width: u8,
    /// Whether Tab inserts spaces instead of a tab character (FR-EDIT-8).
    pub indent_with_spaces: bool,
    /// Whether spaces, tabs and line endings are shown with visible marks (FR-VIEW-10).
    pub show_whitespace: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeName::Dark,
            font_size: DEFAULT_FONT_SIZE,
            soft_wrap: true,
            tab_width: DEFAULT_TAB_WIDTH,
            indent_with_spaces: false,
            show_whitespace: false,
        }
    }
}

impl Global for Settings {}

/// Sizes in the text of files, which follow the font size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub font_size: f32,
    pub line_height: f32,
    /// Advance of one character in the fonts of the text, rounded up. Used for the gutter
    /// width and horizontal scroll steps, not for placing text.
    pub char_width: f32,
}

impl Metrics {
    pub fn new(font_size: u8) -> Self {
        let size = f32::from(font_size);
        Self {
            font_size: size,
            // 18 at 13, as before the size could change.
            line_height: (size * 18. / 13.).round(),
            // Menlo, Consolas and DejaVu Sans Mono are about 0.6 em wide.
            char_width: (size * 0.602).ceil(),
        }
    }

    /// Keeps a bit of text visible beside the caret.
    pub fn caret_margin(self) -> f32 {
        3. * self.char_width
    }
}

impl Settings {
    /// The settings of this run, or the defaults before there are any.
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn theme(self, cx: &App) -> &'static Theme {
        self.theme.resolve(crate::theme::system_is_light(cx))
    }

    pub fn metrics(self) -> Metrics {
        Metrics::new(self.font_size)
    }

    /// Reads the lines it knows at the top of a TOML file. What it does not understand
    /// keeps its default, so a mistake in the file never stops the window from opening.
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            // Tables start here, and these keys are at the top.
            if line.trim_start().starts_with('[') {
                break;
            }
            let Some(entry) = Entry::of(line) else {
                continue;
            };
            match entry.key {
                "theme" => {
                    let name = unquote(entry.value).unwrap_or_default();
                    let found = ThemeName::ALL
                        .into_iter()
                        .find(|t| t.key().eq_ignore_ascii_case(name));
                    if let Some(theme) = found {
                        settings.theme = theme;
                    }
                }
                "font_size" => {
                    if let Ok(size) = entry.value.parse::<u64>() {
                        let size = size.clamp(MIN_FONT_SIZE.into(), MAX_FONT_SIZE.into());
                        settings.font_size = u8::try_from(size).unwrap_or(DEFAULT_FONT_SIZE);
                    }
                }
                "soft_wrap" => match entry.value {
                    "true" => settings.soft_wrap = true,
                    "false" => settings.soft_wrap = false,
                    _ => {}
                },
                "tab_width" => {
                    if let Ok(width) = entry.value.parse::<u64>() {
                        let width = width.clamp(MIN_TAB_WIDTH.into(), MAX_TAB_WIDTH.into());
                        settings.tab_width = u8::try_from(width).unwrap_or(DEFAULT_TAB_WIDTH);
                    }
                }
                "indent_with_spaces" => match entry.value {
                    "true" => settings.indent_with_spaces = true,
                    "false" => settings.indent_with_spaces = false,
                    _ => {}
                },
                "show_whitespace" => match entry.value {
                    "true" => settings.show_whitespace = true,
                    "false" => settings.show_whitespace = false,
                    _ => {}
                },
                _ => {}
            }
        }
        settings
    }

    /// `old` with the lines of these settings changed, and added at the top if they are
    /// missing. Other lines, comments among them, stay as they are.
    pub fn written_into(self, old: &str) -> String {
        let values = [
            ("theme", format!("\"{}\"", self.theme.key())),
            ("font_size", self.font_size.to_string()),
            ("soft_wrap", self.soft_wrap.to_string()),
            ("tab_width", self.tab_width.to_string()),
            ("indent_with_spaces", self.indent_with_spaces.to_string()),
            ("show_whitespace", self.show_whitespace.to_string()),
        ];
        let mut written = [false; 6];
        let newline = if old.contains("\r\n") { "\r\n" } else { "\n" };
        let mut out = String::with_capacity(old.len() + 128);
        if old.is_empty() {
            out.push_str(HEADER);
        }
        let add_missing = |out: &mut String, written: &[bool; 6]| {
            for ((key, value), written) in values.iter().zip(written) {
                if !written {
                    out.push_str(&format!("{key} = {value}{newline}"));
                }
            }
        };
        let mut at_top = true;
        for line in old.split_inclusive('\n') {
            let content = line.trim_end_matches(['\n', '\r']);
            if at_top && content.trim_start().starts_with('[') {
                at_top = false;
                add_missing(&mut out, &written);
            }
            let known = Entry::of(content)
                .filter(|_| at_top)
                .and_then(|e| Some((values.iter().position(|(key, _)| *key == e.key)?, e)));
            match known {
                Some((i, entry)) => {
                    let (key, value) = &values[i];
                    let ending = &line[content.len()..];
                    out.push_str(&format!("{key} = {value}{}{ending}", entry.comment));
                    written[i] = true;
                }
                None => out.push_str(line),
            }
        }
        if at_top {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(newline);
            }
            add_missing(&mut out, &written);
        }
        out
    }
}

/// `key = value  # comment` in a line.
struct Entry<'a> {
    key: &'a str,
    value: &'a str,
    /// With the space before it, or empty.
    comment: &'a str,
}

impl<'a> Entry<'a> {
    fn of(line: &'a str) -> Option<Self> {
        let line = line.trim_start();
        if line.starts_with('#') {
            return None;
        }
        let (key, rest) = line.split_once('=')?;
        let key = key.trim();
        let key = unquote(key).unwrap_or(key);
        let end = comment_start(rest).unwrap_or(rest.len());
        let value = rest[..end].trim();
        let comment = &rest[rest[..end].trim_end().len()..];
        Some(Self {
            key,
            value,
            comment: comment.trim_end(),
        })
    }
}

/// Where a `#` outside of quotes is.
fn comment_start(text: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (None, '#') => return Some(i),
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            _ => {}
        }
    }
    None
}

fn unquote(text: &str) -> Option<&str> {
    ["\"", "'"]
        .into_iter()
        .find_map(|q| text.strip_prefix(q)?.strip_suffix(q))
}

/// Where the settings are.
pub fn path() -> Option<PathBuf> {
    user_data::folder().map(|folder| folder.join("settings.toml"))
}

/// The settings as read, or why they could not be.
pub type Loading = oneshot::Receiver<Result<Settings, String>>;

/// Starts reading the settings, before the application starts.
pub fn load(path: Option<PathBuf>) -> Option<Loading> {
    let path = path?;
    let (loaded, loading) = oneshot::channel();
    let spawned = thread::Builder::new()
        .name("otworz-settings-load".to_owned())
        .spawn(move || {
            let settings = match read(&IoCtx::for_background_thread(), &path) {
                Ok(text) => Ok(Settings::parse(&text)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
                Err(e) => Err(format!("cannot read {}: {e}", path.display())),
            };
            let _ = loaded.send(settings);
        });
    spawned.ok().map(|_| loading)
}

/// Reads a settings file. Not UTF-8, or too large, is an error: such a file is not ours to
/// overwrite.
fn read(io: &IoCtx, path: &Path) -> io::Result<String> {
    let bytes = user_data::read(io, path, MAX_FILE)?;
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-8"))
}

/// Changes the lines of these settings in the file, and keeps the others.
fn write(io: &IoCtx, path: &Path, settings: Settings) -> io::Result<()> {
    let path = user_data::resolve(io, path)?;
    let old = match read(io, &path) {
        Ok(old) => old,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let new = settings.written_into(&old);
    if new == old {
        return Ok(());
    }
    user_data::replace(io, &path, new.as_bytes())
}

#[derive(Default)]
struct Store {
    /// `None` in tests, and where the system has no folder for settings.
    path: Option<PathBuf>,
    saver: Option<Arc<Saver<Settings>>>,
    /// The user changed a setting, so settings read late are older.
    changed: bool,
}

impl Global for Store {}

/// Settings are saved to `path` from now on.
pub fn start(path: Option<PathBuf>, cx: &mut App) {
    cx.default_global::<Store>().path = path;
}

/// Waits for the settings being read, but not long.
pub async fn arrive(loading: Option<Loading>, cx: &mut AsyncApp) {
    let Some(loading) = loading else { return };
    let timer = cx.background_executor().timer(LOAD_WAIT);
    match select(loading, timer).await {
        Either::Left((loaded, _)) => cx.update(|cx| loaded_now(loaded.ok(), cx)),
        Either::Right(((), loading)) => cx
            .spawn(async move |cx| {
                let loaded = loading.await.ok();
                cx.update(|cx| loaded_now(loaded, cx));
            })
            .detach(),
    }
}

fn loaded_now(loaded: Option<Result<Settings, String>>, cx: &mut App) {
    match loaded {
        // What the user chose meanwhile is newer.
        Some(Ok(settings)) if !cx.default_global::<Store>().changed => cx.set_global(settings),
        Some(Err(note)) => user_data::report(note, cx),
        _ => {}
    }
}

/// Changes the settings of all windows, and saves them.
pub fn change(cx: &mut App, change: impl FnOnce(&mut Settings)) {
    let old = Settings::get(cx);
    let mut settings = old;
    change(&mut settings);
    settings.font_size = settings.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
    if settings == old {
        return;
    }
    cx.set_global(settings);
    let notes = user_data::notes(cx);
    let store = cx.default_global::<Store>();
    store.changed = true;
    let Some(path) = store.path.clone() else {
        return;
    };
    if store.saver.is_none() {
        let write = move |io: &IoCtx, settings| {
            write(io, &path, settings).map_err(|e| format!("cannot save the settings: {e}"))
        };
        match Saver::spawn("settings", notes, write) {
            Ok(saver) => store.saver = Some(saver),
            Err(e) => return user_data::report(format!("cannot save the settings: {e}"), cx),
        }
    }
    if let Some(saver) = &store.saver {
        saver.save(settings);
    }
}

/// For quitting: waits until the settings are on the disk, but not long.
pub fn flush(cx: &mut App) -> Task<()> {
    let saver = cx.default_global::<Store>().saver.clone();
    cx.background_executor().spawn(async move {
        if let Some(saver) = saver {
            saver.wait(QUIT_WAIT);
        }
    })
}

#[cfg(test)]
mod tests;

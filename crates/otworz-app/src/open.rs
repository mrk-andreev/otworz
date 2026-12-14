//! Opening files: which window they go to, and what happens if one is open already.

use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::thread;

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui::{
    App, AsyncApp, Bounds, Entity, Global, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, point, prelude::*, px, size,
};
use otworz_storage::IoCtx;

use crate::args::FileArg;
use crate::instance::{OpenCommand, Waiter};
use crate::last_session::{self, SavedSession, SavedTab};
use crate::pane::{After, Pane};
use crate::session::{self, LeftBehind, Resolved, resolve};
use crate::tabs::{BUTTONS_AT, Tabs};
use crate::user_data;

/// Tells the invocation that its tabs exist. Returns it if it waits for them.
pub type Opened = Box<dyn FnOnce() -> Option<Waiter> + Send>;

#[derive(Default)]
struct Windows {
    /// The window the user worked in last, which may be closed since.
    last: Option<WindowHandle<Tabs>>,
    waiters: Vec<Weak<Waiter>>,
}

impl Global for Windows {}

/// The user switched to this window.
pub fn focused(window: &Window, cx: &mut App) {
    if let Some(handle) = window.window_handle().downcast::<Tabs>() {
        cx.default_global::<Windows>().last = Some(handle);
    }
}

#[cfg(test)]
pub fn focused_handle(handle: WindowHandle<Tabs>, cx: &mut App) {
    cx.default_global::<Windows>().last = Some(handle);
}

/// The application quits, which closes all tabs.
pub fn release_waiters(cx: &mut App) {
    for waiter in cx.default_global::<Windows>().waiters.drain(..) {
        if let Some(waiter) = waiter.upgrade() {
            waiter.finish();
        }
    }
}

/// Ends the sessions of all tabs, for quitting: their changes are saved or given up by
/// now, so their journals go (ADR-0025). The receivers hear when each is done.
pub fn close_sessions(cx: &mut App) -> Vec<futures::channel::oneshot::Receiver<()>> {
    let mut closing = Vec::new();
    for window in cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Tabs>())
    {
        let _ = window.update(cx, |tabs, _, cx| {
            let panes: Vec<_> = tabs.panes().cloned().collect();
            for pane in panes {
                closing.extend(pane.update(cx, Pane::close_session_for_quit));
            }
        });
    }
    closing
}

/// Quits, after asking about changes in every window.
pub fn quit(cx: &mut App) {
    for window in cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Tabs>())
    {
        let asked = window.update(cx, |tabs, window, cx| {
            let asked = tabs.ask_about_changes(After::Quit, window, cx);
            if asked {
                window.activate_window();
            }
            asked
        });
        if asked.unwrap_or(false) {
            return; // comes back here after the answer
        }
    }
    cx.quit();
}

/// The user cancelled, so what they chose not to save before counts again.
pub fn keep_changes(cx: &mut App) {
    for window in cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Tabs>())
    {
        // Only fails if the window has just been closed.
        let _ = window.update(cx, |tabs, _, cx| {
            for pane in tabs.panes() {
                pane.update(cx, |pane, _| pane.keep_changes());
            }
        });
    }
}

/// Opens the files of one command. Commands must run one after the other, so that the
/// second one finds the window of the first.
pub async fn open(command: OpenCommand, opened: Opened, cx: &mut AsyncApp) {
    let OpenCommand {
        cwd,
        files,
        new_window,
        wait: _, // known to `opened`
    } = command;
    let files: Vec<FileArg> = files
        .into_iter()
        .map(|file| cwd.join(file).into_os_string().into())
        .collect();
    if files.is_empty() {
        return;
    }
    let current = if new_window {
        None
    } else {
        cx.update(current_window)
    };
    let window = match current {
        Some(window) => window,
        None => match cx.update(new_empty_window).await {
            Ok(window) => window,
            Err(e) => return eprintln!("otworz: cannot open a window: {e}"),
        },
    };
    let waiter = opened().map(Arc::new);
    let added = window.update(cx, |tabs, window, cx| {
        let windows = cx.default_global::<Windows>();
        windows.waiters.retain(|w| w.strong_count() > 0);
        windows.waiters.extend(waiter.as_ref().map(Arc::downgrade));
        windows.last = window.window_handle().downcast();
        let panes = tabs.add(files.clone(), waiter.as_ref(), window, cx);
        if let Some(note) = user_data::take_note(cx) {
            tabs.show_note(note, cx);
        }
        window.activate_window();
        panes
    });
    let Ok(panes) = added else { return };
    cx.update(|cx| cx.activate(true));
    cx.spawn(async move |cx| look_up(window, panes, files, cx).await)
        .detach();
}

/// Opens files in tabs of this window, or shows the tabs that have them.
pub fn open_in(window: WindowHandle<Tabs>, paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let files: Vec<_> = paths.into_iter().map(FileArg::exact).collect();
    let added = window.update(cx, |tabs, window, cx| {
        tabs.add(files.clone(), None, window, cx)
    });
    let Ok(panes) = added else { return };
    cx.spawn(async move |cx| look_up(window, panes, files, cx).await)
        .detach();
}

/// Saves the tabs and caret offsets of the active window for the next start (FR-UI-15,
/// ADR-0036). Untitled tabs are skipped (the crash journal handles unsaved drafts).
pub fn save_session(cx: &mut App) {
    let Some(window) = current_window(cx) else {
        return;
    };
    let saved = window.read(cx).ok().map(|tabs| {
        let active_pane = tabs.active_pane().cloned();
        let mut out = Vec::new();
        let mut active = 0usize;
        for pane in tabs.panes() {
            let p = pane.read(cx);
            if p.is_untitled() {
                continue;
            }
            if active_pane.as_ref() == Some(pane) {
                active = out.len();
            }
            out.push(SavedTab {
                path: p.path().to_path_buf(),
                offset: p.caret_offset(),
            });
        }
        SavedSession { active, tabs: out }
    });
    if let Some(session) = saved {
        last_session::save(session, cx);
    }
}

/// Reopens the tabs from `saved` in the current window, skipping missing files with a
/// note (FR-UI-15, ADR-0036). File existence is checked on a background thread.
pub async fn restore_session(saved: SavedSession, cx: &mut AsyncApp) {
    let (filtered, missing) = last_session::filter_existing(saved, cx).await;
    let window = match cx.update(current_window) {
        Some(window) => window,
        None => return,
    };
    let files: Vec<FileArg> = filtered
        .tabs
        .into_iter()
        .map(|tab| FileArg {
            at: (tab.offset > 0)
                .then(|| (tab.path.clone(), otworz_editor::Position::Byte(tab.offset))),
            path: tab.path,
        })
        .collect();
    if !files.is_empty() {
        let added = cx.update(|cx| {
            window.update(cx, |tabs, window, cx| {
                let panes = tabs.add(files.clone(), None, window, cx);
                tabs.activate_index(filtered.active, window, cx);
                panes
            })
        });
        if let Ok(panes) = added {
            look_up(window, panes, files, cx).await;
        }
    }
    if let Some(note) = last_session::missing_note(missing) {
        cx.update(|cx| {
            let _ = window.update(cx, |tabs, _, cx| tabs.show_note(note, cx));
        });
    }
}

/// Opens what a crash left unsaved changes for (ADR-0025), in the current window or a
/// new one. Looks on a thread of its own, because it reads the files.
pub async fn left_behind(cx: &mut AsyncApp) {
    let (found, mut result) = futures::channel::oneshot::channel();
    let spawned = thread::Builder::new()
        .name("otworz-journals".to_owned())
        .spawn(move || {
            let _ = found.send(session::left_behind(&IoCtx::for_background_thread()));
        });
    if spawned.is_err() {
        return; // each file still gets its changes back when it is opened
    }
    let Ok(left) = (&mut result).await else {
        return;
    };
    if left.is_empty() {
        return;
    }
    let (mut files, mut untitled) = (Vec::new(), Vec::new());
    for document in left {
        match document {
            LeftBehind::File(path) => files.push(path),
            LeftBehind::Untitled(journal) => untitled.push(journal),
        }
    }
    let window = match cx.update(current_window) {
        Some(window) => window,
        None => match cx.update(new_empty_window).await {
            Ok(window) => window,
            Err(e) => return eprintln!("otworz: cannot open a window: {e}"),
        },
    };
    cx.update(|cx| {
        open_in(window, files, cx);
        let _ = window.update(cx, |tabs, window, cx| {
            tabs.add_recovered(untitled, window, cx);
            window.activate_window();
        });
    });
}

/// File › New Window: a window without tabs, in front.
pub fn new_window(cx: &mut App) {
    let opening = new_empty_window(cx);
    cx.spawn(async move |cx| {
        let window = match opening.await {
            Ok(window) => window,
            Err(e) => return eprintln!("otworz: cannot open a window: {e}"),
        };
        let _ = window.update(cx, |tabs, window, cx| {
            cx.default_global::<Windows>().last = window.window_handle().downcast();
            tabs.focus(window, cx);
            window.activate_window();
        });
    })
    .detach();
}

/// Activates an existing window or opens a new empty window on OS reopen (FR-OPEN-2).
pub fn reopen(cx: &mut App) {
    if let Some(window) = current_window(cx) {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
    } else {
        cx.spawn(async move |cx| {
            let _ = cx.update(new_empty_window).await;
        })
        .detach();
    }
}

pub fn current_window(cx: &mut App) -> Option<WindowHandle<Tabs>> {
    let open = cx.windows();
    let last = cx.default_global::<Windows>().last;
    let last = last.filter(|last| open.iter().any(|w| w.window_id() == last.window_id()));
    last.or_else(|| open.iter().find_map(|w| w.downcast()))
}

fn new_empty_window(cx: &mut App) -> gpui::Task<gpui::Result<WindowHandle<Tabs>>> {
    let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
    let mac = cfg!(target_os = "macos");
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // The window draws its own title bar there (`Tabs::render_title`), and moves itself.
        titlebar: Some(TitlebarOptions {
            title: None,
            appears_transparent: mac,
            traffic_light_position: mac.then(|| point(px(BUTTONS_AT.0), px(BUTTONS_AT.1))),
        }),
        app_owns_titlebar_drag: mac,
        // Wayland finds the icon by it, in the desktop file `otworz.desktop`.
        app_id: Some("otworz".to_owned()),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    let options = WindowOptions {
        icon: crate::icon::for_window(),
        ..options
    };
    cx.open_window(options, |window, cx| cx.new(|cx| Tabs::new(window, cx)))
}

/// Finds out which files the new tabs show. Slow storage delays only this: the tabs
/// are on the screen already.
async fn look_up(
    window: WindowHandle<Tabs>,
    panes: Vec<Entity<Pane>>,
    files: Vec<FileArg>,
    cx: &mut AsyncApp,
) {
    // Bounded by the number of files.
    let (found, mut results) = unbounded();
    let spawned = thread::Builder::new()
        .name("otworz-look-up".to_owned())
        .spawn(move || {
            let io = IoCtx::for_background_thread();
            for file in files {
                if found.unbounded_send(resolve(&io, file)).is_err() {
                    break;
                }
            }
        });
    if spawned.is_err() {
        return; // the worst that can happen is a file in two tabs
    }
    for pane in panes {
        let Some(found) = results.next().await else {
            return;
        };
        cx.update(|cx| looked_up(window, &pane, found, cx));
    }
}

/// If another tab shows the file, that one is used instead (FR-OPEN-6).
fn looked_up(window: WindowHandle<Tabs>, pane: &Entity<Pane>, found: Resolved, cx: &mut App) {
    let Some((other_window, other)) = showing_the_same(pane, &found, cx) else {
        return pane.update(cx, |pane, _| pane.resolved(found));
    };
    let closed = window.update(cx, |tabs, window, cx| {
        if !tabs.panes().any(|p| p == pane) || pane.read(cx).has_changes() {
            return None; // the user was faster
        }
        let active = tabs.active_pane() == Some(pane);
        Some((active, tabs.close(pane, window, cx)))
    });
    let Ok(Some((active, waiters))) = closed else {
        return;
    };
    // Only fails if the window has just been closed.
    let _ = other_window.update(cx, |tabs, window, cx| {
        tabs.open_again(&other, found, waiters, active, window, cx);
        if active {
            window.activate_window();
        }
    });
}

fn showing_the_same(
    pane: &Entity<Pane>,
    found: &Resolved,
    cx: &App,
) -> Option<(WindowHandle<Tabs>, Entity<Pane>)> {
    let id = &found.stamp.as_ref().ok()?.id;
    cx.windows().into_iter().find_map(|window| {
        let window = window.downcast::<Tabs>()?;
        let same = |other: &&Entity<Pane>| {
            *other != pane && other.read(cx).stamp().is_some_and(|stamp| stamp.id == *id)
        };
        let other = window.read(cx).ok()?.panes().find(same)?.clone();
        Some((window, other))
    })
}

#[cfg(test)]
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod tests;

/// Turns animations off if the user asked the system for less motion (FR-UI-7).
// Only macOS so far. Tests must not depend on the settings of the machine.
#[cfg_attr(any(not(target_os = "macos"), test), expect(unused_variables))]
pub fn follow_system_motion(cx: &mut App) {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
        cx.set_reduce_motion(workspace.accessibilityDisplayShouldReduceMotion());
    }
}

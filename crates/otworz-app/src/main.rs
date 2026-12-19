//! Otworz desktop application: the command line and the GPUI front end.
//!
//! Documents are read, changed and saved on background threads, see `session`.

// The UI tests run off-screen on macOS only, so elsewhere their helpers are unused.
#![cfg_attr(all(test, target_os = "windows"), allow(dead_code))]
// No console window when started from Explorer (D-2). The test harness stays a console
// program, so that its output is seen.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod args;
#[cfg(windows)]
mod console;
mod crash_log;
mod field;
mod icon;
mod instance;
mod last_session;
mod open;
mod pane;
mod recent;
mod session;
mod settings;
mod tabs;
mod theme;
mod user_data;

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::channel;
use gpui::App;

use crate::args::Command;
use crate::instance::{Instance, OpenCommand, Role};
use crate::open::Opened;

/// Commands from other invocations that are not handled yet. If there are more, those
/// invocations try again.
const MAX_PENDING: usize = 64;

/// How long quitting waits for the crash journals of closed tabs to be removed.
const JOURNAL_PATIENCE: Duration = Duration::from_secs(2);

/// An instance started for a waiting invocation ends if no files arrive by then: that
/// invocation is gone. It gives up after about ten seconds.
const NO_FILES_LIMIT: Duration = Duration::from_secs(30);

fn main() -> ExitCode {
    crash_log::install();
    let command = args::parse(std::env::args_os().skip(1));
    // The instance started for a waiting invocation prints nothing, and must not get
    // the Ctrl+C of that invocation's terminal.
    #[cfg(windows)]
    if !matches!(command, Ok(Command::InstanceOnly)) {
        console::attach();
    }
    match command {
        Ok(Command::Open {
            files,
            new_window,
            wait,
        }) => start(OpenCommand {
            // Without it, absolute paths still work.
            cwd: std::env::current_dir().unwrap_or_default(),
            files,
            new_window,
            wait,
        }),
        Ok(Command::Version) => {
            println!("otworz {}", env!("OTWORZ_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::InstanceOnly) => instance_only(),
        Ok(Command::Help) => {
            println!("{}", args::USAGE);
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("otworz: {message}\n\n{}", args::USAGE);
            ExitCode::from(2)
        }
    }
}

fn start(command: OpenCommand) -> ExitCode {
    let role = match instance::runtime_dir() {
        Ok(dir) => instance::claim(&dir, &command, start_instance),
        Err(e) => Role::Alone(e.to_string()),
    };
    match role {
        Role::Instance(instance) => run(command, Some(instance)),
        Role::HandedOver => {}
        Role::Lost => {
            eprintln!("otworz: the window closed unexpectedly");
            return ExitCode::FAILURE;
        }
        Role::Alone(why) => {
            if !why.is_empty() {
                eprintln!("otworz: opening a separate window: {why}");
            }
            run(command, None);
        }
    }
    ExitCode::SUCCESS
}

/// Starts another process that becomes the instance. It is not waited for: it lives on
/// after this one has ended.
#[allow(clippy::zombie_processes)]
fn start_instance() -> io::Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg(args::INSTANCE_ONLY)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Ctrl+C in the terminal is for the waiting invocation, not for the instance.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn()?;
    Ok(())
}

fn instance_only() -> ExitCode {
    match instance::runtime_dir().and_then(|dir| instance::instance_only(&dir)) {
        Ok(Some(instance)) => run(OpenCommand::default(), Some(instance)),
        // Another process was faster, and the invocation hands its files to that one.
        Ok(None) => {}
        Err(e) => {
            eprintln!("otworz: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn run(command: OpenCommand, instance: Option<Instance>) {
    let without_files = command.files.is_empty();
    let (mut commands, mut received) = channel::<(OpenCommand, Opened)>(MAX_PENDING);
    // The first command waits for nobody: this process lives until it is quit.
    let first: Opened = Box::new(|| None);
    // Cannot fail, the channel is empty.
    let _ = commands.try_send((command, first));
    let commands = Arc::new(Mutex::new(commands));
    let send_command = {
        let commands = Arc::clone(&commands);
        move |command, opened| {
            let mut commands = commands.lock().unwrap_or_else(PoisonError::into_inner);
            match commands.try_send((command, opened)) {
                Ok(()) => true,
                Err(e) => !e.is_disconnected(),
            }
        }
    };
    if let Some(Err(e)) = instance.map(|i| i.serve(send_command.clone())) {
        eprintln!("otworz: later files will open in separate windows: {e}");
    }
    let settings_path = settings::path();
    let loading = settings::load(settings_path.clone());
    let recent_file = recent::file();
    let recent_loading = recent::load(recent_file.clone());
    let session_file = last_session::file();
    let mut session_loading = last_session::load(session_file.clone());
    // The editor outlives the terminal that started it.
    #[cfg(windows)]
    console::detach();
    let app = gpui_platform::application();
    // OS "Open With" / Apple Events file URLs (FR-OPEN-2).
    let open_urls = send_command;
    app.on_open_urls(move |urls| {
        let files: Vec<OsString> = urls
            .iter()
            .filter_map(|u| file_url_to_path(u))
            .map(PathBuf::into_os_string)
            .collect();
        if !files.is_empty() {
            let cmd = OpenCommand {
                files,
                ..OpenCommand::default()
            };
            let _ = open_urls(cmd, Box::new(|| None));
        }
    });
    app.on_reopen(open::reopen);
    app.run(move |cx: &mut App| {
        // Debug builds stop at blocking I/O on this thread (NFR-RES-1, ADR-0008).
        otworz_storage::mark_ui_thread();
        open::follow_system_motion(cx);
        icon::show_in_dock();
        user_data::start(cx);
        settings::start(settings_path, cx);
        recent::start(recent_file, recent_loading, cx);
        last_session::start(session_file, cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            open::save_session(cx);
            open::release_waiters(cx);
            let (settings, recent, session) = (
                settings::flush(cx),
                recent::flush(cx),
                last_session::flush(cx),
            );
            // Hung storage must not keep the application from quitting. Then a journal
            // stays, and its changes are offered again at the next start.
            let journals = futures::future::join_all(open::close_sessions(cx));
            let patience = cx.background_executor().timer(JOURNAL_PATIENCE);
            async move {
                settings.await;
                recent.await;
                session.await;
                futures::future::select(journals, patience).await;
            }
        })
        .detach();
        if without_files {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(NO_FILES_LIMIT).await;
                cx.update(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                });
            })
            .detach();
        }
        cx.spawn(async move |cx| {
            // The first window opens in the theme the user chose.
            settings::arrive(loading, cx).await;
            let mut first = true;
            while let Some((command, opened)) = received.next().await {
                let empty = command.files.is_empty();
                open::open(command, opened, cx).await;
                // After the files asked for, so that those are shown first.
                if std::mem::take(&mut first) {
                    if empty
                        && let Some(saved) = last_session::arrive(session_loading.take(), cx).await
                        && !saved.tabs.is_empty()
                    {
                        open::restore_session(saved, cx).await;
                    }
                    open::left_behind(cx).await;
                }
            }
        })
        .detach();
    });
}

/// Converts a `file://` URL (or plain filesystem path) from OS "Open With" events into
/// a local path (FR-OPEN-2). Non-file URLs return `None`.
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let raw = if let Some(rest) = url.strip_prefix("file://") {
        let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
        if !path_part.starts_with('/') {
            return None;
        }
        let decoded = percent_decode(path_part);
        // On Windows `file:///C:/foo` has a leading slash before the drive letter.
        #[cfg(windows)]
        let decoded = {
            let bytes = decoded.as_bytes();
            if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
                decoded[1..].to_owned()
            } else {
                decoded
            }
        };
        decoded
    } else if url.is_empty() || url.contains("://") {
        return None;
    } else {
        url.to_owned()
    };
    Some(PathBuf::from(raw))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;

    // covers: FR-OPEN-2
    #[test]
    fn file_urls_decode_to_local_paths() {
        assert_eq!(
            file_url_to_path("file:///Users/demo/my%20file.rs"),
            Some(PathBuf::from("/Users/demo/my file.rs"))
        );
        assert_eq!(
            file_url_to_path("file://localhost/tmp/log%2B1.txt"),
            Some(PathBuf::from("/tmp/log+1.txt"))
        );
        assert_eq!(
            file_url_to_path("/plain/path.txt"),
            Some(PathBuf::from("/plain/path.txt"))
        );
        assert_eq!(file_url_to_path("https://example.com/a.txt"), None);
        assert_eq!(file_url_to_path(""), None);
    }
}

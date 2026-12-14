//! The console of the shell that started Otworz on Windows (D-2, requirements §9.16).
//!
//! `otworz.exe` is a GUI-subsystem program, so that starting it from Explorer shows no
//! console window. Such a program gets no console of its own. It borrows the one of
//! the shell that started it, if there is one, to print `--help`, `--version` and
//! errors, and gives it back before it opens windows.

use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, FreeConsole, GetConsoleMode, GetStdHandle,
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};

/// Sends standard output and errors to the console of the parent process.
///
/// Windows sets the standard handles to that console only where the process was not
/// started with handles of its own (`STARTF_USESTDHANDLES`), so output that the shell
/// redirects to a file or a pipe stays there. Without a parent console, as when
/// started from Explorer, this fails, which is normal and needs no message.
#[allow(unsafe_code)]
pub fn attach() {
    // SAFETY: takes no pointers and has no preconditions.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Leaves the console before the windows open. Every process attached to a console
/// gets its Ctrl+C, and is ended when the console window closes. Neither may end the
/// editor, which outlives the command that started it.
///
/// The standard handles that lead to the console are cleared first: after
/// `FreeConsole` they would be stale, and their values could later name another open
/// file. std's standard streams take a missing handle for output that goes nowhere.
/// Handles to files or pipes stay.
#[allow(unsafe_code)]
pub fn detach() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: takes no pointers. It returns null or INVALID_HANDLE_VALUE where
        // there is no handle, and GetConsoleMode fails for those.
        let handle = unsafe { GetStdHandle(which) };
        let mut mode = 0;
        // SAFETY: `mode` is a valid place for the mode. For a handle that is not a
        // console's the call fails and writes nothing.
        if unsafe { GetConsoleMode(handle, &raw mut mode) } != 0 {
            // SAFETY: null is allowed and means no handle.
            let _ = unsafe { SetStdHandle(which, std::ptr::null_mut()) };
        }
    }
    // SAFETY: takes no pointers and has no preconditions. Without a console it fails,
    // which changes nothing.
    let _ = unsafe { FreeConsole() };
}

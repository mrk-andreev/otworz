//! Single instance (ADR-0014): the first process listens on a per-user local endpoint,
//! a socket on Unix and a named pipe on Windows, and later ones hand their files to it
//! and exit.

#[cfg(any(unix, windows))]
mod message;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::ffi::OsString;
use std::path::PathBuf;

#[cfg(unix)]
pub use unix::{Instance, Waiter, claim, instance_only, runtime_dir};
#[cfg(windows)]
pub use windows::{Instance, Waiter, claim, instance_only, runtime_dir};

/// What one invocation asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenCommand {
    /// Relative paths start here.
    pub cwd: PathBuf,
    /// As given on the command line.
    pub files: Vec<OsString>,
    pub new_window: bool,
    pub wait: bool,
}

/// What this process is to do.
#[derive(Debug)]
#[cfg_attr(not(any(unix, windows)), allow(dead_code))] // always `Alone` there
pub enum Role {
    /// Show windows, and serve later invocations.
    Instance(Instance),
    /// Nothing: a running instance has opened the files. With `wait`, their tabs have
    /// been closed since.
    HandedOver,
    /// Nothing, but the instance ended while this process waited for its tabs.
    Lost,
    /// Show windows without serving others, for this reason.
    Alone(String),
}

#[cfg(not(any(unix, windows)))]
pub use stub::{Instance, Waiter, claim, instance_only, runtime_dir};

#[cfg(not(any(unix, windows)))]
mod stub {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{OpenCommand, Role};

    #[derive(Debug)]
    pub enum Instance {}

    impl Instance {
        pub fn serve(
            self,
            _: impl Fn(OpenCommand, Box<dyn FnOnce() -> Option<Waiter> + Send>) -> bool + Send + 'static,
        ) -> io::Result<()> {
            match self {}
        }
    }

    #[derive(Debug)]
    pub enum Waiter {}

    impl Waiter {
        pub fn finish(&self) {
            match *self {}
        }
    }

    pub fn runtime_dir() -> io::Result<PathBuf> {
        Ok(std::env::temp_dir())
    }

    pub fn claim(_: &Path, _: &OpenCommand, _: impl FnMut() -> io::Result<()>) -> Role {
        Role::Alone(String::new())
    }

    pub fn instance_only(_: &Path) -> io::Result<Option<Instance>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

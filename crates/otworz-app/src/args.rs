//! Command-line arguments. Paths are OS strings, not necessarily UTF-8 (FR-OPEN-1).

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use otworz_editor::Position;

pub const USAGE: &str = "\
Usage: otworz [OPTIONS] FILE[:LINE[:COLUMN]]...

Opens each file in a tab, in the otworz window that is already open if there is one.
Files can have any size and any content.
A file whose name really ends in :LINE is opened as it is.

Options:
  -n, --new-window  Open the files in a new window
  -w, --wait        Return only when the tabs are closed, for use as $EDITOR
  -h, --help        Show this help
  -V, --version     Show the version
  --                Treat everything after this as a file name";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Open {
        files: Vec<OsString>,
        new_window: bool,
        wait: bool,
    },
    Help,
    Version,
    /// Become the instance without files, for an invocation that waits (ADR-0014). Not
    /// in the usage text: only otworz itself starts it.
    InstanceOnly,
}

/// The argument for [`Command::InstanceOnly`].
pub const INSTANCE_ONLY: &str = "--instance-only";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileArg {
    /// Exactly what was given.
    pub path: PathBuf,
    /// What it means if no file has that name: `PATH:LINE[:COLUMN]`.
    pub at: Option<(PathBuf, Position)>,
}

impl FileArg {
    /// A path that is already resolved.
    pub fn exact(path: PathBuf) -> Self {
        Self { path, at: None }
    }
}

impl From<OsString> for FileArg {
    fn from(arg: OsString) -> Self {
        Self {
            at: split_position(&arg),
            path: arg.into(),
        }
    }
}

fn split_position(arg: &OsStr) -> Option<(PathBuf, Position)> {
    let bytes = arg.as_encoded_bytes();
    let parse = |colon: usize| {
        let position = Position::parse(str::from_utf8(&bytes[colon + 1..]).ok()?)?;
        let by_line = matches!(position, Position::Line { .. });
        (colon > 0 && by_line).then(|| Some((prefix(arg, colon)?, position)))?
    };
    let last = memchr::memrchr(b':', bytes)?;
    memchr::memrchr(b':', &bytes[..last])
        .and_then(parse)
        .or_else(|| parse(last))
}

#[cfg(unix)]
fn prefix(arg: &OsStr, len: usize) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(OsStr::from_bytes(&arg.as_bytes()[..len]).into())
}

#[cfg(not(unix))]
fn prefix(arg: &OsStr, len: usize) -> Option<PathBuf> {
    Some(arg.to_str()?[..len].into())
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut files = Vec::new();
    let (mut new_window, mut wait) = (false, false);
    let mut only_paths = false;
    for arg in args {
        match arg.to_str() {
            Some("--") if !only_paths => only_paths = true,
            Some("-h" | "--help") if !only_paths => return Ok(Command::Help),
            Some("-V" | "--version") if !only_paths => return Ok(Command::Version),
            Some("-n" | "--new-window") if !only_paths => new_window = true,
            Some("-w" | "--wait") if !only_paths => wait = true,
            Some(INSTANCE_ONLY) if !only_paths => return Ok(Command::InstanceOnly),
            Some(option) if !only_paths && option.starts_with('-') => {
                return Err(format!("unknown option {option}"));
            }
            _ => files.push(arg),
        }
    }
    if files.is_empty() {
        return Err("no file given".to_owned());
    }
    Ok(Command::Open {
        files,
        new_window,
        wait,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    // covers: FR-OPEN-1
    #[test]
    fn paths_and_options() {
        let open = |files: &[&str]| {
            Ok(Command::Open {
                files: files.iter().map(OsString::from).collect(),
                new_window: false,
                wait: false,
            })
        };
        assert_eq!(
            parse_strs(&["a.txt", "b c.txt"]),
            open(&["a.txt", "b c.txt"])
        );
        assert_eq!(parse_strs(&["--", "--help"]), open(&["--help"]));
        assert_eq!(parse_strs(&["--version"]), Ok(Command::Version));
        assert_eq!(parse_strs(&["a.txt", "-h"]), Ok(Command::Help));
        let both = Ok(Command::Open {
            files: vec!["a.txt".into()],
            new_window: true,
            wait: true,
        });
        assert_eq!(parse_strs(&["--wait", "a.txt", "--new-window"]), both);
        assert_eq!(parse_strs(&["-n", "-w", "a.txt"]), both);
        assert!(parse_strs(&["--wait"]).is_err());
        assert_eq!(parse_strs(&[INSTANCE_ONLY]), Ok(Command::InstanceOnly));
        assert!(parse_strs(&["--nope"]).is_err());
        assert!(parse_strs(&[]).is_err());
    }

    // covers: FR-OPEN-1
    #[test]
    fn positions_after_the_path() {
        let at = |arg: &str| {
            let (path, position) = FileArg::from(OsString::from(arg)).at?;
            Some((path.to_str().unwrap().to_owned(), position))
        };
        let line = |path: &str, line, column| {
            let position = Position::Line { line, column };
            Some((path.to_owned(), position))
        };
        assert_eq!(at("a.rs:12"), line("a.rs", 12, None));
        assert_eq!(at("a.rs:12:7"), line("a.rs", 12, Some(7)));
        assert_eq!(at("a:b:12"), line("a:b", 12, None));
        assert_eq!(at("C:\\x.txt:3"), line("C:\\x.txt", 3, None));
        for arg in [
            "a.rs", "a.rs:", "a.rs:0", "a.rs:x", ":12", "a.rs:@5", "C:\\x",
        ] {
            assert_eq!(at(arg), None, "{arg}");
        }
        let arg = FileArg::from(OsString::from("a.rs:12"));
        assert_eq!(arg.path, PathBuf::from("a.rs:12"));
    }

    #[cfg(unix)]
    #[test]
    fn positions_after_a_path_that_is_not_utf8() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let arg = FileArg::from(OsString::from_vec(b"\xff.txt:9".to_vec()));
        let (path, _) = arg.at.unwrap();
        assert_eq!(path.as_os_str().as_bytes(), b"\xff.txt");
    }
}

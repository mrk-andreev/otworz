//! The message from an invocation to the running instance:
//! `magic, version: u16, length: u32, body`, little-endian. The body holds the flags and
//! length-prefixed OS strings. Paths are what the system uses: bytes, not necessarily
//! UTF-8, on Unix, and UTF-16, not necessarily valid, on Windows.
//!
//! The instance answers with single bytes.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read};

use super::OpenCommand;

/// Change it when the format changes. Both sides then refuse each other politely.
pub const VERSION: u16 = 1;
const MAGIC: [u8; 4] = *b"OTWZ";
/// More than an operating system accepts as a command line.
const MAX_BODY: u32 = 4 << 20;

const NEW_WINDOW: u8 = 1;
const WAIT: u8 = 2;

/// Replies of the instance. The connection stays open between `OPENED` and `CLOSED` if
/// the invocation waits.
pub const OPENED: u8 = 1;
pub const CLOSED: u8 = 2;
pub const OTHER_VERSION: u8 = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    Open(OpenCommand),
    OtherVersion,
}

pub fn encode(command: &OpenCommand) -> io::Result<Vec<u8>> {
    let flags = u8::from(command.new_window) * NEW_WINDOW + u8::from(command.wait) * WAIT;
    let mut body = vec![flags];
    let cwd = command.cwd.as_os_str().to_owned();
    for text in std::iter::once(&cwd).chain(&command.files) {
        let bytes = to_bytes(text);
        body.extend(u32::try_from(bytes.len()).map_err(too_long)?.to_le_bytes());
        body.extend(bytes);
    }
    let len = u32::try_from(body.len()).map_err(too_long)?;
    if len > MAX_BODY {
        return Err(too_long(()));
    }
    let mut message = MAGIC.to_vec();
    message.extend(VERSION.to_le_bytes());
    message.extend(len.to_le_bytes());
    message.extend(body);
    Ok(message)
}

pub fn read(from: &mut impl Read) -> io::Result<Received> {
    let mut head = [0; 6];
    from.read_exact(&mut head)?;
    if head[..4] != MAGIC {
        return Err(invalid());
    }
    if head[4..] != VERSION.to_le_bytes() {
        return Ok(Received::OtherVersion);
    }
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MAX_BODY {
        return Err(invalid());
    }
    let mut body = vec![0; len as usize];
    from.read_exact(&mut body)?;
    parse(&body).map(Received::Open).ok_or_else(invalid)
}

fn parse(body: &[u8]) -> Option<OpenCommand> {
    let (flags, mut rest) = body.split_first()?;
    let mut texts = Vec::new();
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let (text, tail) = tail.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        texts.push(from_bytes(text)?);
        rest = tail;
    }
    let mut texts = texts.into_iter();
    Some(OpenCommand {
        cwd: texts.next()?.into(),
        files: texts.collect(),
        new_window: flags & NEW_WINDOW != 0,
        wait: flags & WAIT != 0,
    })
}

#[cfg(unix)]
fn to_bytes(text: &OsStr) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(text).to_vec()
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)]
fn from_bytes(bytes: &[u8]) -> Option<OsString> {
    Some(std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec()))
}

#[cfg(windows)]
fn to_bytes(text: &OsStr) -> Vec<u8> {
    std::os::windows::ffi::OsStrExt::encode_wide(text)
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Any sequence of `u16`s is a Windows string.
#[cfg(windows)]
fn from_bytes(bytes: &[u8]) -> Option<OsString> {
    let (pairs, []) = bytes.as_chunks::<2>() else {
        return None;
    };
    let wide: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    Some(std::os::windows::ffi::OsStringExt::from_wide(&wide))
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "not a message from otworz")
}

fn too_long<T>(_: T) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "the file list is too long")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command() -> OpenCommand {
        OpenCommand {
            cwd: "/work dir".into(),
            files: vec!["a.txt:12".into(), "я.log".into(), OsString::new()],
            new_window: true,
            wait: false,
        }
    }

    // covers: FR-OPEN-7
    #[test]
    fn arrives_as_it_was_sent() {
        for (new_window, wait) in [(false, false), (true, false), (false, true), (true, true)] {
            let command = OpenCommand {
                new_window,
                wait,
                ..command()
            };
            let bytes = encode(&command).unwrap();
            assert_eq!(
                read(&mut bytes.as_slice()).unwrap(),
                Received::Open(command)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn paths_that_are_not_utf8_arrive_too() {
        use std::os::unix::ffi::OsStringExt;
        let command = OpenCommand {
            files: vec![OsString::from_vec(b"\xff\xfe.txt".to_vec())],
            ..command()
        };
        let bytes = encode(&command).unwrap();
        assert_eq!(
            read(&mut bytes.as_slice()).unwrap(),
            Received::Open(command)
        );
    }

    #[cfg(windows)]
    #[test]
    fn paths_that_are_not_valid_utf16_arrive_too() {
        use std::os::windows::ffi::OsStringExt;
        let command = OpenCommand {
            files: vec![OsString::from_wide(&[0xd800, u16::from(b'a')])],
            ..command()
        };
        let bytes = encode(&command).unwrap();
        assert_eq!(
            read(&mut bytes.as_slice()).unwrap(),
            Received::Open(command)
        );
    }

    #[test]
    fn damaged_messages_are_errors() {
        let good = encode(&command()).unwrap();
        for len in 0..good.len() {
            assert!(read(&mut &good[..len]).is_err(), "cut at {len}");
        }
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0xff;
            let _ = read(&mut bad.as_slice()); // any answer, but no panic
        }
        let mut huge = good.clone();
        huge[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read(&mut huge.as_slice()).is_err());
        let mut newer = good;
        newer[4] += 1;
        assert_eq!(read(&mut newer.as_slice()).unwrap(), Received::OtherVersion);
    }
}

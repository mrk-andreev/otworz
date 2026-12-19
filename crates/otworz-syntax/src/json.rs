//! JSON and JSON Lines. No token continues on the next line, so lexing can start at any
//! line. Text that is not JSON has no class.

use crate::words::{Prefix, Words, is_word, word_len};
use crate::{Class, Sink, find};

pub const WORDS: &Words = &Words::new(&[
    ("false", Class::Constant),
    ("null", Class::Constant),
    ("true", Class::Constant),
]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Between,
    String { escaped: bool },
    Number,
    Word(Prefix),
}

impl State {
    pub const START: Self = Self::Between;
}

pub fn run(mut state: State, bytes: &[u8], sink: &mut impl Sink) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    // A string that is a key if a colon follows.
    let mut string = None;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between => {
                if !b.is_ascii_whitespace()
                    && let Some(range) = string.take()
                {
                    sink.token(range, if b == b':' { Class::Key } else { Class::String });
                }
                start = at;
                match b {
                    b'"' => state = State::String { escaped: false },
                    b'-' | b'0'..=b'9' => state = State::Number,
                    b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                        sink.token(at..at + 1, Class::Punctuation);
                    }
                    _ if is_word(b) => {
                        let len = word_len(&bytes[at..]);
                        let word = &bytes[at..at + len];
                        at += len;
                        if at == bytes.len() {
                            state = State::Word(Prefix::EMPTY.then(WORDS, word));
                        } else if let Some((_, class)) = WORDS.find(word) {
                            sink.token(start..at, *class);
                        }
                        continue;
                    }
                    _ => {}
                }
                at += 1;
            }
            State::String { escaped: true } => {
                state = match b {
                    b'\n' => {
                        sink.token(start..at, Class::String);
                        State::Between
                    }
                    _ => State::String { escaped: false },
                };
                at += 1;
            }
            State::String { escaped: false } => {
                let end = |b| b == b'"' || b == b'\\' || b == b'\n';
                let Some(len) = find(&bytes[at..], end) else {
                    break;
                };
                at += len + 1;
                state = match bytes[at - 1] {
                    b'\\' => State::String { escaped: true },
                    b'"' => {
                        string = Some(start..at);
                        State::Between
                    }
                    _ => {
                        sink.token(start..at - 1, Class::String);
                        State::Between
                    }
                };
            }
            State::Number => {
                let part = |b: &u8| matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-');
                let Some(len) = bytes[at..].iter().position(|b| !part(b)) else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Number);
                state = State::Between;
            }
            State::Word(prefix) => {
                // It started before `bytes`.
                let len = word_len(&bytes[at..]);
                let prefix = prefix.then(WORDS, &bytes[at..at + len]);
                at += len;
                if at == bytes.len() {
                    state = State::Word(prefix);
                } else {
                    if let Some((_, class)) = prefix.entry(WORDS) {
                        sink.token(start..at, *class);
                    }
                    state = State::Between;
                }
            }
        }
    }
    let rest = start..bytes.len();
    match state {
        State::Between => sink.token(string.unwrap_or(0..0), Class::String),
        State::String { .. } => sink.token(rest, Class::String),
        State::Number => sink.token(rest, Class::Number),
        State::Word(prefix) => {
            if let Some((_, class)) = prefix.entry(WORDS) {
                sink.token(rest, *class);
            }
        }
    }
    state
}

//! Log files (FR-SYN-1, M6).
//!
//! Line-local lexer (every line starts in `Between`, so `advance` skips straight to the
//! last newline). Highlights severity levels, timestamps/numbers, quoted strings, and
//! `key=value` keys.

use crate::words::{Prefix, Words, is_word, word_len};
use crate::{Class, Sink, find};

pub const WORDS: &Words = &Words::new(&[
    ("ALERT", Class::Keyword),
    ("CRIT", Class::Keyword),
    ("CRITICAL", Class::Keyword),
    ("DEBUG", Class::Comment),
    ("EMERG", Class::Keyword),
    ("ERR", Class::Keyword),
    ("ERROR", Class::Keyword),
    ("FATAL", Class::Keyword),
    ("INFO", Class::Builtin),
    ("NOTICE", Class::Builtin),
    ("OK", Class::Builtin),
    ("PANIC", Class::Keyword),
    ("SEVERE", Class::Keyword),
    ("TRACE", Class::Comment),
    ("VERBOSE", Class::Comment),
    ("WARN", Class::Definition),
    ("WARNING", Class::Definition),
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
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between => {
                start = at;
                match b {
                    b'"' => {
                        state = State::String { escaped: false };
                        at += 1;
                    }
                    b'0'..=b'9' => {
                        state = State::Number;
                        at += 1;
                    }
                    _ if is_word(b) => {
                        let len = word_len(&bytes[at..]);
                        let word = &bytes[at..at + len];
                        at += len;
                        if at == bytes.len() {
                            state = State::Word(Prefix::EMPTY.then(WORDS, word));
                        } else if bytes[at] == b'=' {
                            sink.token(start..at, Class::Key);
                        } else if let Some((_, class)) = WORDS.find(word) {
                            sink.token(start..at, *class);
                        }
                    }
                    _ => at += 1,
                }
            }
            State::String { escaped: true } => {
                state = if b == b'\n' {
                    sink.token(start..at, Class::String);
                    State::Between
                } else {
                    State::String { escaped: false }
                };
                at += 1;
            }
            State::String { escaped: false } => {
                let end = |c| c == b'"' || c == b'\\' || c == b'\n';
                let Some(len) = find(&bytes[at..], end) else {
                    break;
                };
                at += len + 1;
                state = match bytes[at - 1] {
                    b'\\' => State::String { escaped: true },
                    b'"' => {
                        sink.token(start..at, Class::String);
                        State::Between
                    }
                    _ => {
                        sink.token(start..at - 1, Class::String);
                        State::Between
                    }
                };
            }
            State::Number => {
                let part = |c: &u8| {
                    c.is_ascii_digit() || matches!(c, b'-' | b':' | b'.' | b'T' | b'Z' | b'+')
                };
                let Some(len) = bytes[at..].iter().position(|c| !part(c)) else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Number);
                state = State::Between;
            }
            State::Word(prefix) => {
                let len = word_len(&bytes[at..]);
                let prefix = prefix.then(WORDS, &bytes[at..at + len]);
                at += len;
                if at == bytes.len() {
                    state = State::Word(prefix);
                } else {
                    if bytes[at] == b'=' {
                        sink.token(start..at, Class::Key);
                    } else if let Some((_, class)) = prefix.entry(WORDS) {
                        sink.token(start..at, *class);
                    }
                    state = State::Between;
                }
            }
        }
    }
    let rest = start..bytes.len();
    match state {
        State::Between => {}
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

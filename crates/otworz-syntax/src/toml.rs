//! TOML configuration files (FR-SYN-1, M6).
//!
//! Resumable byte-level lexer with ≤ 4 bytes of state. Handles comments (`#`), table
//! headers (`[table]`, `[[array]]`), bare and quoted keys, single- and multi-line basic
//! and literal strings, booleans, numbers, and ISO dates/times.

use crate::words::{Prefix, Words, is_word, word_len};
use crate::{Class, Sink, find};

pub const WORDS: &Words = &Words::new(&[
    ("false", Class::Constant),
    ("inf", Class::Number),
    ("nan", Class::Number),
    ("true", Class::Constant),
]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Start of a line (after optional spaces/tabs): table headers or keys can appear.
    LineStart,
    /// In a table header `[...]` until `]` or `\n`.
    Heading,
    /// In a value expression (after `=`).
    Value,
    /// `#` comment until `\n`.
    Comment,
    /// Opening quote seen: waiting to see if it becomes `"""` or `'''`.
    QuoteOpen { double: bool, count: u8 },
    /// Single-line `"..."` or `'...'`.
    String { double: bool, escaped: bool },
    /// Multi-line `"""..."""` or `'''...'''`.
    MultiString {
        double: bool,
        escaped: bool,
        closing: u8,
    },
    /// Number or ISO date/time literal.
    Number,
    /// Identifier/boolean in value position.
    Word(Prefix),
}

impl State {
    pub const START: Self = Self::LineStart;
}

pub fn run(mut state: State, bytes: &[u8], sink: &mut impl Sink) -> State {
    let mut at = 0;
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::LineStart => {
                start = at;
                match b {
                    b' ' | b'\t' | b'\r' | b'\n' => at += 1,
                    b'#' => {
                        state = State::Comment;
                        at += 1;
                    }
                    b'[' => {
                        state = State::Heading;
                        at += 1;
                    }
                    b'"' => {
                        state = State::QuoteOpen {
                            double: true,
                            count: 1,
                        };
                        at += 1;
                    }
                    b'\'' => {
                        state = State::QuoteOpen {
                            double: false,
                            count: 1,
                        };
                        at += 1;
                    }
                    b'=' => {
                        sink.token(at..at + 1, Class::Punctuation);
                        state = State::Value;
                        at += 1;
                    }
                    b if is_bare_key(b) => {
                        let len = bytes[at..].iter().take_while(|&&c| is_bare_key(c)).count();
                        sink.token(at..at + len, Class::Key);
                        at += len;
                    }
                    b'.' => {
                        sink.token(at..at + 1, Class::Punctuation);
                        at += 1;
                    }
                    _ => {
                        state = State::Value;
                    }
                }
            }
            State::Heading => {
                if let Some(len) = find(&bytes[at..], |c| c == b'\n' || c == b'#') {
                    at += len;
                    sink.token(start..at, Class::Heading);
                    state = if bytes[at] == b'#' {
                        start = at;
                        at += 1;
                        State::Comment
                    } else {
                        at += 1;
                        State::LineStart
                    };
                } else {
                    at = bytes.len();
                }
            }
            State::Value => {
                start = at;
                match b {
                    b'\n' => {
                        state = State::LineStart;
                        at += 1;
                    }
                    b'#' => {
                        state = State::Comment;
                        at += 1;
                    }
                    b'"' => {
                        state = State::QuoteOpen {
                            double: true,
                            count: 1,
                        };
                        at += 1;
                    }
                    b'\'' => {
                        state = State::QuoteOpen {
                            double: false,
                            count: 1,
                        };
                        at += 1;
                    }
                    b'0'..=b'9' => {
                        state = State::Number;
                        at += 1;
                    }
                    b'+' | b'-' if bytes.get(at + 1).is_some_and(u8::is_ascii_digit) => {
                        state = State::Number;
                        at += 1;
                    }
                    b'{' | b'}' | b'[' | b']' | b',' | b'=' | b'.' => {
                        sink.token(at..at + 1, Class::Punctuation);
                        at += 1;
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
                    }
                    _ => at += 1,
                }
            }
            State::Comment => {
                if let Some(len) = find(&bytes[at..], |c| c == b'\n') {
                    at += len;
                    sink.token(start..at, Class::Comment);
                    at += 1;
                    state = State::LineStart;
                } else {
                    at = bytes.len();
                }
            }
            State::QuoteOpen { double, count } => {
                let q = if double { b'"' } else { b'\'' };
                if b == q {
                    at += 1;
                    if count == 2 {
                        state = State::MultiString {
                            double,
                            escaped: false,
                            closing: 0,
                        };
                    } else {
                        state = State::QuoteOpen {
                            double,
                            count: count + 1,
                        };
                    }
                } else if count == 2 {
                    // Empty string `""` or `''` followed by non-quote.
                    sink.token(start..at, Class::String);
                    state = State::Value;
                } else {
                    state = State::String {
                        double,
                        escaped: false,
                    };
                }
            }
            State::String {
                double,
                escaped: true,
            } => {
                state = if b == b'\n' {
                    sink.token(start..at, Class::String);
                    State::LineStart
                } else {
                    State::String {
                        double,
                        escaped: false,
                    }
                };
                at += 1;
            }
            State::String {
                double,
                escaped: false,
            } => {
                let q = if double { b'"' } else { b'\'' };
                let end = |c| c == q || c == b'\n' || (double && c == b'\\');
                let Some(len) = find(&bytes[at..], end) else {
                    break;
                };
                at += len + 1;
                let hit = bytes[at - 1];
                if double && hit == b'\\' {
                    state = State::String {
                        double,
                        escaped: true,
                    };
                } else if hit == q {
                    sink.token(start..at, Class::String);
                    state = State::Value;
                } else {
                    sink.token(start..at - 1, Class::String);
                    state = State::LineStart;
                }
            }
            State::MultiString {
                double,
                escaped: true,
                ..
            } => {
                state = State::MultiString {
                    double,
                    escaped: false,
                    closing: 0,
                };
                at += 1;
            }
            State::MultiString {
                double,
                escaped: false,
                closing,
            } => {
                let q = if double { b'"' } else { b'\'' };
                if b == q {
                    at += 1;
                    if closing == 2 {
                        sink.token(start..at, Class::String);
                        state = State::Value;
                    } else {
                        state = State::MultiString {
                            double,
                            escaped: false,
                            closing: closing + 1,
                        };
                    }
                } else if double && b == b'\\' {
                    at += 1;
                    state = State::MultiString {
                        double,
                        escaped: true,
                        closing: 0,
                    };
                } else {
                    let Some(len) = find(&bytes[at..], |c| c == q || (double && c == b'\\')) else {
                        break;
                    };
                    at += len;
                    state = State::MultiString {
                        double,
                        escaped: false,
                        closing: 0,
                    };
                }
            }
            State::Number => {
                let part = |c: &u8| {
                    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b'+' | b':')
                };
                let Some(len) = bytes[at..].iter().position(|c| !part(c)) else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Number);
                state = State::Value;
            }
            State::Word(prefix) => {
                let len = word_len(&bytes[at..]);
                let prefix = prefix.then(WORDS, &bytes[at..at + len]);
                at += len;
                if at == bytes.len() {
                    state = State::Word(prefix);
                } else {
                    if let Some((_, class)) = prefix.entry(WORDS) {
                        sink.token(start..at, *class);
                    }
                    state = State::Value;
                }
            }
        }
    }
    let rest = start..bytes.len();
    match state {
        State::LineStart | State::Value => {}
        State::Heading => sink.token(rest, Class::Heading),
        State::Comment => sink.token(rest, Class::Comment),
        State::QuoteOpen { .. } | State::String { .. } | State::MultiString { .. } => {
            sink.token(rest, Class::String);
        }
        State::Number => sink.token(rest, Class::Number),
        State::Word(prefix) => {
            if let Some((_, class)) = prefix.entry(WORDS) {
                sink.token(rest, *class);
            }
        }
    }
    state
}

fn is_bare_key(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

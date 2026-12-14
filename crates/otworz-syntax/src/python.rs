//! Python 3. Known limits: an f-string is one string token, also where it contains
//! expressions, and the words that are keywords only in some places (`match`, `case`,
//! `type`) are not marked.

use crate::words::{Prefix, Words, is_word, word_len};
use crate::{Class, Sink, find};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// `defines`: the next word is the name of a function or class.
    Between {
        defines: bool,
    },
    Word {
        prefix: Prefix,
        defines: bool,
    },
    /// `last` is the previous byte, for `1e-5`.
    Number {
        hex: bool,
        last: u8,
    },
    Comment,
    /// One or two quotes, which may become the three of a long string.
    Opening {
        quote: u8,
        count: u8,
    },
    /// A long string may have seen `quotes` of the three quotes that end it.
    String {
        quote: u8,
        long: bool,
        escaped: bool,
        quotes: u8,
    },
}

impl State {
    pub const START: Self = Self::Between { defines: false };
}

fn opens_string(word: &[u8]) -> bool {
    word.len() <= 2 && WORDS.find(word).is_some_and(|(_, c)| *c == Class::String)
}

fn class_of(entry: Option<&(&'static str, Class)>, defines: bool) -> Option<Class> {
    match entry {
        Some((_, class)) if !defines || *class != Class::Builtin => {
            // String prefixes are in the list only to recognize them when cut.
            (*class != Class::String).then_some(*class)
        }
        _ => defines.then_some(Class::Definition),
    }
}

pub fn run<S: Sink>(mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between { defines } => {
                start = at;
                match b {
                    b' ' | b'\t' => {}
                    b'"' | b'\'' => state = State::Opening { quote: b, count: 1 },
                    b'#' => state = State::Comment,
                    b'0'..=b'9' => {
                        state = State::Number {
                            hex: false,
                            last: b,
                        }
                    }
                    _ if is_word(b) => {
                        let len = word_len(&bytes[at..]);
                        let word = &bytes[at..at + len];
                        at += len;
                        if at == bytes.len() {
                            let prefix = Prefix::EMPTY.then(WORDS, word);
                            state = State::Word { prefix, defines };
                        } else if matches!(bytes[at], b'"' | b'\'') && opens_string(word) {
                            state = State::Opening {
                                quote: bytes[at],
                                count: 1,
                            };
                            at += 1;
                        } else {
                            if S::WANTS_TOKENS
                                && let Some(class) = class_of(WORDS.find(word), defines)
                            {
                                sink.token(start..at, class);
                            }
                            let defines = matches!(word, b"def" | b"class");
                            state = State::Between { defines };
                        }
                        continue;
                    }
                    _ => {
                        if b.is_ascii_punctuation() {
                            sink.token(at..at + 1, Class::Punctuation);
                        }
                        state = State::START;
                    }
                }
                at += 1;
            }
            State::Word { prefix, defines } => {
                // It started before `bytes`.
                let len = word_len(&bytes[at..]);
                let prefix = prefix.then(WORDS, &bytes[at..at + len]);
                at += len;
                if at == bytes.len() {
                    state = State::Word { prefix, defines };
                    break;
                }
                let entry = prefix.entry(WORDS);
                let is_prefix = entry.is_some_and(|(_, class)| *class == Class::String);
                if is_prefix && matches!(bytes[at], b'"' | b'\'') {
                    state = State::Opening {
                        quote: bytes[at],
                        count: 1,
                    };
                    at += 1;
                } else {
                    if let Some(class) = class_of(entry, defines) {
                        sink.token(start..at, class);
                    }
                    let defines = entry.is_some_and(|(word, _)| matches!(*word, "def" | "class"));
                    state = State::Between { defines };
                }
            }
            State::Number { hex, last } => {
                let sign = matches!(b, b'+' | b'-') && matches!(last, b'e' | b'E') && !hex;
                if is_word(b) || b == b'.' || sign {
                    let hex = hex || (last == b'0' && matches!(b, b'x' | b'X'));
                    state = State::Number { hex, last: b };
                    at += 1;
                } else {
                    sink.token(start..at, Class::Number);
                    state = State::START;
                }
            }
            State::Comment => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Comment);
                state = State::START;
            }
            State::Opening { quote, count: 1 } if b == quote => {
                state = State::Opening { quote, count: 2 };
                at += 1;
            }
            State::Opening { quote, count } => {
                if count == 2 && b != quote {
                    sink.token(start..at, Class::String); // it was the empty string
                    state = State::START;
                    continue;
                }
                state = State::String {
                    quote,
                    long: count == 2,
                    escaped: false,
                    quotes: 0,
                };
                at += usize::from(count == 2);
            }
            State::String {
                quote,
                long,
                escaped,
                quotes,
            } => {
                let inside = State::String {
                    quote,
                    long,
                    escaped: false,
                    quotes: 0,
                };
                if escaped {
                    // The newline of a CRLF is escaped as well.
                    if b != b'\r' {
                        state = inside;
                    }
                    at += 1;
                } else if b == quote {
                    at += 1;
                    if long && quotes < 2 {
                        state = State::String {
                            quote,
                            long,
                            escaped,
                            quotes: quotes + 1,
                        };
                    } else {
                        sink.token(start..at, Class::String);
                        state = State::START;
                    }
                } else if b == b'\\' {
                    at += 1;
                    state = State::String {
                        quote,
                        long,
                        escaped: true,
                        quotes: 0,
                    };
                } else if b == b'\n' && !long {
                    sink.token(start..at, Class::String); // it has no end
                    state = State::START;
                } else {
                    state = inside;
                    let special = |b| b == quote || b == b'\\' || b == b'\n';
                    at += 1;
                    at += find(&bytes[at..], special).unwrap_or(bytes.len() - at);
                }
            }
        }
    }
    let rest = start..bytes.len();
    match state {
        State::Between { .. } => {}
        State::Word { prefix, defines } => {
            if let Some(class) = class_of(prefix.entry(WORDS), defines) {
                sink.token(rest, class);
            }
        }
        State::Number { .. } => sink.token(rest, Class::Number),
        State::Comment => sink.token(rest, Class::Comment),
        State::Opening { .. } | State::String { .. } => sink.token(rest, Class::String),
    }
    state
}

/// Sorted. `String` marks the prefixes of string literals.
pub const WORDS: &Words = &Words::new(&[
    ("ArithmeticError", Class::Builtin),
    ("AssertionError", Class::Builtin),
    ("AttributeError", Class::Builtin),
    ("B", Class::String),
    ("BR", Class::String),
    ("BaseException", Class::Builtin),
    ("Br", Class::String),
    ("DeprecationWarning", Class::Builtin),
    ("EOFError", Class::Builtin),
    ("Ellipsis", Class::Constant),
    ("Exception", Class::Builtin),
    ("F", Class::String),
    ("FR", Class::String),
    ("False", Class::Constant),
    ("FileExistsError", Class::Builtin),
    ("FileNotFoundError", Class::Builtin),
    ("Fr", Class::String),
    ("ImportError", Class::Builtin),
    ("IndexError", Class::Builtin),
    ("IsADirectoryError", Class::Builtin),
    ("KeyError", Class::Builtin),
    ("KeyboardInterrupt", Class::Builtin),
    ("LookupError", Class::Builtin),
    ("MemoryError", Class::Builtin),
    ("ModuleNotFoundError", Class::Builtin),
    ("NameError", Class::Builtin),
    ("None", Class::Constant),
    ("NotImplemented", Class::Constant),
    ("NotImplementedError", Class::Builtin),
    ("OSError", Class::Builtin),
    ("OverflowError", Class::Builtin),
    ("PermissionError", Class::Builtin),
    ("R", Class::String),
    ("RB", Class::String),
    ("RF", Class::String),
    ("RT", Class::String),
    ("Rb", Class::String),
    ("RecursionError", Class::Builtin),
    ("Rf", Class::String),
    ("Rt", Class::String),
    ("RuntimeError", Class::Builtin),
    ("RuntimeWarning", Class::Builtin),
    ("StopAsyncIteration", Class::Builtin),
    ("StopIteration", Class::Builtin),
    ("SyntaxError", Class::Builtin),
    ("SystemExit", Class::Builtin),
    ("T", Class::String),
    ("TR", Class::String),
    ("TimeoutError", Class::Builtin),
    ("Tr", Class::String),
    ("True", Class::Constant),
    ("TypeError", Class::Builtin),
    ("U", Class::String),
    ("UnicodeDecodeError", Class::Builtin),
    ("UnicodeEncodeError", Class::Builtin),
    ("UnicodeError", Class::Builtin),
    ("UserWarning", Class::Builtin),
    ("ValueError", Class::Builtin),
    ("Warning", Class::Builtin),
    ("ZeroDivisionError", Class::Builtin),
    ("__debug__", Class::Constant),
    ("__import__", Class::Builtin),
    ("abs", Class::Builtin),
    ("aiter", Class::Builtin),
    ("all", Class::Builtin),
    ("and", Class::Keyword),
    ("anext", Class::Builtin),
    ("any", Class::Builtin),
    ("as", Class::Keyword),
    ("ascii", Class::Builtin),
    ("assert", Class::Keyword),
    ("async", Class::Keyword),
    ("await", Class::Keyword),
    ("b", Class::String),
    ("bR", Class::String),
    ("bin", Class::Builtin),
    ("bool", Class::Builtin),
    ("br", Class::String),
    ("break", Class::Keyword),
    ("breakpoint", Class::Builtin),
    ("bytearray", Class::Builtin),
    ("bytes", Class::Builtin),
    ("callable", Class::Builtin),
    ("chr", Class::Builtin),
    ("class", Class::Keyword),
    ("classmethod", Class::Builtin),
    ("cls", Class::Builtin),
    ("compile", Class::Builtin),
    ("complex", Class::Builtin),
    ("continue", Class::Keyword),
    ("def", Class::Keyword),
    ("del", Class::Keyword),
    ("delattr", Class::Builtin),
    ("dict", Class::Builtin),
    ("dir", Class::Builtin),
    ("divmod", Class::Builtin),
    ("elif", Class::Keyword),
    ("else", Class::Keyword),
    ("enumerate", Class::Builtin),
    ("eval", Class::Builtin),
    ("except", Class::Keyword),
    ("exec", Class::Builtin),
    ("f", Class::String),
    ("fR", Class::String),
    ("filter", Class::Builtin),
    ("finally", Class::Keyword),
    ("float", Class::Builtin),
    ("for", Class::Keyword),
    ("format", Class::Builtin),
    ("fr", Class::String),
    ("from", Class::Keyword),
    ("frozenset", Class::Builtin),
    ("getattr", Class::Builtin),
    ("global", Class::Keyword),
    ("globals", Class::Builtin),
    ("hasattr", Class::Builtin),
    ("hash", Class::Builtin),
    ("help", Class::Builtin),
    ("hex", Class::Builtin),
    ("id", Class::Builtin),
    ("if", Class::Keyword),
    ("import", Class::Keyword),
    ("in", Class::Keyword),
    ("input", Class::Builtin),
    ("int", Class::Builtin),
    ("is", Class::Keyword),
    ("isinstance", Class::Builtin),
    ("issubclass", Class::Builtin),
    ("iter", Class::Builtin),
    ("lambda", Class::Keyword),
    ("len", Class::Builtin),
    ("list", Class::Builtin),
    ("locals", Class::Builtin),
    ("map", Class::Builtin),
    ("max", Class::Builtin),
    ("memoryview", Class::Builtin),
    ("min", Class::Builtin),
    ("next", Class::Builtin),
    ("nonlocal", Class::Keyword),
    ("not", Class::Keyword),
    ("object", Class::Builtin),
    ("oct", Class::Builtin),
    ("open", Class::Builtin),
    ("or", Class::Keyword),
    ("ord", Class::Builtin),
    ("pass", Class::Keyword),
    ("pow", Class::Builtin),
    ("print", Class::Builtin),
    ("property", Class::Builtin),
    ("r", Class::String),
    ("rB", Class::String),
    ("rF", Class::String),
    ("rT", Class::String),
    ("raise", Class::Keyword),
    ("range", Class::Builtin),
    ("rb", Class::String),
    ("repr", Class::Builtin),
    ("return", Class::Keyword),
    ("reversed", Class::Builtin),
    ("rf", Class::String),
    ("round", Class::Builtin),
    ("rt", Class::String),
    ("self", Class::Builtin),
    ("set", Class::Builtin),
    ("setattr", Class::Builtin),
    ("slice", Class::Builtin),
    ("sorted", Class::Builtin),
    ("staticmethod", Class::Builtin),
    ("str", Class::Builtin),
    ("sum", Class::Builtin),
    ("super", Class::Builtin),
    ("t", Class::String),
    ("tR", Class::String),
    ("tr", Class::String),
    ("try", Class::Keyword),
    ("tuple", Class::Builtin),
    ("type", Class::Builtin),
    ("u", Class::String),
    ("vars", Class::Builtin),
    ("while", Class::Keyword),
    ("with", Class::Keyword),
    ("yield", Class::Keyword),
    ("zip", Class::Builtin),
]);

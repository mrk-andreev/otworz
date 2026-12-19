//! roff, as in man pages written with the `man` or `mdoc` macros (ADR-0021).
//!
//! Known limits: the font follows `\f` escapes and the macros of one line (`.B`, `.I`),
//! not `.ft` requests or macros such as `.BI` that alternate fonts; `\fP` returns to the
//! regular font rather than the previous one; new macros (`.de`) are not followed.

use crate::{Class, Sink, find};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Font {
    Regular,
    Bold,
    Italic,
}

/// What an escape after `\` is so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escape {
    /// Right after the backslash.
    Start,
    /// After `\f`, `\f(` or `\f[`, or after the first byte of the name in brackets.
    Font(Name),
    /// A name of one byte, `(xx` or `[name]`, after `\*` or `\n`.
    String,
    /// A name of two bytes, after `\(` or `\*(`: the bytes still to come.
    Two(u8),
    /// A name in brackets.
    Brackets,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Name {
    Start,
    /// The first of two bytes, or the second.
    Two {
        first: bool,
    },
    Brackets {
        first: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Line(Font),
    /// After `.` or `'` at the start of a line: the name of a request or macro, of which
    /// the first two bytes are kept.
    Request {
        font: Font,
        name: [u8; 2],
        len: u8,
    },
    /// Text, or the arguments of a request, which have a class of their own.
    Text {
        font: Font,
        arguments: Option<Class>,
    },
    Escape {
        font: Font,
        arguments: Option<Class>,
        escape: Escape,
    },
    Comment(Font),
}

impl State {
    pub const START: Self = Self::Line(Font::Regular);
}

/// The class of the arguments of a macro.
fn arguments(name: [u8; 2], len: u8) -> Option<Class> {
    if len > 2 {
        return None;
    }
    match &name {
        b"SH" | b"SS" | b"Sh" | b"Ss" => Some(Class::Heading),
        b"B\0" | b"Sy" | b"Nm" | b"Fl" | b"Cm" | b"Ic" => Some(Class::Strong),
        b"I\0" | b"Ar" | b"Em" | b"Va" | b"Pa" => Some(Class::Emphasis),
        b"TH" | b"Dt" | b"Dd" | b"Os" => Some(Class::Definition),
        _ => None,
    }
}

fn font_of(b: u8) -> Font {
    match b {
        b'B' | b'3' => Font::Bold,
        b'I' | b'2' => Font::Italic,
        _ => Font::Regular,
    }
}

fn text_class(font: Font, arguments: Option<Class>) -> Option<Class> {
    arguments.or(match font {
        Font::Regular => None,
        Font::Bold => Some(Class::Strong),
        Font::Italic => Some(Class::Emphasis),
    })
}

/// Whether a file with a number as its extension is a man page, and not, for example, a
/// rotated log.
pub fn is_man_page(head: &[u8]) -> bool {
    let starts: [&[u8]; 7] = [
        b".TH ", b".Dd", b".Dt", b".\\\"", b"'\\\"", b".so ", b".de ",
    ];
    starts.iter().any(|start| head.starts_with(start))
}

#[allow(clippy::too_many_lines)] // one arm for each state
pub fn run<S: Sink>(mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Line(font) => {
                start = at;
                match b {
                    b'.' | b'\'' => {
                        state = State::Request {
                            font,
                            name: [0; 2],
                            len: 0,
                        };
                        at += 1;
                    }
                    b'\n' => at += 1,
                    _ => {
                        state = State::Text {
                            font,
                            arguments: None,
                        }
                    }
                }
            }
            State::Request { font, name, len } => match b {
                // `.\"` is a comment.
                b'\\' if len == 0 => {
                    state = State::Escape {
                        font,
                        arguments: None,
                        escape: Escape::Start,
                    };
                    at += 1;
                }
                b' ' | b'\t' if len == 0 => at += 1,
                b' ' | b'\t' | b'\r' | b'\n' => {
                    sink.token(start..at, Class::Keyword);
                    state = State::Text {
                        font,
                        arguments: arguments(name, len),
                    };
                }
                _ => {
                    let mut name = name;
                    if let Some(byte) = name.get_mut(usize::from(len)) {
                        *byte = b;
                    }
                    let len = len.saturating_add(1);
                    state = State::Request { font, name, len };
                    at += 1;
                }
            },
            State::Text { font, arguments } => {
                start = at;
                let len = find(&bytes[at..], |b| b == b'\\' || b == b'\n');
                at += len.unwrap_or(bytes.len() - at);
                if let Some(class) = text_class(font, arguments) {
                    sink.token(start..at, class);
                }
                let Some(&b) = bytes.get(at) else {
                    break;
                };
                start = at;
                at += 1;
                state = if b == b'\n' {
                    State::Line(font)
                } else {
                    State::Escape {
                        font,
                        arguments,
                        escape: Escape::Start,
                    }
                };
            }
            State::Escape {
                font,
                arguments,
                escape,
            } => {
                at += 1;
                let escaped = |escape| State::Escape {
                    font,
                    arguments,
                    escape,
                };
                let text = |font| State::Text { font, arguments };
                state = match (escape, b) {
                    (Escape::Start, b'"' | b'#') => State::Comment(font),
                    (Escape::Start, b'f') => escaped(Escape::Font(Name::Start)),
                    (Escape::Start, b'(') => escaped(Escape::Two(2)),
                    (Escape::Start, b'[') => escaped(Escape::Brackets),
                    (Escape::Start, b'*' | b'n' | b'g' | b'$') => escaped(Escape::String),
                    // The line goes on.
                    (Escape::Start, b'\n') => {
                        sink.token(start..at - 1, Class::Constant);
                        text(font)
                    }
                    // A name does not go on over lines.
                    (_, b'\n') => {
                        at -= 1;
                        text(font)
                    }
                    (Escape::Font(Name::Start), b'(') => {
                        escaped(Escape::Font(Name::Two { first: true }))
                    }
                    (Escape::Font(Name::Start), b'[') => {
                        escaped(Escape::Font(Name::Brackets { first: true }))
                    }
                    (Escape::Font(Name::Start), _) => {
                        sink.token(start..at, Class::Punctuation);
                        text(font_of(b))
                    }
                    (Escape::Font(Name::Two { first: true }), _) => State::Escape {
                        font: font_of(b),
                        arguments,
                        escape: Escape::Font(Name::Two { first: false }),
                    },
                    (Escape::Font(Name::Brackets { first: true }), b']') => {
                        sink.token(start..at, Class::Punctuation);
                        text(Font::Regular)
                    }
                    (Escape::Font(Name::Brackets { first: true }), _) => State::Escape {
                        font: font_of(b),
                        arguments,
                        escape: Escape::Font(Name::Brackets { first: false }),
                    },
                    (Escape::Font(Name::Brackets { first: false }), b']')
                    | (Escape::Font(Name::Two { first: false }), _) => {
                        sink.token(start..at, Class::Punctuation);
                        text(font)
                    }
                    (Escape::Font(Name::Brackets { first: false }), _) => state,
                    (Escape::String, b'(') => escaped(Escape::Two(2)),
                    (Escape::String, b'[') => escaped(Escape::Brackets),
                    (Escape::Two(2), _) => escaped(Escape::Two(1)),
                    (Escape::Brackets, b) if b != b']' => state,
                    // `\-`, `\e`, `\&`, the end of a name, and the like.
                    _ => {
                        sink.token(start..at, Class::Constant);
                        text(font)
                    }
                };
            }
            State::Comment(font) => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Comment);
                at += 1;
                state = State::Line(font);
            }
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::Request { .. } => Some(Class::Keyword),
        State::Escape {
            escape: Escape::Font(_),
            ..
        } => Some(Class::Punctuation),
        State::Escape { .. } => Some(Class::Constant),
        State::Comment(_) => Some(Class::Comment),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

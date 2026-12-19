//! YAML (ADR-0021).
//!
//! Known limits: a key that goes on over several lines, and keys of `? ` entries, are
//! values; a block scalar (`|` or `>`) that is empty takes the next line, if indented,
//! for its text; the values `yes`, `no`, `on` and `off` count as constants, as in YAML 1.1.

use crate::words::{Prefix, Words};
use crate::{Class, Sink, find};

/// A block scalar: whether the lines that follow are its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    None,
    /// Its first line sets the indentation.
    Pending,
    /// Lines indented at least this much.
    Indent(u8),
}

/// What the byte before was, in a plain scalar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Last {
    Other,
    Space,
    Colon,
}

/// Whether a plain scalar is a number: not, maybe (after a sign or a dot), or yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Number {
    No,
    Maybe,
    Yes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// At the start of a line, after `indent` spaces. `flow`: open `{` and `[`.
    Line { indent: u8, block: Block, flow: u8 },
    /// A line of the text of a block scalar.
    BlockText(Block),
    /// Where a value can start. `key`: a scalar here is a key if a colon follows.
    Node { key: bool, flow: u8 },
    /// Dashes where a value can start: an entry of a list, `---`, or a scalar.
    Dashes { count: u8, flow: u8 },
    Plain {
        prefix: Prefix,
        number: Number,
        last: Last,
        key: bool,
        flow: u8,
    },
    Quoted {
        quote: u8,
        escaped: bool,
        key: bool,
        flow: u8,
    },
    /// After the closing quote: a key if a colon follows.
    Unquoted { quote: u8, key: bool, flow: u8 },
    /// An anchor, an alias or a tag.
    Property { class: Class, key: bool, flow: u8 },
    /// After `|` or `>`.
    BlockHeader,
    /// `header`: after `|` or `>`, so the text of the block follows.
    Comment { flow: u8, header: bool },
}

impl State {
    pub const START: Self = Self::Line {
        indent: 0,
        block: Block::None,
        flow: 0,
    };
}

pub static WORDS: &Words = &Words::new(&[
    ("FALSE", Class::Constant),
    ("False", Class::Constant),
    ("NO", Class::Constant),
    ("NULL", Class::Constant),
    ("No", Class::Constant),
    ("Null", Class::Constant),
    ("OFF", Class::Constant),
    ("ON", Class::Constant),
    ("Off", Class::Constant),
    ("On", Class::Constant),
    ("TRUE", Class::Constant),
    ("True", Class::Constant),
    ("YES", Class::Constant),
    ("Yes", Class::Constant),
    ("false", Class::Constant),
    ("no", Class::Constant),
    ("null", Class::Constant),
    ("off", Class::Constant),
    ("on", Class::Constant),
    ("true", Class::Constant),
    ("yes", Class::Constant),
    ("~", Class::Constant),
]);

fn line(flow: u8) -> State {
    State::Line {
        indent: 0,
        block: Block::None,
        flow,
    }
}

fn number_start(b: u8) -> Number {
    match b {
        b'0'..=b'9' => Number::Yes,
        b'+' | b'-' | b'.' => Number::Maybe,
        _ => Number::No,
    }
}

fn number_after(number: Number, b: u8) -> Number {
    match number {
        Number::Maybe if b.is_ascii_digit() => Number::Yes,
        Number::Maybe if b == b'.' => Number::Maybe,
        Number::Yes if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-') => {
            Number::Yes
        }
        _ => Number::No,
    }
}

fn comment(flow: u8) -> State {
    State::Comment {
        flow,
        header: false,
    }
}

fn plain_class(prefix: Prefix, number: Number) -> Class {
    if prefix.entry(WORDS).is_some() {
        Class::Constant
    } else if number == Number::Yes {
        Class::Number
    } else {
        Class::String
    }
}

/// Ends a scalar in `[...]` or `{...}`.
fn ends_in_flow(b: u8, flow: u8) -> bool {
    flow > 0 && matches!(b, b',' | b']' | b'}')
}

#[allow(clippy::too_many_lines)] // one arm for each state
pub fn run<S: Sink>(mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Line {
                indent,
                block,
                flow,
            } => {
                start = at;
                match (b, block) {
                    (b' ' | b'\t', _) => {
                        state = State::Line {
                            indent: indent.saturating_add(1),
                            block,
                            flow,
                        };
                        at += 1;
                    }
                    (b'\r', _) => at += 1,
                    (b'\n', _) => {
                        state = State::Line {
                            indent: 0,
                            block,
                            flow,
                        };
                        at += 1;
                    }
                    (_, Block::Indent(n)) if indent >= n => state = State::BlockText(block),
                    (_, Block::Pending) if indent > 0 => {
                        state = State::BlockText(Block::Indent(indent));
                    }
                    // A directive, such as `%YAML 1.2`.
                    (b'%', _) if indent == 0 => state = comment(flow),
                    _ => state = State::Node { key: true, flow },
                }
            }
            State::BlockText(block) => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::String);
                at += 1;
                state = State::Line {
                    indent: 0,
                    block,
                    flow: 0,
                };
            }
            State::Node { key, flow } => {
                start = at;
                at += 1;
                state = match b {
                    b' ' | b'\t' | b'\r' => state,
                    b'\n' => line(flow),
                    b'#' => comment(flow),
                    b'-' => State::Dashes { count: 1, flow },
                    b'"' | b'\'' => State::Quoted {
                        quote: b,
                        escaped: false,
                        key,
                        flow,
                    },
                    b'&' | b'*' | b'!' => State::Property {
                        class: match b {
                            b'&' => Class::Definition,
                            b'*' => Class::Builtin,
                            _ => Class::Keyword,
                        },
                        key,
                        flow,
                    },
                    b'|' | b'>' if flow == 0 => State::BlockHeader,
                    b'{' | b'[' => {
                        sink.token(start..at, Class::Punctuation);
                        let flow = flow.saturating_add(1);
                        State::Node { key: true, flow }
                    }
                    b'}' | b']' | b',' if flow > 0 => {
                        sink.token(start..at, Class::Punctuation);
                        let flow = if b == b',' { flow } else { flow - 1 };
                        State::Node { key: true, flow }
                    }
                    _ => State::Plain {
                        prefix: Prefix::EMPTY.step(WORDS, b),
                        number: number_start(b),
                        last: if b == b':' { Last::Colon } else { Last::Other },
                        key,
                        flow,
                    },
                };
            }
            State::Dashes { count, flow } => match b {
                b'-' => {
                    let count = count.saturating_add(1);
                    state = State::Dashes { count, flow };
                    at += 1;
                }
                b' ' | b'\t' | b'\r' | b'\n' if count == 1 || count == 3 => {
                    sink.token(start..at, Class::Punctuation);
                    state = State::Node { key: true, flow };
                }
                _ => {
                    state = State::Plain {
                        prefix: Prefix::UNKNOWN,
                        number: if count == 1 {
                            Number::Maybe
                        } else {
                            Number::No
                        },
                        last: Last::Other,
                        key: true,
                        flow,
                    };
                }
            },
            State::Plain {
                prefix,
                number,
                last,
                key,
                flow,
            } => {
                let separates = matches!(b, b' ' | b'\t' | b'\r' | b'\n') || ends_in_flow(b, flow);
                if last == Last::Colon && separates && key {
                    // The colon can be before `bytes`.
                    let colon = at.saturating_sub(1);
                    sink.token(start..colon, Class::Key);
                    sink.token(colon..at, Class::Punctuation);
                    state = State::Node { key: false, flow };
                    continue;
                }
                let comment = b == b'#' && last == Last::Space;
                if b == b'\n' || comment || ends_in_flow(b, flow) {
                    sink.token(start..at, plain_class(prefix, number));
                    state = State::Node { key, flow };
                    continue;
                }
                at += 1;
                // Spaces at the end are not part of the value, but those inside are.
                let (prefix, number, last) = match b {
                    b' ' | b'\t' | b'\r' => (prefix, number, Last::Space),
                    _ if last == Last::Space => (Prefix::UNKNOWN, Number::No, Last::Other),
                    b':' => (Prefix::UNKNOWN, Number::No, Last::Colon),
                    _ => (prefix.step(WORDS, b), number_after(number, b), Last::Other),
                };
                state = State::Plain {
                    prefix,
                    number,
                    last,
                    key,
                    flow,
                };
            }
            State::Quoted {
                quote,
                escaped,
                key,
                flow,
            } => {
                if escaped {
                    at += 1;
                    state = State::Quoted {
                        quote,
                        escaped: false,
                        key,
                        flow,
                    };
                    continue;
                }
                let special = |b| b == quote || (quote == b'"' && b == b'\\');
                let Some(len) = find(&bytes[at..], special) else {
                    break;
                };
                at += len + 1;
                state = if bytes[at - 1] == quote {
                    State::Unquoted { quote, key, flow }
                } else {
                    State::Quoted {
                        quote,
                        escaped: true,
                        key,
                        flow,
                    }
                };
            }
            State::Unquoted { quote, key, flow } => match b {
                // `'it''s'`
                b'\'' if quote == b'\'' => {
                    state = State::Quoted {
                        quote,
                        escaped: false,
                        key,
                        flow,
                    };
                    at += 1;
                }
                b' ' | b'\t' => at += 1,
                b':' if key => {
                    sink.token(start..at, Class::Key);
                    sink.token(at..at + 1, Class::Punctuation);
                    state = State::Node { key: false, flow };
                    at += 1;
                }
                _ => {
                    sink.token(start..at, Class::String);
                    state = State::Node { key: false, flow };
                }
            },
            State::Property { class, key, flow } => {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') || ends_in_flow(b, flow) {
                    sink.token(start..at, class);
                    state = State::Node { key, flow };
                } else {
                    at += 1;
                }
            }
            State::BlockHeader => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n' || b == b'#') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Punctuation);
                if bytes[at] == b'#' {
                    start = at;
                    state = State::Comment {
                        flow: 0,
                        header: true,
                    };
                } else {
                    at += 1;
                    state = State::Line {
                        indent: 0,
                        block: Block::Pending,
                        flow: 0,
                    };
                }
            }
            State::Comment { flow, header } => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Comment);
                at += 1;
                state = State::Line {
                    indent: 0,
                    block: if header { Block::Pending } else { Block::None },
                    flow,
                };
            }
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::Plain {
            last: Last::Colon,
            key: true,
            ..
        } => {
            let colon = bytes.len().saturating_sub(1).max(start);
            sink.token(start..colon, Class::Key);
            sink.token(colon..bytes.len(), Class::Punctuation);
            None
        }
        State::Plain { prefix, number, .. } => Some(plain_class(prefix, number)),
        State::Unquoted { .. } => Some(Class::String),
        State::Dashes { count: 1 | 3, .. } => Some(Class::Punctuation),
        State::BlockText(_) => Some(Class::String),
        State::Quoted { .. } => Some(Class::String),
        State::Property { class, .. } => Some(class),
        State::BlockHeader => Some(Class::Punctuation),
        State::Comment { .. } => Some(Class::Comment),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

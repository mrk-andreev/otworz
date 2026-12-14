//! AsciiDoc, as Asciidoctor reads it (ADR-0021).
//!
//! Known limits: inline markup ends with its line (see `markup.rs`), and unconstrained
//! markup inside a word (`a**b**c`) has no colours; tables, URLs and inline macros such as
//! `link:` are text; a line that starts with a space is a literal paragraph also inside a
//! list, where Asciidoctor may read it otherwise.

use crate::markup::{self, Next, Opened, Opening, Span};
use crate::words::{Prefix, Words, is_word};
use crate::{Class, Sink, find};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Line,
    /// The same marker repeated at the start of a line.
    Run(Opening),
    /// A delimited block whose content has no markup, until a line of `len` markers.
    /// `run`: markers at the start of this line, `u8::MAX` once it has other bytes.
    Block {
        marker: u8,
        len: u8,
        run: u8,
    },
    /// The rest of the line.
    Rest(Option<Class>),
    /// `:name:` at the start of a line.
    Attribute,
    /// A word at the start of a line, which may be `NOTE:` or a macro such as `image::`.
    /// `colon`: one colon after it.
    LineWord {
        prefix: Prefix,
        colon: bool,
    },
    /// `[source,python]` on a line of its own. `closed`: the last byte so far is `]`.
    Attributes {
        closed: bool,
    },
    /// `word`: the byte before is a letter or digit.
    Text {
        word: bool,
    },
    Escape,
    Opening(Opening),
    Span(Span),
    /// `{name}`
    Reference,
    /// `<<id>>`: the angles seen at the start and at the end.
    Xref {
        open: u8,
        close: u8,
    },
}

impl State {
    pub const START: Self = Self::Line;
}

const TEXT: State = State::Text { word: false };

pub static WORDS: &Words = &Words::new(&[
    ("CAUTION", Class::Keyword),
    ("IMPORTANT", Class::Keyword),
    ("NOTE", Class::Keyword),
    ("TIP", Class::Keyword),
    ("WARNING", Class::Keyword),
]);

fn span_class(span: Span) -> Class {
    match span.marker {
        b'*' => Class::Strong,
        b'_' => Class::Emphasis,
        b'#' => Class::Definition,
        _ => Class::String,
    }
}

fn span_rules(span: Span) -> markup::Rules {
    if span.len >= 2 {
        markup::EMPHASIS
    } else {
        markup::CONSTRAINED
    }
}

/// What a line of only these markers is: the class of the line, and whether a block
/// without markup starts.
fn delimiter(marker: u8, count: u8) -> Option<(Class, bool)> {
    match (marker, count) {
        (b'-', 2) | (b'=' | b'*' | b'_', 4..) => Some((Class::Punctuation, false)),
        (b'-' | b'.' | b'+', 4..) | (b'`', 3..) => Some((Class::String, true)),
        (b'/', 4..) => Some((Class::Comment, true)),
        _ => None,
    }
}

fn block_class(marker: u8) -> Class {
    if marker == b'/' {
        Class::Comment
    } else {
        Class::String
    }
}

#[allow(clippy::too_many_lines)] // one arm for each state
pub fn run<S: Sink>(mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Line => {
                start = at;
                match b {
                    b'\r' | b'\n' => at += 1,
                    // A literal paragraph.
                    b' ' | b'\t' => state = State::Rest(Some(Class::String)),
                    b'=' | b'#' | b'-' | b'.' | b'/' | b'+' | b'_' | b'*' | b'`' => {
                        state = State::Run(Opening::new(b));
                        at += 1;
                    }
                    b':' => {
                        state = State::Attribute;
                        at += 1;
                    }
                    b'[' => {
                        state = State::Attributes { closed: false };
                        at += 1;
                    }
                    b'a'..=b'z' | b'A'..=b'Z' => {
                        state = State::LineWord {
                            prefix: Prefix::EMPTY,
                            colon: false,
                        };
                    }
                    _ => state = TEXT,
                }
            }
            State::Run(opening) => {
                let Opening { marker, count } = opening;
                match b {
                    _ if b == marker => {
                        let count = count.saturating_add(1);
                        state = State::Run(Opening { marker, count });
                        at += 1;
                    }
                    b'\r' => at += 1,
                    b'\n' => {
                        state = State::Line;
                        if let Some((class, block)) = delimiter(marker, count) {
                            sink.token(start..at, class);
                            if block {
                                state = State::Block {
                                    marker,
                                    len: count,
                                    run: 0,
                                };
                            }
                        }
                        at += 1;
                        start = at;
                    }
                    b' ' | b'\t' if matches!(marker, b'=' | b'#') && count <= 6 => {
                        state = State::Rest(Some(Class::Heading));
                    }
                    b' ' | b'\t'
                        if matches!(marker, b'*' | b'.') || (marker, count) == (b'-', 1) =>
                    {
                        sink.token(start..at, Class::Punctuation);
                        state = TEXT;
                    }
                    _ if marker == b'/' && count >= 2 => state = State::Rest(Some(Class::Comment)),
                    // The title of a block: `.Example`
                    _ if marker == b'.' && count == 1 && !matches!(b, b' ' | b'\t') => {
                        state = State::Rest(Some(Class::Definition));
                    }
                    _ if matches!(marker, b'*' | b'_' | b'`' | b'#' | b'+') => {
                        state = State::Opening(opening);
                    }
                    _ => state = TEXT,
                }
            }
            State::Block { marker, len, run } => {
                let block = |run| State::Block { marker, len, run };
                if run == u8::MAX {
                    let Some(end) = find(&bytes[at..], |b| b == b'\n') else {
                        break;
                    };
                    at += end;
                    state = block(0);
                    continue;
                }
                at += 1;
                state = match b {
                    b'\n' => {
                        sink.token(start..at, block_class(marker));
                        start = at;
                        if run == len { State::Line } else { block(0) }
                    }
                    b'\r' => state,
                    _ if b == marker => block(run.saturating_add(1).min(u8::MAX - 1)),
                    _ => block(u8::MAX),
                };
            }
            State::Rest(class) => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                if let Some(class) = class {
                    sink.token(start..at, class);
                }
                at += 1;
                state = State::Line;
            }
            State::Attribute => match b {
                b':' => {
                    at += 1;
                    sink.token(start..at, Class::Key);
                    state = TEXT;
                }
                b' ' | b'\t' | b'\r' | b'\n' => state = TEXT,
                _ => at += 1,
            },
            State::LineWord { prefix, colon } => match b {
                b':' if colon => {
                    at += 1;
                    sink.token(start..at, Class::Keyword);
                    state = TEXT;
                }
                b':' => {
                    state = State::LineWord {
                        prefix,
                        colon: true,
                    };
                    at += 1;
                }
                b' ' | b'\t' if colon && prefix.entry(WORDS).is_some() => {
                    sink.token(start..at, Class::Keyword);
                    state = TEXT;
                }
                _ if !colon && (is_word(b) || b == b'-') => {
                    let prefix = prefix.step(WORDS, b);
                    state = State::LineWord { prefix, colon };
                    at += 1;
                }
                _ => state = State::Text { word: !colon },
            },
            State::Attributes { closed } => {
                if b == b'\n' {
                    if closed {
                        sink.token(start..at, Class::Keyword);
                    }
                    state = State::Line;
                } else {
                    let closed = match b {
                        b']' => true,
                        b' ' | b'\t' | b'\r' => closed,
                        _ => false,
                    };
                    state = State::Attributes { closed };
                }
                at += 1;
            }
            State::Text { word } => {
                let special = |b| {
                    matches!(
                        b,
                        b'\n' | b'*' | b'_' | b'`' | b'#' | b'+' | b'{' | b'<' | b'\\' | b'|'
                    )
                };
                let Some(len) = find(&bytes[at..], special) else {
                    let word = bytes.last().map_or(word, |b| is_word(*b));
                    state = State::Text { word };
                    break;
                };
                let word = if len > 0 {
                    is_word(bytes[at + len - 1])
                } else {
                    word
                };
                at += len;
                start = at;
                let b = bytes[at];
                at += 1;
                state = match b {
                    b'\n' => State::Line,
                    b'\\' => State::Escape,
                    b'|' => {
                        sink.token(start..at, Class::Punctuation);
                        TEXT
                    }
                    b'{' => State::Reference,
                    b'<' => State::Xref { open: 1, close: 0 },
                    _ if word => State::Text { word: b == b'_' },
                    _ => State::Opening(Opening::new(b)),
                };
            }
            State::Escape => {
                if b == b'\n' {
                    state = TEXT;
                } else {
                    state = State::Text { word: true };
                    at += 1;
                }
            }
            State::Opening(opening) => match opening.step(b, false) {
                Opened::More(more) => {
                    state = State::Opening(more);
                    at += 1;
                }
                Opened::Span(span) => state = State::Span(span),
                Opened::Text => state = TEXT,
            },
            State::Span(span) => match span.step(b, span_rules(span)) {
                Next::Inside(span) => {
                    state = State::Span(span);
                    at += 1;
                }
                Next::Ended => {
                    sink.token(start..at, span_class(span));
                    state = TEXT;
                }
                Next::Unended => state = TEXT,
            },
            State::Reference => match b {
                b'}' => {
                    at += 1;
                    sink.token(start..at, Class::Constant);
                    state = TEXT;
                }
                _ if is_word(b) || b == b'-' => at += 1,
                _ => state = TEXT,
            },
            State::Xref { open, close } => match b {
                b'<' if open == 1 => {
                    state = State::Xref { open: 2, close };
                    at += 1;
                }
                b'\n' => state = TEXT,
                _ if open == 1 => state = TEXT,
                b'>' if close == 1 => {
                    at += 1;
                    sink.token(start..at, Class::Link);
                    state = TEXT;
                }
                _ => {
                    let close = u8::from(b == b'>');
                    state = State::Xref { open, close };
                    at += 1;
                }
            },
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::Block { marker, .. } => Some(block_class(marker)),
        State::Rest(class) => class,
        State::Span(span) if span.may_end() => Some(span_class(span)),
        State::Attributes { closed: true } => Some(Class::Keyword),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

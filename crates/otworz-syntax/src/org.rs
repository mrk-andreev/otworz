//! Org, the format of Emacs' Org mode (ADR-0021).
//!
//! Known limits: inline markup ends with its line (see `markup.rs`), and its start is
//! recognized after any byte that is not a letter or digit, where Org allows only some;
//! `TODO` keywords, tags and priorities of headlines are part of the headline; blocks do
//! not nest.

use crate::markup::{self, Next, Opened, Opening, Span};
use crate::words::{Prefix, Words, is_word};
use crate::{Class, Sink, find};

/// What a block contains: markup, code or a comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    None,
    Code,
    Comment,
}

/// Keywords in lower case, and what follows them: a block of code or comment, or a title.
pub static WORDS: &Words = &Words::new(&[
    ("begin_comment", Class::Comment),
    ("begin_example", Class::String),
    ("begin_export", Class::String),
    ("begin_src", Class::String),
    ("title", Class::Heading),
]);

const END: &[u8] = b"#+end_";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// At the start of a line. `indent`: after spaces.
    Line {
        block: Block,
        indent: bool,
    },
    /// A line inside a block: how much of `#+end_` has come, or `u8::MAX`.
    BlockLine {
        block: Block,
        matched: u8,
    },
    /// `*` at the start of a line: a headline, or bold text.
    Stars(u8),
    /// `#` at the start of a line.
    Hash,
    /// `#+name`, in lower case.
    Keyword(Prefix),
    /// The rest of the line, and the block that the next line is in.
    Rest {
        class: Option<Class>,
        block: Block,
    },
    /// `:` at the start of a line: a drawer, a property, or fixed-width text.
    Colon,
    Property,
    /// `-` or `+` at the start of a line.
    Markers(Opening),
    Ordered {
        digits: u8,
        dot: bool,
    },
    /// `word`: the byte before is a letter or digit.
    Text {
        word: bool,
    },
    Opening(Opening),
    Span(Span),
    /// After `[`.
    Bracket,
    /// `[ ]` of a checkbox.
    Check,
    /// `[[target][text]]`, with the `]` at the end so far.
    Link {
        brackets: u8,
    },
    /// After `<`.
    Angle,
    Timestamp,
}

impl State {
    pub const START: Self = Self::Line {
        block: Block::None,
        indent: false,
    };
}

const TEXT: State = State::Text { word: false };

fn line(block: Block) -> State {
    State::Line {
        block,
        indent: false,
    }
}

fn span_class(span: Span) -> Class {
    match span.marker {
        b'*' => Class::Strong,
        b'/' | b'_' => Class::Emphasis,
        b'+' => Class::Comment,
        _ => Class::String,
    }
}

fn block_class(block: Block) -> Class {
    if block == Block::Comment {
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
            State::Line { block, indent } => {
                start = at;
                if block != Block::None {
                    state = State::BlockLine { block, matched: 0 };
                    continue;
                }
                at += 1;
                state = match b {
                    b' ' | b'\t' => State::Line {
                        block,
                        indent: true,
                    },
                    b'\r' | b'\n' => line(block),
                    b'*' if !indent => State::Stars(1),
                    b'#' => State::Hash,
                    b':' => State::Colon,
                    b'-' | b'+' => State::Markers(Opening::new(b)),
                    b'0'..=b'9' => State::Ordered {
                        digits: 1,
                        dot: false,
                    },
                    _ => {
                        at -= 1;
                        TEXT
                    }
                };
            }
            State::BlockLine { block, matched } => {
                if matched == u8::MAX {
                    let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                        break;
                    };
                    at += len;
                }
                let b = bytes[at];
                at += 1;
                state = match b {
                    b'\n' => {
                        sink.token(start..at - 1, block_class(block));
                        start = at;
                        State::BlockLine { block, matched: 0 }
                    }
                    // Lines are coloured from their first letter.
                    b' ' | b'\t' if matched == 0 => {
                        start = at;
                        state
                    }
                    _ if END.get(usize::from(matched)) == Some(&b.to_ascii_lowercase()) => {
                        let matched = matched + 1;
                        if usize::from(matched) == END.len() {
                            State::Rest {
                                class: Some(Class::Keyword),
                                block: Block::None,
                            }
                        } else {
                            State::BlockLine { block, matched }
                        }
                    }
                    _ => State::BlockLine {
                        block,
                        matched: u8::MAX,
                    },
                };
            }
            State::Stars(count) => match b {
                b'*' => {
                    state = State::Stars(count.saturating_add(1));
                    at += 1;
                }
                b' ' | b'\t' => {
                    state = State::Rest {
                        class: Some(Class::Heading),
                        block: Block::None,
                    };
                }
                _ => {
                    state = State::Opening(Opening {
                        marker: b'*',
                        count,
                    });
                }
            },
            State::Hash => match b {
                b'+' => {
                    state = State::Keyword(Prefix::EMPTY);
                    at += 1;
                }
                b' ' | b'\t' | b'\r' | b'\n' => {
                    state = State::Rest {
                        class: Some(Class::Comment),
                        block: Block::None,
                    };
                }
                _ => state = TEXT,
            },
            State::Keyword(prefix) => match b {
                b':' => {
                    at += 1;
                    sink.token(start..at, Class::Keyword);
                    start = at;
                    let class = match prefix.entry(WORDS) {
                        Some((_, Class::Heading)) => Some(Class::Heading),
                        _ => None,
                    };
                    state = State::Rest {
                        class,
                        block: Block::None,
                    };
                }
                b' ' | b'\t' | b'\r' | b'\n' => {
                    sink.token(start..at, Class::Keyword);
                    let block = match prefix.entry(WORDS) {
                        Some((_, Class::String)) => Block::Code,
                        Some((_, Class::Comment)) => Block::Comment,
                        _ => Block::None,
                    };
                    state = State::Rest { class: None, block };
                }
                _ => {
                    let prefix = prefix.step(WORDS, b.to_ascii_lowercase());
                    state = State::Keyword(prefix);
                    at += 1;
                }
            },
            State::Rest { class, block } => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                if let Some(class) = class {
                    sink.token(start..at, class);
                }
                at += 1;
                state = line(block);
            }
            State::Colon => match b {
                // Fixed-width text.
                b' ' | b'\t' | b'\r' | b'\n' => {
                    state = State::Rest {
                        class: Some(Class::String),
                        block: Block::None,
                    };
                }
                _ => state = State::Property,
            },
            State::Property => match b {
                b':' => {
                    at += 1;
                    sink.token(start..at, Class::Key);
                    state = TEXT;
                }
                b' ' | b'\t' | b'\r' | b'\n' => state = TEXT,
                _ => at += 1,
            },
            State::Markers(opening) => {
                let Opening { marker, count } = opening;
                match b {
                    _ if b == marker => {
                        let count = count.saturating_add(1);
                        state = State::Markers(Opening { marker, count });
                        at += 1;
                    }
                    b' ' | b'\t' if count == 1 => {
                        sink.token(start..at, Class::Punctuation);
                        state = TEXT;
                    }
                    b'\r' | b'\n' if marker == b'-' && count >= 5 => {
                        sink.token(start..at, Class::Punctuation);
                        state = TEXT;
                    }
                    _ if marker == b'+' => state = State::Opening(opening),
                    _ => state = TEXT,
                }
            }
            State::Ordered { digits, dot } => match b {
                b'0'..=b'9' if !dot && digits < 9 => {
                    state = State::Ordered {
                        digits: digits + 1,
                        dot,
                    };
                    at += 1;
                }
                b'.' | b')' if !dot => {
                    state = State::Ordered { digits, dot: true };
                    at += 1;
                }
                b' ' | b'\t' | b'\r' | b'\n' if dot => {
                    sink.token(start..at, Class::Punctuation);
                    state = TEXT;
                }
                _ => state = State::Text { word: !dot },
            },
            State::Text { word } => {
                let special = |b| {
                    matches!(
                        b,
                        b'\n' | b'*' | b'/' | b'_' | b'=' | b'~' | b'+' | b'[' | b'<' | b'|'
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
                    b'\n' => line(Block::None),
                    b'|' => {
                        sink.token(start..at, Class::Punctuation);
                        TEXT
                    }
                    b'[' => State::Bracket,
                    b'<' => State::Angle,
                    _ if word => State::Text { word: b == b'_' },
                    _ => State::Opening(Opening::new(b)),
                };
            }
            State::Opening(opening) => match opening.step(b, false) {
                Opened::More(more) => {
                    state = State::Opening(more);
                    at += 1;
                }
                Opened::Span(span) => state = State::Span(span),
                Opened::Text => {
                    state = State::Text {
                        word: is_word(opening.marker),
                    };
                }
            },
            State::Span(span) => match span.step(b, markup::CONSTRAINED) {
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
            State::Bracket => match b {
                b'[' => {
                    state = State::Link { brackets: 0 };
                    at += 1;
                }
                b' ' | b'X' | b'x' | b'-' => {
                    state = State::Check;
                    at += 1;
                }
                _ => state = TEXT,
            },
            State::Check => {
                if b == b']' {
                    at += 1;
                    sink.token(start..at, Class::Keyword);
                }
                state = TEXT;
            }
            State::Link { brackets } => {
                if brackets == 0 {
                    let Some(len) = find(&bytes[at..], |b| b == b']' || b == b'\n') else {
                        break;
                    };
                    at += len;
                }
                match bytes[at] {
                    b'\n' => state = TEXT,
                    b']' if brackets == 1 => {
                        at += 1;
                        sink.token(start..at, Class::Link);
                        state = TEXT;
                    }
                    b']' => {
                        state = State::Link { brackets: 1 };
                        at += 1;
                    }
                    _ => {
                        state = State::Link { brackets: 0 };
                        at += 1;
                    }
                }
            }
            State::Angle => {
                state = if b.is_ascii_digit() {
                    State::Timestamp
                } else {
                    TEXT
                };
            }
            State::Timestamp => {
                let Some(len) = find(&bytes[at..], |b| b == b'>' || b == b'\n') else {
                    break;
                };
                at += len;
                if bytes[at] == b'>' {
                    at += 1;
                    sink.token(start..at, Class::Number);
                }
                state = TEXT;
            }
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::BlockLine { block, .. } => Some(block_class(block)),
        State::Rest { class, .. } => class,
        State::Keyword(_) => Some(Class::Keyword),
        State::Span(span) if span.may_end() => Some(span_class(span)),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

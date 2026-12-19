//! reStructuredText, as used by Sphinx (ADR-0021).
//!
//! Known limits: a title is known only by the line of punctuation under or over it, which
//! is coloured, not the title itself; options of a code directive (`:linenos:`) are
//! coloured as its code; inline markup ends with its line (see `markup.rs`); references
//! such as `name_` and `[1]_`, and simple tables, have no colours.

use crate::markup::{self, Next, Opened, Opening, Span};
use crate::words::{Hash, NO_HASH, hash, is_word};
use crate::{Class, Sink, find};

/// Directives whose content is code or other text without markup.
const CODE: [&str; 10] = [
    "code",
    "code-block",
    "sourcecode",
    "math",
    "raw",
    "parsed-literal",
    "doctest",
    "testcode",
    "testoutput",
    "ipython",
];

/// What the indented lines after a line are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    None,
    /// Lines indented more than this are a comment.
    Comment(u8),
    /// Lines indented more than this are code.
    Literal(u8),
    /// After `::`: the next lines indented more than this are code.
    Pending(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// At the start of a line, after `indent` columns.
    Line {
        indent: u8,
        body: Body,
    },
    /// A line of a comment or of code.
    BodyLine(Body),
    /// `.` or `..` at the start of a line.
    Dots {
        dots: u8,
        indent: u8,
    },
    /// After `.. `.
    Explicit {
        indent: u8,
    },
    /// The name of a directive, or the first word of a comment. `colons`: at its end.
    Directive {
        hash: Hash,
        colons: u8,
        indent: u8,
    },
    /// `[label]` of a footnote or citation.
    Label {
        indent: u8,
    },
    /// `|name|` of a substitution, before its directive.
    Substitution {
        indent: u8,
    },
    /// The rest of the line, and what the lines after it are.
    Rest {
        class: Option<Class>,
        body: Body,
    },
    /// The same punctuation repeated at the start of a line: a title's underline, `::`,
    /// an item of a list, or text.
    Adornment {
        opening: Opening,
        indent: u8,
    },
    /// `:name` of a field or role. `line`: at the start of a line.
    Field {
        indent: u8,
        len: u8,
        line: bool,
    },
    /// After `:name:`.
    FieldEnd {
        indent: u8,
        line: bool,
    },
    /// `colons`: at the end of the text so far, for `::`. `word`: the byte before is a
    /// letter or digit.
    Text {
        indent: u8,
        colons: u8,
        word: bool,
    },
    Escape {
        indent: u8,
    },
    Opening {
        opening: Opening,
        indent: u8,
    },
    Span {
        span: Span,
        indent: u8,
    },
    /// After `` `text` ``: a reference if `_` follows.
    Tick {
        indent: u8,
        link: bool,
    },
}

impl State {
    pub const START: Self = Self::Line {
        indent: 0,
        body: Body::None,
    };
}

fn text(indent: u8) -> State {
    State::Text {
        indent,
        colons: 0,
        word: false,
    }
}

fn hash_of(name: &str) -> Hash {
    name.bytes().fold(NO_HASH, hash)
}

fn is_code(name: Hash) -> bool {
    CODE.iter().any(|code| hash_of(code) == name)
}

fn is_adornment(b: u8) -> bool {
    matches!(
        b,
        b'=' | b'-'
            | b'`'
            | b':'
            | b'\''
            | b'"'
            | b'~'
            | b'^'
            | b'_'
            | b'*'
            | b'+'
            | b'#'
            | b'<'
            | b'>'
    )
}

fn span_class(span: Span) -> Class {
    match (span.marker, span.len) {
        (b'|', _) => Class::Constant,
        (b'`', _) => Class::String,
        (_, 1) => Class::Emphasis,
        _ => Class::Strong,
    }
}

fn span_rules(span: Span) -> markup::Rules {
    // `text`_ is a reference: the `_` comes after the end.
    if span.marker == b'`' && span.len == 1 {
        markup::EMPHASIS
    } else {
        markup::CONSTRAINED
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
            State::Line { indent, body } => {
                start = at;
                let deeper = |n| indent > n;
                match (b, body) {
                    (b' ', _) => {
                        let indent = indent.saturating_add(1);
                        state = State::Line { indent, body };
                        at += 1;
                    }
                    (b'\t', _) => {
                        let indent = indent.saturating_add(8);
                        state = State::Line { indent, body };
                        at += 1;
                    }
                    (b'\r', _) => at += 1,
                    // Empty lines do not end a body.
                    (b'\n', _) => {
                        state = State::Line { indent: 0, body };
                        at += 1;
                    }
                    (_, Body::Comment(n) | Body::Literal(n)) if deeper(n) => {
                        state = State::BodyLine(body);
                    }
                    (_, Body::Pending(n)) if deeper(n) => {
                        state = State::BodyLine(Body::Literal(n));
                    }
                    (b'.', _) => {
                        state = State::Dots { dots: 1, indent };
                        at += 1;
                    }
                    _ if is_adornment(b) => {
                        let opening = Opening::new(b);
                        state = State::Adornment { opening, indent };
                        at += 1;
                    }
                    _ => state = text(indent),
                }
            }
            State::BodyLine(body) => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                let class = match body {
                    Body::Comment(_) => Class::Comment,
                    _ => Class::String,
                };
                sink.token(start..at, class);
                at += 1;
                state = State::Line { indent: 0, body };
            }
            State::Dots { dots, indent } => match b {
                b'.' if dots == 1 => {
                    state = State::Dots { dots: 2, indent };
                    at += 1;
                }
                b' ' if dots == 2 => {
                    state = State::Explicit { indent };
                    at += 1;
                }
                // `..` alone starts a comment.
                b'\r' | b'\n' if dots == 2 => {
                    state = State::Rest {
                        class: Some(Class::Comment),
                        body: Body::Comment(indent),
                    };
                }
                _ => state = text(indent),
            },
            State::Explicit { indent } => {
                state = match b {
                    b' ' => {
                        at += 1;
                        continue;
                    }
                    // A target: `.. _name: https://...`
                    b'_' => State::Rest {
                        class: Some(Class::Definition),
                        body: Body::None,
                    },
                    b'[' => State::Label { indent },
                    // A substitution: `.. |name| image:: a.png`
                    b'|' => {
                        start = at;
                        at += 1;
                        State::Substitution { indent }
                    }
                    b'\r' | b'\n' => State::Rest {
                        class: Some(Class::Comment),
                        body: Body::Comment(indent),
                    },
                    _ => State::Directive {
                        hash: NO_HASH,
                        colons: 0,
                        indent,
                    },
                };
            }
            State::Directive {
                hash: name,
                colons,
                indent,
            } => match b {
                b':' if colons == 1 => {
                    at += 1;
                    sink.token(start..at, Class::Keyword);
                    let body = if is_code(name) {
                        Body::Literal(indent)
                    } else {
                        Body::None
                    };
                    start = at;
                    state = State::Rest { class: None, body };
                }
                b':' => {
                    state = State::Directive {
                        hash: name,
                        colons: 1,
                        indent,
                    };
                    at += 1;
                }
                // Not a directive: a comment.
                b' ' | b'\t' | b'\r' | b'\n' => {
                    state = State::Rest {
                        class: Some(Class::Comment),
                        body: Body::Comment(indent),
                    };
                }
                _ => {
                    // A single colon is part of the name, as in `py:function`.
                    let name = if colons == 1 { hash(name, b':') } else { name };
                    state = State::Directive {
                        hash: hash(name, b),
                        colons: 0,
                        indent,
                    };
                    at += 1;
                }
            },
            State::Label { indent } => {
                let Some(len) = find(&bytes[at..], |b| b == b']' || b == b'\n') else {
                    break;
                };
                at += len;
                if bytes[at] == b']' {
                    at += 1;
                    sink.token(start..at, Class::Definition);
                }
                state = text(indent);
            }
            State::Substitution { indent } => {
                let Some(len) = find(&bytes[at..], |b| b == b'|' || b == b'\n') else {
                    break;
                };
                at += len;
                if bytes[at] == b'|' {
                    at += 1;
                    sink.token(start..at, Class::Constant);
                    start = at;
                    state = State::Explicit { indent };
                } else {
                    state = text(indent);
                }
            }
            State::Rest { class, body } => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                if let Some(class) = class {
                    sink.token(start..at, class);
                }
                at += 1;
                state = State::Line { indent: 0, body };
            }
            State::Adornment { opening, indent } => {
                let Opening { marker, count } = opening;
                match b {
                    _ if b == marker => {
                        let count = count.saturating_add(1);
                        let opening = Opening { marker, count };
                        state = State::Adornment { opening, indent };
                        at += 1;
                    }
                    b'\r' => at += 1,
                    b'\n' if marker == b':' && count == 2 => {
                        sink.token(start..at, Class::Punctuation);
                        state = State::Line {
                            indent: 0,
                            body: Body::Pending(indent),
                        };
                        at += 1;
                    }
                    b'\n' => {
                        if count >= 3 {
                            sink.token(start..at, Class::Heading);
                        }
                        state = State::Line {
                            indent: 0,
                            body: Body::None,
                        };
                        at += 1;
                    }
                    b' ' | b'\t' if count == 1 && matches!(marker, b'-' | b'*' | b'+') => {
                        sink.token(start..at, Class::Punctuation);
                        state = text(indent);
                    }
                    b' ' | b'\t' => state = text(indent),
                    _ if marker == b':' && count == 1 => {
                        state = State::Field {
                            indent,
                            len: 0,
                            line: true,
                        };
                    }
                    _ if matches!(marker, b'*' | b'`' | b'|') => {
                        state = State::Opening { opening, indent };
                    }
                    _ => state = text(indent),
                }
            }
            State::Field { indent, len, line } => match b {
                b':' if len == 0 => {
                    // `::`
                    at += 1;
                    state = State::Text {
                        indent,
                        colons: 2,
                        word: false,
                    };
                }
                b':' => {
                    at += 1;
                    state = State::FieldEnd { indent, line };
                }
                b'\n' | b'`' => state = text(indent),
                _ => {
                    let len = len.saturating_add(1);
                    state = State::Field { indent, len, line };
                    at += 1;
                }
            },
            State::FieldEnd { indent, line } => match b {
                // A role: `:ref:`target``
                b'`' => {
                    sink.token(start..at, Class::Keyword);
                    start = at;
                    let opening = Opening::new(b);
                    state = State::Opening { opening, indent };
                    at += 1;
                }
                b' ' | b'\t' | b'\r' | b'\n' if line => {
                    sink.token(start..at, Class::Key);
                    state = text(indent);
                }
                _ => state = text(indent),
            },
            State::Text {
                indent,
                colons,
                word,
            } => {
                let special = |b| matches!(b, b'\n' | b'*' | b'`' | b'|' | b':' | b'\\');
                let len = find(&bytes[at..], special).unwrap_or(bytes.len() - at);
                let skipped = &bytes[at..at + len];
                let colons = if skipped.iter().any(|b| !matches!(b, b' ' | b'\t' | b'\r')) {
                    0
                } else {
                    colons
                };
                let word = skipped.last().map_or(word, |b| is_word(*b));
                at += len;
                state = State::Text {
                    indent,
                    colons,
                    word,
                };
                let Some(&b) = bytes.get(at) else {
                    break;
                };
                start = at;
                at += 1;
                state = match b {
                    b'\n' if colons >= 2 => State::Line {
                        indent: 0,
                        body: Body::Pending(indent),
                    },
                    b'\n' => State::Line {
                        indent: 0,
                        body: Body::None,
                    },
                    b'\\' => State::Escape { indent },
                    b':' if !word && colons == 0 => State::Field {
                        indent,
                        len: 0,
                        line: false,
                    },
                    b':' => State::Text {
                        indent,
                        colons: colons.saturating_add(1),
                        word: false,
                    },
                    _ if word => State::Text {
                        indent,
                        colons: 0,
                        word: false,
                    },
                    _ => State::Opening {
                        opening: Opening::new(b),
                        indent,
                    },
                };
            }
            State::Escape { indent } => {
                if b == b'\n' {
                    state = text(indent);
                } else {
                    at += 1;
                    state = State::Text {
                        indent,
                        colons: 0,
                        word: true,
                    };
                }
            }
            State::Opening { opening, indent } => match opening.step(b, false) {
                Opened::More(opening) => {
                    state = State::Opening { opening, indent };
                    at += 1;
                }
                Opened::Span(span) => state = State::Span { span, indent },
                Opened::Text => state = text(indent),
            },
            State::Span { span, indent } => match span.step(b, span_rules(span)) {
                Next::Inside(span) => {
                    state = State::Span { span, indent };
                    at += 1;
                }
                Next::Ended if span.marker == b'`' && span.len == 1 => {
                    state = State::Tick {
                        indent,
                        link: false,
                    };
                }
                Next::Ended => {
                    sink.token(start..at, span_class(span));
                    state = text(indent);
                }
                Next::Unended => state = text(indent),
            },
            State::Tick { indent, link } => {
                if b == b'_' {
                    state = State::Tick { indent, link: true };
                    at += 1;
                } else {
                    let class = if link { Class::Link } else { Class::String };
                    sink.token(start..at, class);
                    state = text(indent);
                }
            }
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::BodyLine(Body::Comment(_)) => Some(Class::Comment),
        State::BodyLine(_) => Some(Class::String),
        State::Rest { class, .. } => class,
        State::Substitution { .. } => Some(Class::Constant),
        State::Adornment {
            opening: Opening { count, .. },
            ..
        } if count >= 3 => Some(Class::Heading),
        State::Span { span, .. } if span.may_end() => Some(span_class(span)),
        State::Tick { link: true, .. } => Some(Class::Link),
        State::Tick { link: false, .. } => Some(Class::String),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

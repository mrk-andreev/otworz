//! Markdown, as in CommonMark with GitHub's tables, and MDX (ADR-0021).
//!
//! Known limits: inline markup ends with its line (see `markup.rs`); a heading that is
//! underlined with `===` or `---` colours only the underline; indented code blocks,
//! reference links without a destination and nested lists have no colours; an HTML tag
//! is coloured only if it ends on its line. In MDX, an `import` or `export` statement
//! goes on until an empty line, and a `{` without its `}` colours the rest of the file.

use crate::html::Shifted;
use crate::markup::{self, Next, Opened, Opening, Span};
use crate::words::is_word;
use crate::{Class, Ignore, Sink, code, find};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// At the start of the file, where front matter can begin: the dashes so far.
    FileStart(u8),
    /// Until a line of `---`: the dashes at the start of this line, or `u8::MAX`.
    FrontMatter(u8),
    /// At the start of a line, after `indent` columns.
    Line {
        indent: u8,
    },
    /// `#`s at the start of a line.
    Hashes(u8),
    Heading,
    /// The same marker repeated at the start of a line: a list item, a rule, emphasis or
    /// text.
    Markers(Opening),
    /// Digits that may start an item of an ordered list. `dot`: after `.` or `)`.
    Ordered {
        digits: u8,
        dot: bool,
    },
    FenceOpen(Opening),
    /// The rest of the line that opens a fence: the language.
    FenceInfo {
        marker: u8,
        len: u8,
    },
    /// Code in a fence of `len` markers. `run`: markers at the start of this line,
    /// `after`: spaces after them, `u8::MAX` as `run` once the line has other bytes.
    Fenced {
        marker: u8,
        len: u8,
        indent: u8,
        run: u8,
        after: bool,
    },
    /// `word`: the byte before is a letter or digit.
    Text {
        word: bool,
    },
    Escape,
    Opening(Opening),
    Span(Span),
    LinkText,
    /// After the `]` of a link text.
    LinkEnd,
    /// The destination of a link, until this byte.
    LinkTarget(u8),
    /// After `<`.
    Angle,
    /// `<tag>` or `<https://autolink>`.
    Tag {
        colon: bool,
        space: bool,
    },
    /// After `<!`, with the dashes that followed.
    Bang(u8),
    Comment {
        dashes: u8,
    },
    /// MDX: `{expression}`, with the depth of braces.
    Expression(u8),
    /// MDX: a word at the start of a line that may be `import` or `export`.
    EsmWord {
        first: u8,
        len: u8,
    },
    /// MDX: JavaScript, until an empty line.
    Esm(code::State),
}

impl State {
    pub const START: Self = Self::FileStart(0);
}

const TEXT: State = State::Text { word: false };
const LINE: State = State::Line { indent: 0 };

fn span_class(span: Span) -> Class {
    match (span.marker, span.len) {
        (b'`', _) => Class::String,
        (_, 1) => Class::Emphasis,
        _ => Class::Strong,
    }
}

fn span_rules(marker: u8) -> markup::Rules {
    match marker {
        b'`' => markup::CODE,
        b'_' => markup::CONSTRAINED,
        _ => markup::EMPHASIS,
    }
}

fn esm_word(first: u8) -> &'static [u8] {
    if first == b'i' { b"import" } else { b"export" }
}

#[allow(clippy::too_many_lines)] // one arm for each state
pub fn run<S: Sink>(mdx: bool, mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::FileStart(dashes) => match b {
                b'-' if dashes < 3 => {
                    state = State::FileStart(dashes + 1);
                    at += 1;
                }
                b'\r' if dashes == 3 => at += 1,
                b'\n' if dashes == 3 => {
                    at += 1;
                    sink.token(start..at, Class::Punctuation);
                    start = at;
                    state = State::FrontMatter(0);
                }
                _ if dashes == 0 => state = LINE,
                _ => {
                    state = State::Markers(Opening {
                        marker: b'-',
                        count: dashes,
                    });
                }
            },
            State::FrontMatter(dashes) => {
                at += 1;
                state = match b {
                    b'\n' if dashes == 3 => {
                        sink.token(start..at, Class::Comment);
                        LINE
                    }
                    b'\n' => State::FrontMatter(0),
                    b'\r' => state,
                    b'-' if dashes < 3 => State::FrontMatter(dashes + 1),
                    _ => State::FrontMatter(u8::MAX),
                };
            }
            State::Line { indent } => {
                start = at;
                match b {
                    b' ' => {
                        state = State::Line {
                            indent: indent.saturating_add(1),
                        }
                    }
                    b'\t' => {
                        state = State::Line {
                            indent: indent.saturating_add(4),
                        }
                    }
                    b'\r' | b'\n' => state = LINE,
                    // Indented code has no colours.
                    _ if indent >= 4 => {
                        state = TEXT;
                        continue;
                    }
                    b'#' => state = State::Hashes(1),
                    b'`' | b'~' => state = State::FenceOpen(Opening::new(b)),
                    b'>' => sink.token(at..at + 1, Class::Punctuation),
                    b'-' | b'*' | b'_' | b'+' | b'=' => state = State::Markers(Opening::new(b)),
                    b'0'..=b'9' => {
                        state = State::Ordered {
                            digits: 1,
                            dot: false,
                        }
                    }
                    b'i' | b'e' if mdx => state = State::EsmWord { first: b, len: 1 },
                    _ => {
                        state = TEXT;
                        continue;
                    }
                }
                at += 1;
            }
            State::Hashes(count) => match b {
                b'#' => {
                    state = State::Hashes(count.saturating_add(1));
                    at += 1;
                }
                b' ' | b'\t' | b'\r' | b'\n' if count <= 6 => state = State::Heading,
                _ => state = TEXT,
            },
            State::Heading => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Heading);
                at += 1;
                state = LINE;
            }
            State::Markers(opening) => {
                let Opening { marker, count } = opening;
                match b {
                    _ if b == marker => {
                        state = State::Markers(Opening {
                            count: count.saturating_add(1),
                            ..opening
                        });
                        at += 1;
                    }
                    b'\r' => at += 1,
                    b' ' | b'\t' if count == 1 && matches!(marker, b'-' | b'*' | b'+') => {
                        sink.token(start..at, Class::Punctuation);
                        state = LINE;
                    }
                    b'\n' => {
                        // A rule, or the underline of a heading.
                        if count >= 3 || marker == b'=' {
                            sink.token(start..at, Class::Punctuation);
                        }
                        at += 1;
                        state = LINE;
                    }
                    _ if matches!(marker, b'*' | b'_') => {
                        state = match opening.step(b, false) {
                            Opened::Span(span) => State::Span(span),
                            _ => State::Text { word: false },
                        };
                    }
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
                    state = LINE;
                }
                _ => state = State::Text { word: !dot },
            },
            State::FenceOpen(opening) => {
                if b == opening.marker {
                    state = State::FenceOpen(Opening {
                        count: opening.count.saturating_add(1),
                        ..opening
                    });
                    at += 1;
                } else if opening.count >= 3 {
                    sink.token(start..at, Class::String);
                    start = at;
                    state = State::FenceInfo {
                        marker: opening.marker,
                        len: opening.count,
                    };
                } else if opening.marker == b'`' {
                    state = State::Opening(opening);
                } else {
                    state = TEXT;
                }
            }
            State::FenceInfo { marker, len } => {
                let Some(end) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += end;
                sink.token(start..at, Class::Keyword);
                at += 1;
                start = at;
                state = State::Fenced {
                    marker,
                    len,
                    indent: 0,
                    run: 0,
                    after: false,
                };
            }
            State::Fenced {
                marker,
                len,
                indent,
                run,
                after,
            } => {
                let fenced = |indent, run, after| State::Fenced {
                    marker,
                    len,
                    indent,
                    run,
                    after,
                };
                if run == u8::MAX {
                    let Some(end) = find(&bytes[at..], |b| b == b'\n') else {
                        break;
                    };
                    at += end;
                    state = fenced(0, 0, false);
                    continue;
                }
                at += 1;
                state = match b {
                    b'\n' => {
                        sink.token(start..at, Class::String);
                        start = at;
                        if run >= len {
                            LINE
                        } else {
                            fenced(0, 0, false)
                        }
                    }
                    b' ' if run == 0 && indent < 3 => fenced(indent + 1, 0, false),
                    _ if b == marker && run > 0 && !after => fenced(indent, run + 1, false),
                    _ if b == marker && run == 0 => fenced(indent, 1, false),
                    b' ' | b'\t' | b'\r' if run > 0 => fenced(indent, run, true),
                    _ => fenced(0, u8::MAX, false),
                };
            }
            State::Text { word } => {
                let special = |b| {
                    matches!(b, b'\n' | b'`' | b'*' | b'_' | b'[' | b'<' | b'\\' | b'|')
                        || (mdx && b == b'{')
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
                    b'\n' => LINE,
                    b'\\' => State::Escape,
                    b'|' => {
                        sink.token(start..at, Class::Punctuation);
                        TEXT
                    }
                    b'_' if word => State::Text { word: true },
                    b'`' | b'*' | b'_' => State::Opening(Opening::new(b)),
                    b'[' => State::LinkText,
                    b'<' => State::Angle,
                    _ => State::Expression(1),
                };
            }
            State::Escape => {
                state = if b == b'\n' {
                    LINE
                } else {
                    State::Text { word: is_word(b) }
                };
                at += 1;
            }
            State::Opening(opening) => match opening.step(b, opening.marker == b'`') {
                Opened::More(more) => {
                    state = State::Opening(more);
                    at += 1;
                }
                Opened::Span(span) => state = State::Span(span),
                Opened::Text => {
                    state = State::Text {
                        word: is_word(opening.marker),
                    }
                }
            },
            State::Span(span) => match span.step(b, span_rules(span.marker)) {
                Next::Inside(span) => {
                    state = State::Span(span);
                    at += 1;
                }
                Next::Ended => {
                    sink.token(start..at, span_class(span));
                    state = State::Text {
                        word: is_word(span.marker),
                    };
                }
                Next::Unended => state = TEXT,
            },
            State::LinkText => {
                let Some(len) = find(&bytes[at..], |b| matches!(b, b']' | b'[' | b'\n')) else {
                    break;
                };
                at += len;
                match bytes[at] {
                    b']' => {
                        state = State::LinkEnd;
                        at += 1;
                    }
                    // `[![image](a)](b)`: the inner one.
                    b'[' => {
                        start = at;
                        at += 1;
                    }
                    _ => state = TEXT,
                }
            }
            State::LinkEnd => {
                let close = match b {
                    b'(' => b')',
                    b'[' => b']',
                    // The definition of a reference: the destination ends with the line.
                    b':' => b'\n',
                    _ => {
                        state = TEXT;
                        continue;
                    }
                };
                sink.token(start..at, Class::Link);
                start = at;
                state = State::LinkTarget(close);
                at += 1;
            }
            State::LinkTarget(close) => {
                let Some(len) = find(&bytes[at..], |b| b == close || b == b'\n') else {
                    break;
                };
                at += len;
                if bytes[at] == close && close != b'\n' {
                    at += 1;
                }
                sink.token(start..at, Class::Punctuation);
                state = TEXT;
            }
            State::Angle => match b {
                b'!' => {
                    state = State::Bang(0);
                    at += 1;
                }
                b'/' | b'a'..=b'z' | b'A'..=b'Z' => {
                    state = State::Tag {
                        colon: false,
                        space: false,
                    };
                }
                _ => state = TEXT,
            },
            State::Tag { colon, space } => {
                at += 1;
                state = match b {
                    b'>' => {
                        let class = if colon && !space {
                            Class::Link
                        } else {
                            Class::Keyword
                        };
                        sink.token(start..at, class);
                        TEXT
                    }
                    b'\n' => LINE,
                    b':' => State::Tag { colon: true, space },
                    b' ' | b'\t' => State::Tag { colon, space: true },
                    _ => state,
                };
            }
            State::Bang(dashes) => match b {
                b'-' if dashes == 1 => {
                    state = State::Comment { dashes: 0 };
                    at += 1;
                }
                b'-' => {
                    state = State::Bang(1);
                    at += 1;
                }
                _ if dashes == 0 => {
                    state = State::Tag {
                        colon: false,
                        space: true,
                    };
                }
                _ => state = TEXT,
            },
            State::Comment { dashes } => {
                at += 1;
                match b {
                    b'>' if dashes >= 2 => {
                        sink.token(start..at, Class::Comment);
                        state = TEXT;
                    }
                    b'-' => {
                        let dashes = (dashes + 1).min(2);
                        state = State::Comment { dashes };
                    }
                    _ => {
                        state = State::Comment { dashes: 0 };
                        at += find(&bytes[at..], |b| b == b'-').unwrap_or(bytes.len() - at);
                    }
                }
            }
            State::Expression(depth) => {
                let Some(len) = find(&bytes[at..], |b| b == b'{' || b == b'}') else {
                    break;
                };
                at += len + 1;
                let depth = if bytes[at - 1] == b'{' {
                    depth.saturating_add(1)
                } else {
                    depth - 1
                };
                state = if depth == 0 {
                    sink.token(start..at, Class::Constant);
                    TEXT
                } else {
                    State::Expression(depth)
                };
            }
            State::EsmWord { first, len } => {
                let word = esm_word(first);
                match word.get(usize::from(len)) {
                    Some(next) if *next == b => {
                        state = State::EsmWord {
                            first,
                            len: len + 1,
                        };
                        at += 1;
                    }
                    None if !is_word(b) => {
                        // The tokens of the word are given here, not by the code lexer.
                        sink.token(start..at, Class::Keyword);
                        let code =
                            code::run(&code::JAVASCRIPT, code::State::START, word, &mut Ignore);
                        state = State::Esm(code);
                    }
                    _ => state = State::Text { word: true },
                }
            }
            State::Esm(code) => {
                if b == b'\n' && code.is_at_line_start() {
                    state = LINE;
                    at += 1;
                    continue;
                }
                // Up to the next newline, which is looked at above, or the newline alone.
                let line = find(&bytes[at..], |b| b == b'\n');
                let end = line.map_or(bytes.len(), |n| at + n.max(1));
                let mut shifted = Shifted {
                    sink: &mut *sink,
                    by: at as isize,
                };
                let code = code::run(&code::JAVASCRIPT, code, &bytes[at..end], &mut shifted);
                state = State::Esm(code);
                at = end;
            }
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::FrontMatter(_) => Some(Class::Comment),
        State::Hashes(count) if count <= 6 => Some(Class::Heading),
        State::Heading => Some(Class::Heading),
        State::Markers(Opening { marker, count }) if count >= 3 || marker == b'=' => {
            Some(Class::Punctuation)
        }
        State::Span(span) if span.may_end() => Some(span_class(span)),
        State::FenceInfo { .. } => Some(Class::Keyword),
        State::Fenced { .. } => Some(Class::String),
        State::LinkTarget(_) => Some(Class::Punctuation),
        State::Comment { .. } => Some(Class::Comment),
        State::Expression(_) => Some(Class::Constant),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

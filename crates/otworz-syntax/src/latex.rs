//! LaTeX and TeX (ADR-0021).
//!
//! Known limits: commands that change how TeX reads text (`\catcode`, `\makeatletter`
//! aside) are not followed; math is one colour; a `$` without its end colours the text
//! after it; `\verb` ends with its line.

use crate::words::{Prefix, Words};
use crate::{Class, Sink, find};

/// Commands whose argument has a class. `begin` and `end` take the name of an
/// environment, and `verb` and `lstinline` text without markup.
pub static WORDS: &Words = &Words::new(&[
    ("autoref", Class::Link),
    ("begin", Class::Definition),
    ("chapter", Class::Heading),
    ("cite", Class::Link),
    ("emph", Class::Emphasis),
    ("end", Class::Key),
    ("eqref", Class::Link),
    ("href", Class::Link),
    ("lstinline", Class::Builtin),
    ("pageref", Class::Link),
    ("paragraph", Class::Heading),
    ("part", Class::Heading),
    ("ref", Class::Link),
    ("section", Class::Heading),
    ("subparagraph", Class::Heading),
    ("subsection", Class::Heading),
    ("subsubsection", Class::Heading),
    ("textbf", Class::Strong),
    ("textit", Class::Emphasis),
    ("texttt", Class::String),
    ("title", Class::Heading),
    ("url", Class::Link),
    ("verb", Class::Builtin),
]);

/// Environments whose content is not markup, and its class.
pub static ENVIRONMENTS: &Words = &Words::new(&[
    ("Verbatim", Class::String),
    ("align", Class::Constant),
    ("align*", Class::Constant),
    ("comment", Class::Comment),
    ("displaymath", Class::Constant),
    ("eqnarray", Class::Constant),
    ("equation", Class::Constant),
    ("equation*", Class::Constant),
    ("gather", Class::Constant),
    ("lstlisting", Class::String),
    ("math", Class::Constant),
    ("minted", Class::String),
    ("multline", Class::Constant),
    ("verbatim", Class::String),
]);

/// How math ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathEnd {
    Dollar,
    Dollars,
    /// `\)`
    Paren,
    /// `\]`
    Bracket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Text,
    /// After `\`.
    Backslash,
    Command(Prefix),
    /// After a command whose argument has a class, before the `{`. `optional`: inside
    /// `[...]`.
    Before {
        class: Class,
        optional: bool,
    },
    /// Until the `}` at `depth` 0.
    Argument {
        class: Class,
        depth: u8,
        escaped: bool,
    },
    /// After `\begin{` or `\end{`.
    Environment {
        begin: bool,
        prefix: Prefix,
    },
    /// Until `\end{name}` of the environment with this index in [`ENVIRONMENTS`], of which
    /// `matched` bytes have come.
    Verbatim {
        environment: u8,
        matched: u8,
    },
    /// `\verb|...|`, with the byte that ends it, or 0 before it is known.
    Verb(u8),
    Comment,
    /// After `$`.
    Dollar,
    /// `escaped`: after a backslash. `dollar`: after the first `$` of two.
    Math {
        end: MathEnd,
        escaped: bool,
        dollar: bool,
    },
}

impl State {
    pub const START: Self = Self::Text;
}

fn math(end: MathEnd) -> State {
    State::Math {
        end,
        escaped: false,
        dollar: false,
    }
}

/// The `n`th byte of `\end{name}`.
fn end_byte(name: &str, n: usize) -> u8 {
    let name = name.as_bytes();
    match n {
        0..5 => b"\\end{"[n],
        _ if n - 5 < name.len() => name[n - 5],
        _ => b'}',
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
            State::Text => {
                let special = |b| {
                    matches!(
                        b,
                        b'\\'
                            | b'%'
                            | b'$'
                            | b'{'
                            | b'}'
                            | b'['
                            | b']'
                            | b'&'
                            | b'~'
                            | b'^'
                            | b'_'
                            | b'#'
                    )
                };
                let Some(len) = find(&bytes[at..], special) else {
                    break;
                };
                at += len;
                start = at;
                at += 1;
                match bytes[start] {
                    b'\\' => state = State::Backslash,
                    b'%' => state = State::Comment,
                    b'$' => state = State::Dollar,
                    _ => sink.token(start..at, Class::Punctuation),
                }
            }
            State::Backslash => {
                if b.is_ascii_alphabetic() || b == b'@' {
                    state = State::Command(Prefix::EMPTY.step(WORDS, b));
                    at += 1;
                    continue;
                }
                at += 1;
                state = match b {
                    b'(' => math(MathEnd::Paren),
                    b'[' => math(MathEnd::Bracket),
                    // `\\`, `\%`, `\{` and the like.
                    _ => {
                        sink.token(start..at, Class::Keyword);
                        State::Text
                    }
                };
            }
            State::Command(prefix) => {
                if b.is_ascii_alphabetic() || b == b'@' {
                    state = State::Command(prefix.step(WORDS, b));
                    at += 1;
                    continue;
                }
                sink.token(start..at, Class::Keyword);
                state = match prefix.entry(WORDS) {
                    Some((_, Class::Builtin)) => State::Verb(0),
                    Some((_, class)) => State::Before {
                        class: *class,
                        optional: false,
                    },
                    None => State::Text,
                };
            }
            State::Before { class, optional } => match b {
                b']' if optional => {
                    state = State::Before {
                        class,
                        optional: false,
                    };
                    at += 1;
                }
                _ if optional => at += 1,
                b' ' | b'\t' | b'\r' | b'\n' | b'*' => at += 1,
                b'[' => {
                    state = State::Before {
                        class,
                        optional: true,
                    };
                    at += 1;
                }
                b'{' => {
                    sink.token(at..at + 1, Class::Punctuation);
                    at += 1;
                    start = at;
                    state = match class {
                        Class::Definition | Class::Key => State::Environment {
                            begin: class == Class::Definition,
                            prefix: Prefix::EMPTY,
                        },
                        _ => State::Argument {
                            class,
                            depth: 1,
                            escaped: false,
                        },
                    };
                }
                _ => state = State::Text,
            },
            State::Argument {
                class,
                depth,
                escaped,
            } => {
                at += 1;
                let depth = match b {
                    _ if escaped => depth,
                    b'{' => depth.saturating_add(1),
                    b'}' => depth - 1,
                    _ => depth,
                };
                if depth == 0 {
                    sink.token(start..at - 1, class);
                    sink.token(at - 1..at, Class::Punctuation);
                    state = State::Text;
                } else {
                    let escaped = !escaped && b == b'\\';
                    state = State::Argument {
                        class,
                        depth,
                        escaped,
                    };
                }
            }
            State::Environment { begin, prefix } => {
                if b != b'}' {
                    state = State::Environment {
                        begin,
                        prefix: prefix.step(ENVIRONMENTS, b),
                    };
                    at += 1;
                    continue;
                }
                sink.token(start..at, Class::Definition);
                sink.token(at..at + 1, Class::Punctuation);
                at += 1;
                start = at;
                state = match prefix.index(ENVIRONMENTS) {
                    Some(environment) if begin => State::Verbatim {
                        environment,
                        matched: 0,
                    },
                    _ => State::Text,
                };
            }
            State::Verbatim {
                environment,
                matched,
            } => {
                let Some(&(name, class)) = ENVIRONMENTS.get(environment) else {
                    state = State::Text;
                    continue;
                };
                if matched == 0 {
                    let Some(len) = find(&bytes[at..], |b| b == b'\\') else {
                        break;
                    };
                    at += len;
                }
                let b = bytes[at];
                at += 1;
                let matched = if b == end_byte(name, usize::from(matched)) {
                    matched + 1
                } else {
                    u8::from(b == b'\\')
                };
                let len = name.len() + 6;
                if usize::from(matched) == len {
                    // `\end{name}` can start before `bytes`.
                    let from = |n: usize| (at + n).saturating_sub(len).max(start);
                    sink.token(start..from(0), class);
                    sink.token(from(0)..from(4), Class::Keyword);
                    sink.token(from(4)..from(5), Class::Punctuation);
                    sink.token(from(5)..at - 1, Class::Definition);
                    sink.token(at - 1..at, Class::Punctuation);
                    state = State::Text;
                } else {
                    state = State::Verbatim {
                        environment,
                        matched,
                    };
                }
            }
            State::Verb(0) => {
                start = at;
                at += 1;
                state = match b {
                    b'*' => State::Verb(0),
                    b'{' => State::Verb(b'}'),
                    _ => State::Verb(b),
                };
            }
            State::Verb(end) => {
                let Some(len) = find(&bytes[at..], |b| b == end || b == b'\n') else {
                    break;
                };
                at += len;
                if bytes[at] == end {
                    at += 1;
                }
                sink.token(start..at, Class::String);
                state = State::Text;
            }
            State::Comment => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Comment);
                state = State::Text;
            }
            State::Dollar => {
                state = if b == b'$' {
                    at += 1;
                    math(MathEnd::Dollars)
                } else {
                    math(MathEnd::Dollar)
                };
            }
            State::Math {
                end,
                escaped,
                dollar,
            } => {
                if !escaped && !dollar {
                    let Some(len) = find(&bytes[at..], |b| b == b'$' || b == b'\\') else {
                        break;
                    };
                    at += len;
                }
                let b = bytes[at];
                at += 1;
                let ends = match (end, b) {
                    (MathEnd::Dollar, b'$') => !escaped,
                    (MathEnd::Dollars, b'$') => !escaped && dollar,
                    (MathEnd::Paren, b')') | (MathEnd::Bracket, b']') => escaped,
                    _ => false,
                };
                if ends {
                    sink.token(start..at, Class::Constant);
                    state = State::Text;
                    continue;
                }
                // A backslash escapes the next byte, so `\$` does not end it.
                state = State::Math {
                    end,
                    escaped: !escaped && b == b'\\',
                    dollar: !escaped && b == b'$' && end == MathEnd::Dollars,
                };
            }
        }
    }
    // What the last token would be if nothing followed.
    let class = match state {
        State::Backslash | State::Command(_) => Some(Class::Keyword),
        State::Argument { class, .. } => Some(class),
        State::Environment { .. } => Some(Class::Definition),
        State::Verbatim { environment, .. } => ENVIRONMENTS.get(environment).map(|e| e.1),
        State::Verb(_) => Some(Class::String),
        State::Comment => Some(Class::Comment),
        State::Dollar | State::Math { .. } => Some(Class::Constant),
        _ => None,
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

//! HTML, with JavaScript in `<script>` and CSS in `<style>`. Also XML, which has CDATA
//! sections as well (ADR-0021).

use std::ops::Range;

use crate::words::is_word;
use crate::{Class, Sink, code, css, find};

/// What an element contains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    Html,
    Script,
    Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Text,
    /// `&amp;`
    Entity,
    /// After `<`.
    Open,
    /// After `</`.
    Close,
    /// The name of a start tag: how much of `script` or `style` it is so far.
    Name {
        content: Content,
        len: u8,
    },
    CloseName,
    /// Inside a tag. `value`: after an equals sign.
    Tag {
        content: Content,
        value: bool,
    },
    Attribute(Content),
    /// Without quotes.
    Value(Content),
    Quoted {
        content: Content,
        quote: u8,
    },
    /// After `<!`, with the dashes that followed.
    Declaration {
        dashes: u8,
    },
    Comment {
        dashes: u8,
    },
    /// `<![CDATA[`, with the `]` that may end it.
    CData {
        brackets: u8,
    },
    Doctype,
    Script(Inside<code::State>),
    Style(Inside<css::State>),
}

/// The state of another language, and how much of the end tag has been seen since. What
/// has been seen is not in the state, because it can turn out to be code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inside<T> {
    state: T,
    seen: u8,
}

const SCRIPT_END: &[u8] = b"</script";
const STYLE_END: &[u8] = b"</style";

impl State {
    pub const START: Self = Self::Text;
}

fn is_name(b: u8) -> bool {
    is_word(b) || matches!(b, b'-' | b':' | b'.' | b'@')
}

/// The state after the `>` of a start tag.
fn enter(content: Content) -> State {
    match content {
        Content::Html => State::Text,
        Content::Script => State::Script(Inside {
            state: code::State::START,
            seen: 0,
        }),
        Content::Style => State::Style(Inside {
            state: css::State::START,
            seen: 0,
        }),
    }
}

/// Whether the name of a start tag can still be one of the two special ones.
fn name_step(content: Content, len: u8, b: u8) -> (Content, u8) {
    let b = b.to_ascii_lowercase();
    let at = usize::from(len);
    let is = |name: &[u8]| name.get(at) == Some(&b);
    match content {
        // Both start with an S, so the first letter decides nothing.
        Content::Html if len == 0 && b == b's' => (Content::Html, 1),
        Content::Html if len == 1 && b == b'c' => (Content::Script, 2),
        Content::Html if len == 1 && b == b't' => (Content::Style, 2),
        Content::Script if is(b"script") => (content, len + 1),
        Content::Style if is(b"style") => (content, len + 1),
        _ => (Content::Html, u8::MAX),
    }
}

fn special(content: Content, len: u8) -> Content {
    match (content, len) {
        (Content::Script, 6) | (Content::Style, 5) => content,
        _ => Content::Html,
    }
}

/// Moves the tokens of a part to where the part is, which can start before the text.
pub struct Shifted<'a, S> {
    pub sink: &'a mut S,
    pub by: isize,
}

impl<S: Sink> Sink for Shifted<'_, S> {
    const WANTS_TOKENS: bool = S::WANTS_TOKENS;
    fn token(&mut self, range: Range<usize>, class: Class) {
        let shift = |at: usize| at.saturating_add_signed(self.by);
        self.sink.token(shift(range.start)..shift(range.end), class);
    }
}

/// Lexes code until its end tag. Returns where it ends and the state there, or `None` as
/// the state if the end tag has come.
fn run_inside<T: Copy, S: Sink>(
    mut inside: Inside<T>,
    end: &[u8],
    bytes: &[u8],
    from: usize,
    sink: &mut S,
    run: impl Fn(T, &[u8], &mut Shifted<'_, S>) -> T,
) -> (usize, Option<Inside<T>>) {
    let mut at = from;
    let mut lex = |state, part: &[u8], by: isize| run(state, part, &mut Shifted { sink, by });
    while at < bytes.len() {
        if inside.seen == 0 {
            let len = find(&bytes[at..], |b| b == b'<').unwrap_or(bytes.len() - at);
            if len > 0 {
                inside.state = lex(inside.state, &bytes[at..at + len], at as isize);
            }
            at += len;
            if at < bytes.len() {
                inside.seen = 1;
                at += 1;
            }
            continue;
        }
        let seen = usize::from(inside.seen);
        if bytes[at].to_ascii_lowercase() == end[seen] {
            at += 1;
            inside.seen += 1;
            if seen + 1 == end.len() {
                return (at, None);
            }
        } else {
            // It was code, always lexed in the same letters.
            inside.state = lex(inside.state, &end[..seen], at as isize - seen as isize);
            inside.seen = 0;
        }
    }
    let seen = usize::from(inside.seen);
    if seen > 0 {
        lex(inside.state, &end[..seen], at as isize - seen as isize);
    }
    (at, Some(inside))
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
                let Some(len) = find(&bytes[at..], |b| b == b'<' || b == b'&') else {
                    start = bytes.len();
                    break;
                };
                start = at + len;
                at = start + 1;
                state = match bytes[start] {
                    b'<' => State::Open,
                    _ => State::Entity,
                };
            }
            State::Entity => {
                let part = |b: &u8| b.is_ascii_alphanumeric() || *b == b'#';
                let Some(len) = bytes[at..].iter().position(|b| !part(b)) else {
                    break;
                };
                at += len;
                if bytes[at] == b';' {
                    at += 1;
                    sink.token(start..at, Class::Constant);
                }
                state = State::Text;
            }
            State::Open => {
                state = match b {
                    b'!' => State::Declaration { dashes: 0 },
                    b'/' => State::Close,
                    b'?' => State::Doctype,
                    _ if b.is_ascii_alphabetic() => {
                        sink.token(start..at, Class::Punctuation);
                        start = at;
                        state = State::Name {
                            content: Content::Html,
                            len: 0,
                        };
                        continue;
                    }
                    // A lone `<` in the text.
                    _ => {
                        state = State::Text;
                        continue;
                    }
                };
                at += 1;
            }
            State::Close => {
                sink.token(start..at, Class::Punctuation);
                start = at;
                state = State::CloseName;
            }
            State::Name { content, len } if is_name(b) => {
                let (content, len) = name_step(content, len, b);
                state = State::Name { content, len };
                at += 1;
            }
            State::Name { content, len } => {
                sink.token(start..at, Class::Keyword);
                state = State::Tag {
                    content: special(content, len),
                    value: false,
                };
            }
            State::CloseName if is_name(b) => at += 1,
            State::CloseName => {
                sink.token(start..at, Class::Keyword);
                state = State::Tag {
                    content: Content::Html,
                    value: false,
                };
            }
            State::Tag { content, value } => {
                start = at;
                at += 1;
                match b {
                    b' ' | b'\t' | b'\r' | b'\n' => {}
                    b'>' => {
                        sink.token(start..at, Class::Punctuation);
                        state = enter(content);
                    }
                    b'=' => {
                        sink.token(start..at, Class::Punctuation);
                        let value = true;
                        state = State::Tag { content, value };
                    }
                    b'"' | b'\'' => state = State::Quoted { content, quote: b },
                    _ if value => state = State::Value(content),
                    // `<br/>` has no content.
                    b'/' => {
                        sink.token(start..at, Class::Punctuation);
                    }
                    _ => state = State::Attribute(content),
                }
            }
            State::Attribute(content) | State::Value(content) => {
                let value = matches!(state, State::Value(_));
                let ends = |b: &u8| {
                    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'>')
                        || (!value && matches!(b, b'=' | b'/' | b'"' | b'\''))
                };
                let Some(len) = bytes[at..].iter().position(ends) else {
                    break;
                };
                at += len;
                sink.token(start..at, if value { Class::String } else { Class::Key });
                let value = false;
                state = State::Tag { content, value };
            }
            State::Quoted { content, quote } => {
                let Some(len) = find(&bytes[at..], |b| b == quote) else {
                    break;
                };
                at += len + 1;
                sink.token(start..at, Class::String);
                let value = false;
                state = State::Tag { content, value };
            }
            State::Declaration { dashes } => {
                state = match (dashes, b) {
                    (0, b'-') => State::Declaration { dashes: 1 },
                    (1, b'-') => State::Comment { dashes: 0 },
                    (0, b'[') => State::CData { brackets: 0 },
                    _ => {
                        state = State::Doctype;
                        continue;
                    }
                };
                at += 1;
            }
            State::Comment { dashes } => {
                at += 1;
                match b {
                    b'>' if dashes >= 2 => {
                        sink.token(start..at, Class::Comment);
                        state = State::Text;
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
            State::CData { brackets } => {
                at += 1;
                state = match b {
                    b'>' if brackets >= 2 => {
                        sink.token(start..at, Class::String);
                        State::Text
                    }
                    b']' => State::CData {
                        brackets: (brackets + 1).min(2),
                    },
                    _ => {
                        at += find(&bytes[at..], |b| b == b']').unwrap_or(bytes.len() - at);
                        State::CData { brackets: 0 }
                    }
                };
            }
            State::Doctype => {
                let Some(len) = find(&bytes[at..], |b| b == b'>') else {
                    break;
                };
                at += len + 1;
                sink.token(start..at, Class::Comment);
                state = State::Text;
            }
            State::Script(inside) => {
                let run = |s, part: &[u8], sink: &mut Shifted<'_, S>| {
                    code::run(&code::JAVASCRIPT, s, part, sink)
                };
                let (end, inside) = run_inside(inside, SCRIPT_END, bytes, at, sink, run);
                at = end;
                state = inside.map_or_else(
                    || end_tag(&mut start, at, SCRIPT_END.len(), sink),
                    State::Script,
                );
            }
            State::Style(inside) => {
                let run = |s, part: &[u8], sink: &mut Shifted<'_, S>| css::run(s, part, sink);
                let (end, inside) = run_inside(inside, STYLE_END, bytes, at, sink, run);
                at = end;
                state = inside.map_or_else(
                    || end_tag(&mut start, at, STYLE_END.len(), sink),
                    State::Style,
                );
            }
        }
    }
    let class = match state {
        State::Text | State::Tag { .. } | State::Script(_) | State::Style(_) => None,
        State::Entity => Some(Class::Constant),
        State::Open | State::Close => Some(Class::Punctuation),
        State::Name { .. } | State::CloseName => Some(Class::Keyword),
        State::Attribute(_) => Some(Class::Key),
        State::Value(_) | State::Quoted { .. } | State::CData { .. } => Some(Class::String),
        State::Declaration { .. } | State::Comment { .. } | State::Doctype => Some(Class::Comment),
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

/// The end tag up to `at` has come. Its name may go on.
fn end_tag(start: &mut usize, at: usize, len: usize, sink: &mut impl Sink) -> State {
    let name = (at + 2).saturating_sub(len);
    sink.token(at.saturating_sub(len)..name, Class::Punctuation);
    *start = name;
    State::CloseName
}

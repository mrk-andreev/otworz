//! CSS. Known limit: directly inside `@media` and the like, and in nested rules, an
//! element such as `a` gets the colour of a property.

use crate::words::is_word;
use crate::{Class, Sink, find};

/// What a word is, by the place it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Selector,
    /// After `.` or `#` in a selector.
    Name,
    /// After `:` in a selector.
    Pseudo,
    Property,
    Value,
    /// After `#` in a value.
    Color,
    /// After `@` or `!`.
    Keyword,
    /// The rest of a line such as `@media print`.
    AtRule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// `block`: inside braces.
    Between {
        place: Place,
        block: bool,
    },
    Word {
        place: Place,
        block: bool,
    },
    Number {
        place: Place,
        block: bool,
    },
    Slash {
        place: Place,
        block: bool,
    },
    Comment {
        place: Place,
        block: bool,
        star: bool,
    },
    String {
        place: Place,
        block: bool,
        quote: u8,
        escaped: bool,
    },
}

impl State {
    pub const START: Self = Self::Between {
        place: Place::Selector,
        block: false,
    };
}

fn is_name(b: u8) -> bool {
    is_word(b) || b == b'-'
}

fn class_of(place: Place) -> Option<Class> {
    match place {
        Place::Selector => Some(Class::Builtin),
        Place::Name => Some(Class::Definition),
        Place::Pseudo | Place::Keyword => Some(Class::Keyword),
        Place::Property => Some(Class::Key),
        Place::Color => Some(Class::Number),
        Place::Value | Place::AtRule => None,
    }
}

/// The place after a word or a symbol.
fn after(place: Place, block: bool, b: u8) -> (Place, bool) {
    let outer = matches!(place, Place::Selector | Place::Name | Place::Pseudo);
    match b {
        b'{' => (Place::Property, true),
        // Only one level is remembered, so this can be wrong after nested braces. The
        // next brace or semicolon puts it right.
        b'}' => (Place::Selector, false),
        b';' if block => (Place::Property, true),
        b';' => (Place::Selector, false),
        b'@' | b'!' => (Place::Keyword, block),
        b':' if outer => (Place::Pseudo, block),
        b':' if place == Place::Property => (Place::Value, block),
        b'.' if outer || place == Place::Property => (Place::Name, block),
        b'#' if outer || place == Place::Property => (Place::Name, block),
        b'#' if place == Place::Value => (Place::Color, block),
        _ => (settle(place), block),
    }
}

/// Where a name, a colour or a keyword was one word of something longer.
fn settle(place: Place) -> Place {
    match place {
        Place::Name | Place::Pseudo => Place::Selector,
        Place::Color => Place::Value,
        Place::Keyword => Place::AtRule,
        place => place,
    }
}

pub fn run(mut state: State, bytes: &[u8], sink: &mut impl Sink) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between { place, block } => {
                start = at;
                at += 1;
                match b {
                    b' ' | b'\t' | b'\r' | b'\n' => {}
                    b'"' | b'\'' => {
                        state = State::String {
                            place,
                            block,
                            quote: b,
                            escaped: false,
                        }
                    }
                    b'/' => state = State::Slash { place, block },
                    b'0'..=b'9' if matches!(place, Place::Value | Place::AtRule) => {
                        state = State::Number { place, block }
                    }
                    // A sign. Names can start with it as well, but have no colour here.
                    b'-' if matches!(place, Place::Value | Place::AtRule) => {
                        sink.token(start..at, Class::Punctuation);
                    }
                    _ if is_name(b) => state = State::Word { place, block },
                    _ => {
                        if b.is_ascii_punctuation() {
                            sink.token(start..at, Class::Punctuation);
                        }
                        let (place, block) = after(place, block, b);
                        state = State::Between { place, block };
                    }
                }
            }
            State::Word { place, block } | State::Number { place, block } => {
                let number = matches!(state, State::Number { .. });
                let inside = |b: &u8| is_name(*b) || (number && matches!(b, b'.' | b'%'));
                let len = bytes[at..].iter().position(|b| !inside(b));
                let Some(len) = len else {
                    break;
                };
                at += len;
                let class = if number {
                    Some(Class::Number)
                } else {
                    class_of(place)
                };
                if let Some(class) = class {
                    sink.token(start..at, class);
                }
                let place = settle(place);
                state = State::Between { place, block };
            }
            State::Slash { place, block } => {
                if b == b'*' {
                    at += 1;
                    state = State::Comment {
                        place,
                        block,
                        star: false,
                    };
                } else {
                    sink.token(start..at, Class::Punctuation);
                    state = State::Between { place, block };
                }
            }
            State::Comment { place, block, star } => {
                if star && b == b'/' {
                    at += 1;
                    sink.token(start..at, Class::Comment);
                    state = State::Between { place, block };
                    continue;
                }
                let len = find(&bytes[at..], |b| b == b'*');
                at += len.map_or(bytes.len() - at, |len| len + 1);
                state = State::Comment {
                    place,
                    block,
                    star: len.is_some(),
                };
            }
            State::String {
                place,
                block,
                quote,
                escaped,
            } => {
                let inside = |escaped| State::String {
                    place,
                    block,
                    quote,
                    escaped,
                };
                if escaped {
                    state = inside(b == b'\r');
                    at += 1;
                    continue;
                }
                let special = |b| b == quote || b == b'\\' || b == b'\n';
                let Some(len) = find(&bytes[at..], special) else {
                    break;
                };
                at += len;
                if bytes[at] == b'\\' {
                    state = inside(true);
                    at += 1;
                } else {
                    at += usize::from(bytes[at] == quote);
                    sink.token(start..at, Class::String);
                    state = State::Between { place, block };
                }
            }
        }
    }
    let class = match state {
        State::Between { .. } => None,
        State::Word { place, .. } => class_of(place),
        State::Number { .. } => Some(Class::Number),
        State::Slash { .. } => Some(Class::Punctuation),
        State::Comment { .. } => Some(Class::Comment),
        State::String { .. } => Some(Class::String),
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

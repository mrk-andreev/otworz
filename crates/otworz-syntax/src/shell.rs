//! Shell scripts (sh, bash, zsh). Keywords count only where a command can start.
//!
//! Known limits: a string is one token, also where it contains `$(...)`, in which strings
//! are followed one level deep. Of several
//! here-documents on one line, all get the colour until the end of the last one.

use crate::words::{Hash, NO_HASH, Prefix, Words, hash, is_word, word_len};
use crate::{Class, Sink, find};

/// What the next word is.
const PLACE: u8 = 0b11;
const COMMAND: u8 = 0;
const ARGUMENT: u8 = 1;
/// After `for` and `case`, until `in`.
const SUBJECT: u8 = 2;
/// After `function`.
const NAME: u8 = 3;

/// Between words, so a word or a comment can start here.
const WORD_START: u8 = 1 << 2;
/// `<<-`: the end of the here-document can be indented with tabs.
const TABS: u8 = 1 << 3;
/// Inside `((...))`, where `<<` is a shift.
const ARITHMETIC: u8 = 1 << 4;
/// Right after an opening, or a closing parenthesis.
const OPENED: u8 = 1 << 5;
const CLOSED: u8 = 1 << 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    flags: u8,
    /// Stands for the end of the here-document that starts on the next line, if any.
    end: Hash,
}

impl Context {
    fn has(self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    fn place(self) -> u8 {
        self.flags & PLACE
    }

    fn at(self, place: u8, flags: u8) -> Self {
        let kept = self.flags & (TABS | ARITHMETIC);
        let flags = kept | place | flags;
        Self { flags, ..self }
    }

    /// After a string or a variable. It is the command if it is where one can start.
    fn after_part(self) -> Self {
        let command = self.place() == COMMAND && self.has(WORD_START);
        self.at(if command { ARGUMENT } else { self.place() }, 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Between(Context),
    Word(Context, Prefix),
    Escaped(Context),
    Comment(Context),
    /// In single quotes.
    Single(Context),
    /// In double quotes, or `$'...'`.
    Quoted {
        context: Context,
        quote: u8,
        escaped: bool,
    },
    /// After a dollar sign in double quotes.
    QuotedDollar(Context),
    /// `$(...)` in double quotes, where quotes do not end the outer string.
    Command {
        context: Context,
        depth: u8,
        within: Within,
    },
    Dollar(Context),
    Variable(Context),
    /// `${...}`
    Braces {
        context: Context,
        depth: u8,
    },
    Less(Context),
    /// After `<<`.
    HereOperator(Context),
    /// The word that ends the here-document.
    HereWord(Context),
    Here {
        end: Hash,
        seen: Hash,
    },
    /// The same after `<<-`.
    HereTabs {
        end: Hash,
        seen: Hash,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Within {
    Code,
    Single,
    Double,
    /// After a backslash.
    EscapedCode,
    EscapedDouble,
}

impl State {
    pub const START: Self = Self::Between(Context {
        flags: COMMAND | WORD_START,
        end: NO_HASH,
    });
}

fn ends_word(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>'
    ) || matches!(b, b'"' | b'\'' | b'`' | b'$' | b'\\')
}

/// Whether the word that starts here can be in the list.
fn can_be_known(context: Context) -> bool {
    context.has(WORD_START) && context.place() != NAME
}

/// Whether `=` ends a name here.
fn can_assign(context: Context) -> bool {
    context.has(WORD_START) && context.place() == COMMAND
}

fn end_word(
    context: Context,
    entry: Option<&(&'static str, Class)>,
    assigned: bool,
) -> (Option<Class>, Context) {
    if !context.has(WORD_START) {
        return (None, context.at(context.place(), 0));
    }
    if assigned {
        return (Some(Class::Key), context.at(COMMAND, 0));
    }
    let entry = entry.filter(|_| can_be_known(context));
    match (context.place(), entry) {
        (NAME, _) => (Some(Class::Definition), context.at(COMMAND, 0)),
        (SUBJECT, Some(("in", class))) => (Some(*class), context.at(ARGUMENT, 0)),
        (SUBJECT, _) => (None, context.at(SUBJECT, 0)),
        // Closes a test. Other words of the list are ordinary arguments.
        (ARGUMENT, Some(("]" | "]]", class))) => (Some(*class), context.at(ARGUMENT, 0)),
        (COMMAND, Some((word, class))) => {
            let place = match *word {
                "for" | "case" | "select" => SUBJECT,
                "function" => NAME,
                "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{" | "time" => {
                    COMMAND
                }
                _ => ARGUMENT,
            };
            // Only in its place, see above.
            let class = (*word != "in").then_some(*class);
            (class, context.at(place, 0))
        }
        _ => (None, context.at(ARGUMENT, 0)),
    }
}

/// The state after a symbol, if it is one.
fn symbol(context: Context, b: u8) -> Context {
    let next = context.at(COMMAND, WORD_START);
    match b {
        b'(' if context.has(OPENED) => context.at(COMMAND, WORD_START | ARITHMETIC),
        b'(' => context.at(COMMAND, WORD_START | OPENED),
        b')' if context.has(CLOSED) => Context {
            flags: next.flags & !ARITHMETIC,
            ..next
        },
        b')' => context.at(COMMAND, WORD_START | CLOSED),
        b'>' => context.at(context.place(), WORD_START),
        _ => next,
    }
}

#[allow(clippy::too_many_lines)] // one arm for each state
pub fn run(mut state: State, bytes: &[u8], sink: &mut impl Sink) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between(context) => {
                start = at;
                at += 1;
                match b {
                    b' ' | b'\t' | b'\r' => {
                        state = State::Between(context.at(context.place(), WORD_START));
                    }
                    b'\n' if context.end != NO_HASH => {
                        let (end, seen) = (context.end, NO_HASH);
                        state = match context.has(TABS) {
                            true => State::HereTabs { end, seen },
                            false => State::Here { end, seen },
                        };
                        start = at;
                    }
                    b'\n' => state = State::START,
                    b'#' if context.has(WORD_START) => state = State::Comment(context),
                    b'\'' => state = State::Single(context),
                    b'"' => {
                        state = State::Quoted {
                            context,
                            quote: b,
                            escaped: false,
                        }
                    }
                    b'$' => state = State::Dollar(context),
                    b'\\' => state = State::Escaped(context),
                    b'<' => state = State::Less(context),
                    _ if ends_word(b) => {
                        sink.token(start..at, Class::Punctuation);
                        state = State::Between(symbol(context, b));
                    }
                    _ => {
                        at = start;
                        let prefix = match can_be_known(context) {
                            true => Prefix::EMPTY,
                            false => Prefix::UNKNOWN,
                        };
                        state = State::Word(context, prefix);
                    }
                }
            }
            State::Word(context, prefix) => {
                let assigns = can_assign(context);
                let ends = |b: &u8| ends_word(*b) || (*b == b'=' && assigns);
                let len = bytes[at..].iter().position(ends);
                let end = len.map_or(bytes.len(), |len| at + len);
                let prefix = match at == start && prefix == Prefix::EMPTY {
                    // The usual case, and faster than byte by byte.
                    true if end < bytes.len() => {
                        let word = &bytes[at..end];
                        let found = WORDS.find(word).map(|(word, _)| word.as_bytes());
                        match found {
                            Some(word) => Prefix::EMPTY.then(WORDS, word),
                            None => Prefix::UNKNOWN,
                        }
                    }
                    _ => prefix.then(WORDS, &bytes[at..end]),
                };
                at = end;
                if at == bytes.len() {
                    state = State::Word(context, prefix);
                    break;
                }
                let (class, next) = end_word(context, prefix.entry(WORDS), bytes[at] == b'=');
                if let Some(class) = class {
                    sink.token(start..at, class);
                }
                if bytes[at] == b'=' {
                    sink.token(at..at + 1, Class::Punctuation);
                    at += 1;
                }
                state = State::Between(next);
            }
            State::Escaped(context) => {
                at += 1;
                state = match b {
                    b'\r' => state,
                    // The line goes on.
                    b'\n' => State::Between(context),
                    _ => State::Between(context.after_part()),
                };
            }
            State::Comment(context) => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Comment);
                state = State::Between(context);
            }
            State::Single(context) => {
                let Some(len) = find(&bytes[at..], |b| b == b'\'') else {
                    break;
                };
                at += len + 1;
                sink.token(start..at, Class::String);
                state = State::Between(context.after_part());
            }
            State::Quoted {
                context,
                quote,
                escaped,
            } => {
                if escaped {
                    let escaped = false;
                    state = State::Quoted {
                        context,
                        quote,
                        escaped,
                    };
                    at += 1;
                    continue;
                }
                let dollar = |b| b == b'$' && quote == b'"';
                let special = |b| b == quote || b == b'\\' || dollar(b);
                let Some(len) = find(&bytes[at..], special) else {
                    break;
                };
                at += len + 1;
                if dollar(bytes[at - 1]) {
                    state = State::QuotedDollar(context);
                } else if bytes[at - 1] == b'\\' {
                    let escaped = true;
                    state = State::Quoted {
                        context,
                        quote,
                        escaped,
                    };
                } else {
                    sink.token(start..at, Class::String);
                    state = State::Between(context.after_part());
                }
            }
            State::QuotedDollar(context) if b == b'(' => {
                at += 1;
                state = State::Command {
                    context,
                    depth: 1,
                    within: Within::Code,
                };
            }
            State::QuotedDollar(context) => {
                state = State::Quoted {
                    context,
                    quote: b'"',
                    escaped: false,
                };
            }
            State::Command {
                context,
                depth,
                within,
            } => {
                at += 1;
                let mut depth = depth;
                let within = match (within, b) {
                    (Within::Code, b'\'') => Within::Single,
                    (Within::Code, b'"') => Within::Double,
                    (Within::Code, b'\\') => Within::EscapedCode,
                    (Within::Code, b'(') => {
                        depth = depth.saturating_add(1);
                        within
                    }
                    (Within::Code, b')') => {
                        depth -= 1;
                        within
                    }
                    (Within::Single, b'\'') | (Within::Double, b'"') => Within::Code,
                    (Within::Double, b'\\') => Within::EscapedDouble,
                    (Within::EscapedCode, _) => Within::Code,
                    (Within::EscapedDouble, _) => Within::Double,
                    _ => within,
                };
                state = State::Command {
                    context,
                    depth,
                    within,
                };
                if depth == 0 {
                    state = State::Quoted {
                        context,
                        quote: b'"',
                        escaped: false,
                    };
                }
            }
            State::Dollar(context) => {
                at += 1;
                match b {
                    b'(' => {
                        sink.token(start..at, Class::Punctuation);
                        // Not the second one of `((`.
                        let flags = context.flags & !OPENED;
                        state = State::Between(symbol(Context { flags, ..context }, b));
                    }
                    b'{' => state = State::Braces { context, depth: 1 },
                    b'\'' | b'"' => {
                        state = State::Quoted {
                            context,
                            quote: b,
                            escaped: false,
                        }
                    }
                    b'0'..=b'9' | b'#' | b'?' | b'@' | b'!' | b'$' | b'*' | b'-' => {
                        sink.token(start..at, Class::Key);
                        state = State::Between(context.after_part());
                    }
                    _ if is_word(b) => state = State::Variable(context),
                    _ => {
                        at -= 1;
                        state = State::Between(context.after_part());
                    }
                }
            }
            State::Variable(context) => {
                at += word_len(&bytes[at..]);
                if at < bytes.len() {
                    sink.token(start..at, Class::Key);
                    state = State::Between(context.after_part());
                }
            }
            State::Braces { context, depth } => {
                // It has no end in this line if there is a newline.
                let depth = match b {
                    b'{' => depth.saturating_add(1),
                    b'}' => depth - 1,
                    b'\n' => 0,
                    _ => depth,
                };
                at += usize::from(b != b'\n');
                state = State::Braces { context, depth };
                if depth == 0 {
                    sink.token(start..at, Class::Key);
                    state = State::Between(context.after_part());
                }
            }
            State::Less(context) => {
                if b == b'<' && !context.has(ARITHMETIC) {
                    at += 1;
                    state = State::HereOperator(context);
                } else {
                    sink.token(start..at, Class::Punctuation);
                    state = State::Between(context.at(context.place(), WORD_START));
                }
            }
            State::HereOperator(context) => {
                let place = context.place();
                match b {
                    b'-' if !context.has(TABS) => {
                        let flags = context.flags | TABS;
                        state = State::HereOperator(Context { flags, ..context });
                        at += 1;
                    }
                    b' ' | b'\t' => at += 1,
                    _ if is_word(b) && !b.is_ascii_digit() || matches!(b, b'\'' | b'"' | b'\\') => {
                        sink.token(start..at, Class::Punctuation);
                        start = at;
                        let end = NO_HASH;
                        state = State::HereWord(Context { end, ..context });
                    }
                    // `<<<` gives a string, and the rest is no here-document either.
                    _ => {
                        at += usize::from(b == b'<');
                        sink.token(start..at, Class::Punctuation);
                        let flags = context.flags & !TABS;
                        let context = Context { flags, ..context };
                        state = State::Between(context.at(place, WORD_START));
                    }
                }
            }
            State::HereWord(context) => match b {
                b'\'' | b'"' | b'\\' => at += 1,
                _ if ends_word(b) => {
                    sink.token(start..at, Class::String);
                    state = State::Between(context.at(context.place(), 0));
                }
                _ => {
                    at += 1;
                    let end = hash(context.end, b);
                    state = State::HereWord(Context { end, ..context });
                }
            },
            State::Here { end, seen } | State::HereTabs { end, seen } => {
                let tabs = matches!(state, State::HereTabs { .. });
                let len = find(&bytes[at..], |b| b == b'\n');
                let line = &bytes[at..len.map_or(bytes.len(), |len| at + len)];
                let seen = line.iter().fold(seen, |seen, b| match b {
                    b'\r' => seen,
                    b'\t' if tabs && seen == NO_HASH => seen,
                    _ => hash(seen, *b),
                });
                at += line.len();
                if at == bytes.len() {
                    state = match tabs {
                        true => State::HereTabs { end, seen },
                        false => State::Here { end, seen },
                    };
                } else if seen == end {
                    sink.token(start..at, Class::String);
                    state = State::START;
                } else {
                    at += 1;
                    let seen = NO_HASH;
                    state = match tabs {
                        true => State::HereTabs { end, seen },
                        false => State::Here { end, seen },
                    };
                }
            }
        }
    }
    let class = match state {
        State::Between(_) | State::Escaped(_) | State::Dollar(_) => None,
        State::Word(context, prefix) => end_word(context, prefix.entry(WORDS), false).0,
        State::Comment(_) => Some(Class::Comment),
        State::Single(_)
        | State::Quoted { .. }
        | State::QuotedDollar(_)
        | State::Command { .. }
        | State::HereWord(_) => Some(Class::String),
        State::Variable(_) | State::Braces { .. } => Some(Class::Key),
        State::Less(_) | State::HereOperator(_) => Some(Class::Punctuation),
        State::Here { .. } | State::HereTabs { .. } => Some(Class::String),
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

/// Sorted.
pub const WORDS: &Words = &Words::new(&[
    ("!", Class::Keyword),
    (".", Class::Builtin),
    (":", Class::Builtin),
    ("[", Class::Builtin),
    ("[[", Class::Keyword),
    ("]", Class::Builtin),
    ("]]", Class::Keyword),
    ("alias", Class::Builtin),
    ("bg", Class::Builtin),
    ("break", Class::Builtin),
    ("builtin", Class::Builtin),
    ("case", Class::Keyword),
    ("cd", Class::Builtin),
    ("command", Class::Builtin),
    ("continue", Class::Builtin),
    ("declare", Class::Builtin),
    ("dirs", Class::Builtin),
    ("disown", Class::Builtin),
    ("do", Class::Keyword),
    ("done", Class::Keyword),
    ("echo", Class::Builtin),
    ("elif", Class::Keyword),
    ("else", Class::Keyword),
    ("enable", Class::Builtin),
    ("esac", Class::Keyword),
    ("eval", Class::Builtin),
    ("exec", Class::Builtin),
    ("exit", Class::Builtin),
    ("export", Class::Builtin),
    ("false", Class::Constant),
    ("fg", Class::Builtin),
    ("fi", Class::Keyword),
    ("for", Class::Keyword),
    ("function", Class::Keyword),
    ("getopts", Class::Builtin),
    ("hash", Class::Builtin),
    ("if", Class::Keyword),
    ("in", Class::Keyword),
    ("jobs", Class::Builtin),
    ("let", Class::Builtin),
    ("local", Class::Builtin),
    ("popd", Class::Builtin),
    ("printf", Class::Builtin),
    ("pushd", Class::Builtin),
    ("pwd", Class::Builtin),
    ("read", Class::Builtin),
    ("readonly", Class::Builtin),
    ("return", Class::Builtin),
    ("select", Class::Keyword),
    ("set", Class::Builtin),
    ("shift", Class::Builtin),
    ("shopt", Class::Builtin),
    ("source", Class::Builtin),
    ("test", Class::Builtin),
    ("then", Class::Keyword),
    ("time", Class::Keyword),
    ("times", Class::Builtin),
    ("trap", Class::Builtin),
    ("true", Class::Constant),
    ("type", Class::Builtin),
    ("typeset", Class::Builtin),
    ("ulimit", Class::Builtin),
    ("umask", Class::Builtin),
    ("unalias", Class::Builtin),
    ("unset", Class::Builtin),
    ("until", Class::Keyword),
    ("wait", Class::Builtin),
    ("while", Class::Keyword),
    ("{", Class::Keyword),
    ("}", Class::Keyword),
]);

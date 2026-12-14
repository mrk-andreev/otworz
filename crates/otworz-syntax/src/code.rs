//! Languages with C-like tokens: C, C++, C#, Java, JavaScript and TypeScript.
//!
//! Known limits: an interpolated C# string is one token, also where it contains
//! expressions. The text between JSX tags is taken for code, so an apostrophe in it
//! starts a string, at most until the end of the line. After `)` a slash is always a
//! division. Template strings are followed four levels deep.

mod lists;

pub use lists::{C, CPP, CSHARP, JAVA, JAVASCRIPT, TYPESCRIPT};

use crate::words::{Hash, NO_HASH, Prefix, Words, hash, is_word};
use crate::{Class, Sink, find};

/// What differs between the languages.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent features
pub struct Rules {
    /// `String` marks the prefixes of string literals.
    pub words: &'static Words,
    /// Keywords that are ordinary names unless a word, a string or a brace
    /// follows on the line.
    pub soft: &'static [&'static str],
    /// The word after these is the name of something new.
    pub defining: &'static [&'static str],
    /// `#include` and the like, and lines that a backslash continues.
    pub preprocessor: bool,
    /// `#` starts a directive in C#, but a backslash does not continue the line.
    pub directives: bool,
    /// `R"x(...)x"` and `1'000`.
    pub cpp: bool,
    /// `@"..."` and `"""..."""` with any number of quotes.
    pub csharp: bool,
    /// `"""..."""` with escapes.
    pub text_blocks: bool,
    /// `@Name` is an annotation.
    pub annotations: bool,
    /// Template strings, regular expressions, and `$` in names.
    pub javascript: bool,
    /// `$` in names.
    pub dollar_names: bool,
}

// What is known about the code before a byte.
/// The last token was a value, so a slash divides.
const VALUE: u8 = 1;
/// The next word is the name in a definition.
const DEFINES: u8 = 1 << 1;
/// Nothing but spaces since the start of the line.
const LINE_START: u8 = 1 << 2;
/// `<` starts a file name.
const INCLUDE: u8 = 1 << 3;
/// After a dot, where keywords are ordinary names.
const MEMBER: u8 = 1 << 4;
/// After two dots or more.
const DOTS: u8 = 1 << 5;
/// After the `#` of a directive.
const DIRECTIVE: u8 = 1 << 6;
/// After `@`.
const AT: u8 = 1 << 7;

/// Levels of `${...}` in template strings.
type Nest = [u8; 3];

/// `nest` has the number of open braces in each level of `${...}`, the outermost first.
/// Zero means that there is no such level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    flags: u8,
    nest: Nest,
}

impl Context {
    fn has(self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    fn with(self, flags: u8) -> Self {
        Self { flags, ..self }
    }

    fn level(&mut self) -> Option<&mut u8> {
        self.nest.iter_mut().rev().find(|n| **n > 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Between(Context),
    Word(Context, Prefix),
    /// `last` is the previous byte, for `1e-5`.
    Number {
        context: Context,
        hex: bool,
        last: u8,
    },
    /// Starts a comment, starts a regular expression, or divides.
    Slash(Context),
    LineComment {
        context: Context,
        escaped: bool,
    },
    BlockComment {
        context: Context,
        star: bool,
    },
    /// Ends with the line, unless the newline is escaped.
    String {
        nest: Nest,
        quote: u8,
        escaped: bool,
    },
    Regex {
        nest: Nest,
        in_class: bool,
        escaped: bool,
    },
    Template {
        nest: Nest,
        escaped: bool,
        dollar: bool,
    },
    /// Quotes that may start a long string.
    Opening(u8),
    /// Java. Has seen `quotes` of the three that end it.
    TextBlock {
        quotes: u8,
        escaped: bool,
    },
    /// C#. Ends with as many quotes as it started with.
    RawQuotes {
        count: u8,
        quotes: u8,
    },
    /// C#. `quote`: the last byte was a quote, which ends it unless another one follows.
    Verbatim {
        quote: bool,
    },
    /// C++, before the opening parenthesis.
    RawOpening(Hash),
    Raw(Hash),
    /// C++, after a closing parenthesis.
    RawClosing {
        end: Hash,
        seen: Hash,
    },
}

const NO_NEST: Nest = [0; 3];

impl State {
    pub const START: Self = Self::Between(Context {
        flags: LINE_START,
        nest: NO_NEST,
    });

    /// Nothing but spaces since the start of a line, outside strings and comments.
    pub fn is_at_line_start(self) -> bool {
        matches!(self, Self::Between(context) if context.has(LINE_START))
    }
}

fn after_value(nest: Nest) -> State {
    State::Between(Context { flags: VALUE, nest })
}

impl Rules {
    fn is_name(&self, b: u8) -> bool {
        is_word(b) || (b == b'$' && self.dollar_names)
    }

    fn name_len(&self, bytes: &[u8]) -> usize {
        let end = bytes.iter().position(|b| !self.is_name(*b));
        end.unwrap_or(bytes.len())
    }

    /// The class of a word, and what is known after it. `rest` is what follows.
    fn word(
        &self,
        context: Context,
        entry: Option<&(&'static str, Class)>,
        rest: &[u8],
    ) -> (Option<Class>, Context) {
        let plain = (None, context.with(VALUE));
        if context.has(DIRECTIVE) && !self.javascript {
            let include = entry.is_some_and(|(word, _)| *word == "include");
            let flags = if include { INCLUDE } else { 0 };
            return (Some(Class::Keyword), context.with(flags));
        }
        if context.has(AT) {
            // `@class` is an ordinary name in C#.
            return match self.annotations {
                true => {
                    let defines = entry.is_some_and(|(word, _)| *word == "interface");
                    let flags = if defines { DEFINES } else { 0 };
                    (Some(Class::Builtin), context.with(flags))
                }
                false => plain,
            };
        }
        if context.has(MEMBER) {
            return plain;
        }
        let Some((word, class)) = entry.filter(|(_, class)| *class != Class::String) else {
            return match context.has(DEFINES) {
                true => (Some(Class::Definition), context.with(VALUE)),
                false => plain,
            };
        };
        // The state must not depend on what follows, so only the class does.
        let soft = self.soft.contains(word);
        let is_name = soft && {
            let next = rest.iter().find(|b| !matches!(b, b' ' | b'\t'));
            // Quotes are for `from "module"`.
            let brace = !context.has(DEFINES); // `import type {`
            !next.is_some_and(|b| match b {
                b'"' | b'\'' => true,
                b'{' => brace,
                _ => self.is_name(*b),
            })
        };
        let flags = if self.defining.contains(word) {
            DEFINES
        } else if *class == Class::Keyword && !soft {
            0
        } else {
            VALUE
        };
        let class = match is_name {
            true => context.has(DEFINES).then_some(Class::Definition),
            false if context.has(DEFINES) && *class == Class::Builtin => Some(Class::Definition),
            false => Some(*class),
        };
        (class, context.with(flags))
    }

    /// The state after an opening quote.
    fn open_string(&self, context: Context, quote: u8) -> State {
        if quote == b'"' && self.csharp && context.has(AT) {
            State::Verbatim { quote: false }
        } else if quote == b'"' && (self.csharp || self.text_blocks) {
            State::Opening(1)
        } else {
            State::String {
                nest: context.nest,
                quote,
                escaped: false,
            }
        }
    }

    /// The state after a string prefix and its quote.
    fn open_prefixed(&self, context: Context, prefix: &str, quote: u8) -> State {
        if quote == b'"' && prefix.ends_with('R') {
            State::RawOpening(NO_HASH)
        } else {
            self.open_string(context, quote)
        }
    }

    /// A byte that is a token by itself.
    fn punctuation(&self, context: Context, b: u8) -> (Class, State) {
        let mut next = context.with(0);
        let mut class = Class::Punctuation;
        match b {
            b')' | b']' => next.flags = VALUE,
            b'.' if context.has(MEMBER | DOTS) => next.flags = DOTS,
            b'.' => next.flags = MEMBER,
            b'*' => next.flags = context.flags & DEFINES, // function* name
            b'#' if context.has(LINE_START) && (self.preprocessor || self.directives) => {
                next.flags = DIRECTIVE;
                class = Class::Keyword;
            }
            // `#!/usr/bin/env node`
            b'#' if context.has(LINE_START) && self.javascript => next.flags = DIRECTIVE,
            b'!' if context.has(DIRECTIVE) && self.javascript => {
                let state = State::LineComment {
                    context: next,
                    escaped: false,
                };
                return (Class::Comment, state);
            }
            b'@' => {
                next.flags = AT;
                if self.annotations {
                    class = Class::Builtin;
                }
            }
            b'$' if self.csharp => next.flags = context.flags & AT,
            b'{' => {
                if let Some(open) = next.level() {
                    *open = open.saturating_add(1);
                }
            }
            b'}' => match next.level() {
                Some(open) if *open == 1 => {
                    *open = 0;
                    let state = State::Template {
                        nest: next.nest,
                        escaped: false,
                        dollar: false,
                    };
                    return (class, state);
                }
                Some(open) => *open -= 1,
                None => {}
            },
            _ => {}
        }
        (class, State::Between(next))
    }
}

#[allow(clippy::too_many_lines)] // one arm for each state
pub fn run<S: Sink>(rules: &Rules, mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between(context) => {
                start = at;
                match b {
                    // Often many of them.
                    b' ' => {
                        while bytes.get(at + 1) == Some(&b' ') {
                            at += 1;
                        }
                    }
                    b'\t' | b'\r' => {}
                    b'\n' => {
                        let keep = context.flags & (VALUE | DEFINES | MEMBER);
                        state = State::Between(context.with(keep | LINE_START));
                    }
                    b'"' | b'\'' => state = rules.open_string(context, b),
                    b'`' if rules.javascript => {
                        state = State::Template {
                            nest: context.nest,
                            escaped: false,
                            dollar: false,
                        }
                    }
                    b'/' => state = State::Slash(context),
                    b'<' if context.has(INCLUDE) => {
                        state = State::String {
                            nest: context.nest,
                            quote: b'>',
                            escaped: false,
                        }
                    }
                    b'0'..=b'9' => {
                        state = State::Number {
                            context,
                            hex: false,
                            last: b,
                        }
                    }
                    _ if rules.is_name(b) => {
                        let len = rules.name_len(&bytes[at..]);
                        let word = &bytes[at..at + len];
                        at += len;
                        if at == bytes.len() {
                            state = State::Word(context, Prefix::EMPTY.then(rules.words, word));
                            break;
                        }
                        let entry = rules.words.find(word);
                        state = end_word(rules, context, entry, start, &mut at, bytes, sink);
                        continue;
                    }
                    _ => {
                        let (class, next) = rules.punctuation(context, b);
                        if b.is_ascii_punctuation() {
                            sink.token(at..at + 1, class);
                        }
                        state = next;
                        start = at + 1;
                    }
                }
                at += 1;
            }
            State::Word(context, prefix) => {
                // It started before `bytes`.
                let len = rules.name_len(&bytes[at..]);
                let prefix = prefix.then(rules.words, &bytes[at..at + len]);
                at += len;
                if at == bytes.len() {
                    state = State::Word(context, prefix);
                    break;
                }
                let entry = prefix.entry(rules.words);
                state = end_word(rules, context, entry, start, &mut at, bytes, sink);
            }
            State::Number { context, hex, last } => {
                let sign = matches!(b, b'+' | b'-') && matches!(last, b'e' | b'E') && !hex;
                let separator = b == b'\'' && rules.cpp;
                if is_word(b) || b == b'.' || sign || separator {
                    let hex = hex || (last == b'0' && matches!(b, b'x' | b'X'));
                    state = State::Number {
                        context,
                        hex,
                        last: b,
                    };
                    at += 1;
                } else {
                    sink.token(start..at, Class::Number);
                    state = State::Between(context.with(VALUE));
                }
            }
            State::Slash(context) => match b {
                b'/' => {
                    state = State::LineComment {
                        context,
                        escaped: false,
                    };
                    at += 1;
                }
                b'*' => {
                    state = State::BlockComment {
                        context,
                        star: false,
                    };
                    at += 1;
                }
                _ if starts_regex(rules, context) => {
                    state = State::Regex {
                        nest: context.nest,
                        in_class: false,
                        escaped: false,
                    };
                }
                _ => {
                    sink.token(start..at, Class::Punctuation);
                    state = State::Between(context.with(0));
                }
            },
            State::LineComment { context, escaped } => {
                if escaped {
                    // The newline of a CRLF is escaped as well.
                    let escaped = b == b'\r';
                    state = State::LineComment { context, escaped };
                    at += 1;
                    continue;
                }
                let end = |b| b == b'\n' || (b == b'\\' && rules.preprocessor);
                let Some(len) = find(&bytes[at..], end) else {
                    break;
                };
                at += len;
                if bytes[at] == b'\\' {
                    let escaped = true;
                    state = State::LineComment { context, escaped };
                    at += 1;
                } else {
                    sink.token(start..at, Class::Comment);
                    state = State::Between(context);
                }
            }
            State::BlockComment { context, star } => {
                if star && b == b'/' {
                    at += 1;
                    sink.token(start..at, Class::Comment);
                    state = State::Between(context);
                    continue;
                }
                let len = find(&bytes[at..], |b| b == b'*');
                at += len.map_or(bytes.len() - at, |len| len + 1);
                state = State::BlockComment {
                    context,
                    star: len.is_some(),
                };
            }
            State::String {
                nest,
                quote,
                escaped,
            } => {
                if escaped {
                    let escaped = b == b'\r';
                    state = State::String {
                        nest,
                        quote,
                        escaped,
                    };
                    at += 1;
                    continue;
                }
                let special = |b| b == quote || b == b'\\' || b == b'\n';
                let Some(len) = find(&bytes[at..], special) else {
                    break;
                };
                at += len;
                if bytes[at] == b'\\' && quote != b'>' {
                    let escaped = true;
                    state = State::String {
                        nest,
                        quote,
                        escaped,
                    };
                    at += 1;
                } else if bytes[at] == b'\\' {
                    at += 1;
                } else {
                    at += usize::from(bytes[at] == quote);
                    sink.token(start..at, Class::String);
                    state = after_value(nest);
                }
            }
            State::Regex {
                nest,
                in_class,
                escaped,
            } => {
                let inside = |in_class, escaped| State::Regex {
                    nest,
                    in_class,
                    escaped,
                };
                match b {
                    b'\n' => {
                        sink.token(start..at, Class::String); // it was none
                        state = after_value(nest);
                        continue;
                    }
                    _ if escaped => state = inside(in_class, false),
                    b'\\' => state = inside(in_class, true),
                    b'[' => state = inside(true, false),
                    b']' => state = inside(false, false),
                    b'/' if !in_class => {
                        sink.token(start..at + 1, Class::String);
                        state = after_value(nest);
                    }
                    _ => {}
                }
                at += 1;
            }
            State::Template {
                mut nest,
                escaped,
                dollar,
            } => {
                let free = nest.iter().position(|n| *n == 0);
                if let (true, b'{', Some(level)) = (dollar, b, free) {
                    let dollar = at.saturating_sub(1).max(start);
                    sink.token(start..dollar, Class::String);
                    at += 1;
                    sink.token(dollar..at, Class::Punctuation);
                    nest[level] = 1;
                    state = State::Between(Context { flags: 0, nest });
                    continue;
                }
                let inside = |escaped, dollar| State::Template {
                    nest,
                    escaped,
                    dollar,
                };
                if escaped {
                    state = inside(false, false);
                    at += 1;
                    continue;
                }
                state = inside(false, false);
                let Some(len) = find(&bytes[at..], |b| matches!(b, b'`' | b'\\' | b'$')) else {
                    at = bytes.len();
                    continue;
                };
                at += len + 1;
                match bytes[at - 1] {
                    b'\\' => state = inside(true, false),
                    b'$' => state = inside(false, true),
                    _ => {
                        sink.token(start..at, Class::String);
                        state = after_value(nest);
                    }
                }
            }
            State::Opening(count) => {
                if b == b'"' && (rules.csharp || count < 3) {
                    at += 1;
                    state = State::Opening(count.saturating_add(1));
                    if rules.text_blocks && count == 2 {
                        state = State::TextBlock {
                            quotes: 0,
                            escaped: false,
                        };
                    }
                } else if count == 2 {
                    sink.token(start..at, Class::String); // it was the empty string
                    state = after_value(NO_NEST);
                } else if count == 1 {
                    state = State::String {
                        nest: NO_NEST,
                        quote: b'"',
                        escaped: false,
                    };
                } else {
                    state = State::RawQuotes { count, quotes: 0 };
                }
            }
            State::TextBlock { quotes, escaped } => {
                at += 1;
                let quotes = if b == b'"' && !escaped { quotes + 1 } else { 0 };
                let escaped = b == b'\\' && !escaped;
                state = State::TextBlock { quotes, escaped };
                if quotes == 3 {
                    sink.token(start..at, Class::String);
                    state = after_value(NO_NEST);
                } else if quotes == 0 && !escaped {
                    at += find(&bytes[at..], |b| matches!(b, b'"' | b'\\'))
                        .unwrap_or(bytes.len() - at);
                }
            }
            State::RawQuotes { count, quotes } => {
                at += 1;
                let quotes = if b == b'"' { quotes + 1 } else { 0 };
                state = State::RawQuotes { count, quotes };
                if quotes == count {
                    sink.token(start..at, Class::String);
                    state = after_value(NO_NEST);
                } else if quotes == 0 {
                    at += find(&bytes[at..], |b| b == b'"').unwrap_or(bytes.len() - at);
                }
            }
            State::Verbatim { quote: true } if b != b'"' => {
                sink.token(start..at, Class::String);
                state = after_value(NO_NEST);
            }
            State::Verbatim { quote: true } => {
                at += 1;
                state = State::Verbatim { quote: false };
            }
            State::Verbatim { quote: false } => {
                let Some(len) = find(&bytes[at..], |b| b == b'"') else {
                    break;
                };
                at += len + 1;
                state = State::Verbatim { quote: true };
            }
            State::RawOpening(end) => match b {
                b'(' => {
                    at += 1;
                    state = State::Raw(end);
                }
                // Not a raw string after all.
                b'"' | b'\n' | b' ' | b')' | b'\\' => {
                    state = State::String {
                        nest: NO_NEST,
                        quote: b'"',
                        escaped: false,
                    };
                }
                _ => {
                    at += 1;
                    state = State::RawOpening(hash(end, b));
                }
            },
            State::Raw(end) => {
                let Some(len) = find(&bytes[at..], |b| b == b')') else {
                    break;
                };
                at += len + 1;
                state = State::RawClosing { end, seen: NO_HASH };
            }
            State::RawClosing { end, seen } => {
                at += 1;
                state = match b {
                    b')' => State::RawClosing { end, seen: NO_HASH },
                    b'"' if seen == end => {
                        sink.token(start..at, Class::String);
                        after_value(NO_NEST)
                    }
                    b'"' | b'\n' => State::Raw(end),
                    _ => State::RawClosing {
                        end,
                        seen: hash(seen, b),
                    },
                };
            }
        }
    }
    finish(rules, state, start..bytes.len(), sink);
    state
}

fn starts_regex(rules: &Rules, context: Context) -> bool {
    rules.javascript && !context.has(VALUE)
}

/// Emits a word that ends at `at`. The quote after a string prefix belongs to it.
fn end_word<S: Sink>(
    rules: &Rules,
    context: Context,
    entry: Option<&(&'static str, Class)>,
    start: usize,
    at: &mut usize,
    bytes: &[u8],
    sink: &mut S,
) -> State {
    let next = bytes[*at];
    if let Some((prefix, Class::String)) = entry
        && matches!(next, b'"' | b'\'')
        && !context.has(MEMBER)
    {
        // The token of the string starts with the prefix.
        *at += 1;
        return rules.open_prefixed(context, prefix, next);
    }
    let (class, after) = rules.word(context, entry, &bytes[*at..]);
    if let Some(class) = class {
        sink.token(start..*at, class);
    }
    State::Between(after)
}

/// Emits the token that `bytes` ends in.
fn finish<S: Sink>(rules: &Rules, state: State, rest: std::ops::Range<usize>, sink: &mut S) {
    let class = match state {
        State::Between(_) => None,
        State::Word(context, prefix) => rules.word(context, prefix.entry(rules.words), &[]).0,
        State::Number { .. } => Some(Class::Number),
        State::Slash(context) if starts_regex(rules, context) => Some(Class::String),
        State::Slash(_) => Some(Class::Punctuation),
        State::LineComment { .. } | State::BlockComment { .. } => Some(Class::Comment),
        _ => Some(Class::String),
    };
    if let Some(class) = class {
        sink.token(rest, class);
    }
}

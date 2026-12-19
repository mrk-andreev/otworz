//! SQL in the common dialects. Text between dollar signs (PostgreSQL) is lexed as code,
//! because it is nearly always the body of a function.

use crate::words::{Prefix, Words, is_word, word_len};
use crate::{Class, Sink, find};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Between,
    Word(Prefix),
    /// `last` is the previous byte, for `1e-5`.
    Number {
        last: u8,
    },
    Dash,
    Slash,
    LineComment,
    BlockComment {
        star: bool,
    },
    /// Text in single quotes, or a name in double quotes or backticks. A doubled quote
    /// ends it and starts another one, which looks the same.
    Quoted {
        quote: u8,
        escaped: bool,
    },
}

impl State {
    pub const START: Self = Self::Between;
}

/// Whether a backslash escapes a quote. It does in MySQL, whose dumps have backticks.
pub fn has_backslashes(head: &[u8]) -> bool {
    let contains = |what: &[u8]| head.windows(what.len()).any(|w| w == what);
    contains(b"`") || contains(b"MySQL") || contains(b"MariaDB")
}

fn quoted(quote: u8) -> Class {
    match quote {
        b'\'' => Class::String,
        _ => Class::Key,
    }
}

fn class_of(word: &[u8]) -> Option<Class> {
    // As long as the longest word in the list.
    let mut upper = [0; 16];
    let upper = upper.get_mut(..word.len())?;
    upper.copy_from_slice(word);
    upper.make_ascii_uppercase();
    WORDS.find(upper).map(|(_, class)| *class)
}

fn entry(prefix: Prefix, word: &[u8]) -> Prefix {
    let upper = word.iter().map(u8::to_ascii_uppercase);
    upper.fold(prefix, |prefix, b| prefix.step(WORDS, b))
}

pub fn run<S: Sink>(backslashes: bool, mut state: State, bytes: &[u8], sink: &mut S) -> State {
    let mut at = 0;
    // Where the current token started. It may have started before `bytes`.
    let mut start = 0;
    while at < bytes.len() {
        let b = bytes[at];
        match state {
            State::Between => {
                start = at;
                at += 1;
                match b {
                    b'\'' | b'"' | b'`' => {
                        state = State::Quoted {
                            quote: b,
                            escaped: false,
                        }
                    }
                    b'-' => state = State::Dash,
                    b'/' => state = State::Slash,
                    b'#' if backslashes => state = State::LineComment,
                    b'0'..=b'9' => state = State::Number { last: b },
                    _ if is_word(b) => {
                        at += word_len(&bytes[at..]);
                        if at == bytes.len() {
                            state = State::Word(entry(Prefix::EMPTY, &bytes[start..]));
                        } else if S::WANTS_TOKENS
                            && let Some(class) = class_of(&bytes[start..at])
                        {
                            sink.token(start..at, class);
                        }
                    }
                    _ if b.is_ascii_punctuation() => sink.token(start..at, Class::Punctuation),
                    _ => {}
                }
            }
            State::Word(prefix) => {
                // It started before `bytes`.
                let len = word_len(&bytes[at..]);
                let prefix = entry(prefix, &bytes[at..at + len]);
                at += len;
                if at == bytes.len() {
                    state = State::Word(prefix);
                } else {
                    if let Some((_, class)) = prefix.entry(WORDS) {
                        sink.token(start..at, *class);
                    }
                    state = State::Between;
                }
            }
            State::Number { last } => {
                let sign = matches!(b, b'+' | b'-') && matches!(last, b'e' | b'E');
                if is_word(b) || b == b'.' || sign {
                    state = State::Number { last: b };
                    at += 1;
                } else {
                    sink.token(start..at, Class::Number);
                    state = State::Between;
                }
            }
            State::Dash if b == b'-' => {
                state = State::LineComment;
                at += 1;
            }
            State::Slash if b == b'*' => {
                state = State::BlockComment { star: false };
                at += 1;
            }
            State::Dash | State::Slash => {
                sink.token(start..at, Class::Punctuation);
                state = State::Between;
            }
            State::LineComment => {
                let Some(len) = find(&bytes[at..], |b| b == b'\n') else {
                    break;
                };
                at += len;
                sink.token(start..at, Class::Comment);
                state = State::Between;
            }
            State::BlockComment { star: true } if b == b'/' => {
                at += 1;
                sink.token(start..at, Class::Comment);
                state = State::Between;
            }
            State::BlockComment { .. } => {
                let len = find(&bytes[at..], |b| b == b'*');
                at += len.map_or(bytes.len() - at, |len| len + 1);
                state = State::BlockComment {
                    star: len.is_some(),
                };
            }
            State::Quoted {
                quote,
                escaped: true,
            } => {
                state = State::Quoted {
                    quote,
                    escaped: false,
                };
                at += 1;
            }
            State::Quoted { quote, .. } => {
                let special = |b| b == quote || (b == b'\\' && backslashes);
                let Some(len) = find(&bytes[at..], special) else {
                    break;
                };
                at += len + 1;
                if bytes[at - 1] == quote {
                    sink.token(start..at, quoted(quote));
                    state = State::Between;
                } else {
                    state = State::Quoted {
                        quote,
                        escaped: true,
                    };
                }
            }
        }
    }
    let class = match state {
        State::Between => None,
        State::Word(prefix) => prefix.entry(WORDS).map(|(_, class)| *class),
        State::Number { .. } => Some(Class::Number),
        State::Dash | State::Slash => Some(Class::Punctuation),
        State::LineComment | State::BlockComment { .. } => Some(Class::Comment),
        State::Quoted { quote, .. } => Some(quoted(quote)),
    };
    if let Some(class) = class {
        sink.token(start..bytes.len(), class);
    }
    state
}

/// Sorted, in upper case.
pub const WORDS: &Words = &Words::new(&[
    ("ADD", Class::Keyword),
    ("ALL", Class::Keyword),
    ("ALTER", Class::Keyword),
    ("ANALYZE", Class::Keyword),
    ("AND", Class::Keyword),
    ("ANY", Class::Keyword),
    ("AS", Class::Keyword),
    ("ASC", Class::Keyword),
    ("AVG", Class::Builtin),
    ("BEFORE", Class::Keyword),
    ("BEGIN", Class::Keyword),
    ("BETWEEN", Class::Keyword),
    ("BIGINT", Class::Builtin),
    ("BINARY", Class::Builtin),
    ("BIT", Class::Builtin),
    ("BLOB", Class::Builtin),
    ("BOOLEAN", Class::Builtin),
    ("BY", Class::Keyword),
    ("BYTEA", Class::Builtin),
    ("CALL", Class::Keyword),
    ("CASCADE", Class::Keyword),
    ("CASE", Class::Keyword),
    ("CAST", Class::Builtin),
    ("CHANGE", Class::Keyword),
    ("CHAR", Class::Builtin),
    ("CHECK", Class::Keyword),
    ("COALESCE", Class::Builtin),
    ("COLLATE", Class::Keyword),
    ("COLUMN", Class::Keyword),
    ("COMMENT", Class::Keyword),
    ("COMMIT", Class::Keyword),
    ("CONCAT", Class::Builtin),
    ("CONFLICT", Class::Keyword),
    ("CONSTRAINT", Class::Keyword),
    ("COPY", Class::Keyword),
    ("COUNT", Class::Builtin),
    ("CREATE", Class::Keyword),
    ("CROSS", Class::Keyword),
    ("CURSOR", Class::Keyword),
    ("DATABASE", Class::Keyword),
    ("DATE", Class::Builtin),
    ("DATETIME", Class::Builtin),
    ("DECIMAL", Class::Builtin),
    ("DEFAULT", Class::Keyword),
    ("DELETE", Class::Keyword),
    ("DESC", Class::Keyword),
    ("DESCRIBE", Class::Keyword),
    ("DISTINCT", Class::Keyword),
    ("DO", Class::Keyword),
    ("DOUBLE", Class::Builtin),
    ("DROP", Class::Keyword),
    ("EACH", Class::Keyword),
    ("ELSE", Class::Keyword),
    ("ELSIF", Class::Keyword),
    ("END", Class::Keyword),
    ("ENGINE", Class::Keyword),
    ("ENUM", Class::Builtin),
    ("EXCEPT", Class::Keyword),
    ("EXECUTE", Class::Keyword),
    ("EXISTS", Class::Keyword),
    ("EXPLAIN", Class::Keyword),
    ("FALSE", Class::Constant),
    ("FETCH", Class::Keyword),
    ("FLOAT", Class::Builtin),
    ("FOR", Class::Keyword),
    ("FOREIGN", Class::Keyword),
    ("FROM", Class::Keyword),
    ("FULL", Class::Keyword),
    ("FUNCTION", Class::Keyword),
    ("GRANT", Class::Keyword),
    ("GROUP", Class::Keyword),
    ("HAVING", Class::Keyword),
    ("IF", Class::Keyword),
    ("IGNORE", Class::Keyword),
    ("ILIKE", Class::Keyword),
    ("IN", Class::Keyword),
    ("INDEX", Class::Keyword),
    ("INNER", Class::Keyword),
    ("INSERT", Class::Keyword),
    ("INT", Class::Builtin),
    ("INTEGER", Class::Builtin),
    ("INTERSECT", Class::Keyword),
    ("INTERVAL", Class::Builtin),
    ("INTO", Class::Keyword),
    ("IS", Class::Keyword),
    ("JOIN", Class::Keyword),
    ("JSON", Class::Builtin),
    ("JSONB", Class::Builtin),
    ("KEY", Class::Keyword),
    ("LANGUAGE", Class::Keyword),
    ("LATERAL", Class::Keyword),
    ("LEFT", Class::Keyword),
    ("LIKE", Class::Keyword),
    ("LIMIT", Class::Keyword),
    ("LOCK", Class::Keyword),
    ("LONGBLOB", Class::Builtin),
    ("LONGTEXT", Class::Builtin),
    ("LOOP", Class::Keyword),
    ("LOWER", Class::Builtin),
    ("MATERIALIZED", Class::Keyword),
    ("MAX", Class::Builtin),
    ("MEDIUMINT", Class::Builtin),
    ("MEDIUMTEXT", Class::Builtin),
    ("MERGE", Class::Keyword),
    ("MIN", Class::Builtin),
    ("NATURAL", Class::Keyword),
    ("NOT", Class::Keyword),
    ("NOW", Class::Builtin),
    ("NULL", Class::Constant),
    ("NULLIF", Class::Builtin),
    ("NUMERIC", Class::Builtin),
    ("NVARCHAR", Class::Builtin),
    ("OF", Class::Keyword),
    ("OFFSET", Class::Keyword),
    ("ON", Class::Keyword),
    ("OR", Class::Keyword),
    ("ORDER", Class::Keyword),
    ("OUTER", Class::Keyword),
    ("OVER", Class::Keyword),
    ("PARTITION", Class::Keyword),
    ("PRIMARY", Class::Keyword),
    ("PRIVILEGES", Class::Keyword),
    ("PROCEDURE", Class::Keyword),
    ("RANK", Class::Builtin),
    ("REAL", Class::Builtin),
    ("RECURSIVE", Class::Keyword),
    ("REFERENCES", Class::Keyword),
    ("RENAME", Class::Keyword),
    ("REPLACE", Class::Keyword),
    ("RETURN", Class::Keyword),
    ("RETURNING", Class::Keyword),
    ("RETURNS", Class::Keyword),
    ("REVOKE", Class::Keyword),
    ("RIGHT", Class::Keyword),
    ("ROLLBACK", Class::Keyword),
    ("ROW", Class::Keyword),
    ("ROWS", Class::Keyword),
    ("SCHEMA", Class::Keyword),
    ("SELECT", Class::Keyword),
    ("SEQUENCE", Class::Keyword),
    ("SERIAL", Class::Builtin),
    ("SET", Class::Keyword),
    ("SHOW", Class::Keyword),
    ("SMALLINT", Class::Builtin),
    ("SUBSTRING", Class::Builtin),
    ("SUM", Class::Builtin),
    ("TABLE", Class::Keyword),
    ("TEMPORARY", Class::Keyword),
    ("TEXT", Class::Builtin),
    ("THEN", Class::Keyword),
    ("TIME", Class::Builtin),
    ("TIMESTAMP", Class::Builtin),
    ("TIMESTAMPTZ", Class::Builtin),
    ("TINYINT", Class::Builtin),
    ("TO", Class::Keyword),
    ("TRANSACTION", Class::Keyword),
    ("TRIGGER", Class::Keyword),
    ("TRUE", Class::Constant),
    ("TRUNCATE", Class::Keyword),
    ("UNION", Class::Keyword),
    ("UNIQUE", Class::Keyword),
    ("UNLOCK", Class::Keyword),
    ("UNSIGNED", Class::Builtin),
    ("UPDATE", Class::Keyword),
    ("UPPER", Class::Builtin),
    ("USE", Class::Keyword),
    ("USING", Class::Keyword),
    ("UUID", Class::Builtin),
    ("VACUUM", Class::Keyword),
    ("VALUES", Class::Keyword),
    ("VARBINARY", Class::Builtin),
    ("VARCHAR", Class::Builtin),
    ("VIEW", Class::Keyword),
    ("WHEN", Class::Keyword),
    ("WHERE", Class::Keyword),
    ("WHILE", Class::Keyword),
    ("WINDOW", Class::Keyword),
    ("WITH", Class::Keyword),
]);

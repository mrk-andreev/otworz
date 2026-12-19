//! Delimiter-separated tables (RFC 4180), with each column in its own class.
//!
//! A quote opens a quoted field only at the start of the field, so `5" pipe` is text.

use crate::{COLUMN_CLASSES, Class, Ignore, Sink, find};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    within: Within,
    /// Modulo [`COLUMN_CLASSES`].
    column: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Within {
    FieldStart,
    Plain,
    Quoted,
    /// After a quote in a quoted field: its end, or half of an escaped quote.
    Quote,
}

impl State {
    pub const START: Self = Self {
        within: Within::FieldStart,
        column: 0,
    };
}

pub fn run(separator: u8, mut state: State, bytes: &[u8], sink: &mut impl Sink) -> State {
    let mut field = 0;
    let mut at = 0;
    while at < bytes.len() {
        if state.within == Within::Quoted {
            match find(&bytes[at..], |b| b == b'"') {
                Some(quote) => {
                    at += quote + 1;
                    state.within = Within::Quote;
                }
                None => at = bytes.len(),
            }
            continue;
        }
        let b = bytes[at];
        if b == separator || b == b'\n' {
            sink.token(field..at, Class::Column(state.column));
            state.within = Within::FieldStart;
            state.column = if b == b'\n' {
                0
            } else {
                (state.column + 1) % COLUMN_CLASSES
            };
            field = at + 1;
        } else if b == b'"' && state.within != Within::Plain {
            state.within = Within::Quoted;
        } else {
            state.within = Within::Plain;
        }
        at += 1;
    }
    sink.token(field..at, Class::Column(state.column));
    state
}

/// The state after `bytes`, like [`run`]. Looks only at quotes, then at the last record.
pub fn advance(separator: u8, state: State, bytes: &[u8]) -> State {
    // The start of the last record in `bytes`, with the state there.
    let mut record = (0, state);
    let mut quoted = state.within == Within::Quoted;
    let mut at = 0;
    if state.within == Within::Quote {
        // Whether the field goes on depends on the first byte.
        quoted = bytes.first() == Some(&b'"');
        at = usize::from(quoted);
    }
    loop {
        let quote = find(&bytes[at..], |b| b == b'"').map(|i| at + i);
        if quoted {
            let Some(quote) = quote else { break };
            // An escaped quote is two.
            quoted = bytes.get(quote + 1) == Some(&b'"');
            at = quote + 1 + usize::from(quoted);
            continue;
        }
        let end = quote.unwrap_or(bytes.len());
        if let Some(newline) = bytes[at..end].iter().rposition(|b| *b == b'\n') {
            record = (at + newline + 1, State::START);
        }
        let Some(quote) = quote else { break };
        quoted = match quote.checked_sub(1) {
            Some(before) => bytes[before] == separator || bytes[before] == b'\n',
            None => state.within == Within::FieldStart,
        };
        at = quote + 1;
    }
    run(separator, record.1, &bytes[record.0..], &mut Ignore)
}

/// The separator that the first line uses most, outside quotes.
pub fn separator(head: &[u8]) -> u8 {
    const CANDIDATES: [u8; 4] = *b",;\t|";
    let mut counts = [0_usize; CANDIDATES.len()];
    let mut quoted = false;
    for b in head {
        match b {
            b'"' => quoted = !quoted,
            b'\n' if !quoted => break,
            _ if quoted => {}
            _ => {
                if let Some(i) = CANDIDATES.iter().position(|c| c == b) {
                    counts[i] += 1;
                }
            }
        }
    }
    // The first of equals, so a single column counts as comma-separated.
    let best = (0..counts.len()).rev().max_by_key(|i| counts[*i]);
    CANDIDATES[best.unwrap_or(0)]
}

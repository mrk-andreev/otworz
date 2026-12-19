//! What the lexers of prose formats share: inline spans such as `*emphasis*`, ``` ``code`` ```
//! or `=verbatim=`, which start and end with a run of the same marker (ADR-0021).
//!
//! Known limit, in every format: a span is coloured only if it ends on the same line. Its
//! class is decided at its end, so a span without one is not coloured at all.

use crate::words::is_word;

/// How a span may end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Not after a space, as in `*a *`. Code spans can end so.
    pub not_after_space: bool,
    /// Not before a letter or digit, as in `snake_case_name`.
    pub not_before_word: bool,
}

pub const CODE: Rules = Rules {
    not_after_space: false,
    not_before_word: false,
};

pub const EMPHASIS: Rules = Rules {
    not_after_space: true,
    not_before_word: false,
};

/// Spans that must stand apart from words on both sides.
pub const CONSTRAINED: Rules = Rules {
    not_after_space: true,
    not_before_word: true,
};

/// A run of markers that may open a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening {
    pub marker: u8,
    pub count: u8,
}

/// What a byte after some markers means.
pub enum Opened {
    /// One more marker.
    More(Opening),
    /// The span starts, and this byte is its first one.
    Span(Span),
    /// The markers were text.
    Text,
}

impl Opening {
    pub fn new(marker: u8) -> Self {
        Self { marker, count: 1 }
    }

    /// `code`: a space can follow the markers.
    pub fn step(self, b: u8, code: bool) -> Opened {
        if b == self.marker {
            let count = self.count.saturating_add(1);
            return Opened::More(Self { count, ..self });
        }
        match b {
            b'\n' | b'\r' => Opened::Text,
            b' ' | b'\t' if !code => Opened::Text,
            _ => Opened::Span(Span {
                marker: self.marker,
                len: self.count,
                seen: 0,
                space: false,
            }),
        }
    }
}

/// Inside a span: it ends with `len` markers, of which it has seen `seen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub marker: u8,
    pub len: u8,
    seen: u8,
    /// The byte before the markers seen is a space.
    space: bool,
}

pub enum Next {
    Inside(Span),
    /// It ended before this byte, which is not part of it.
    Ended,
    /// This byte ends the line, and the span has no end on it.
    Unended,
}

impl Span {
    pub fn step(self, b: u8, rules: Rules) -> Next {
        if b == self.marker {
            let seen = self.seen.saturating_add(1);
            return Next::Inside(Self { seen, ..self });
        }
        let ends = self.seen >= self.len
            && !(rules.not_after_space && self.space)
            && !(rules.not_before_word && is_word(b));
        if ends {
            return Next::Ended;
        }
        if b == b'\n' {
            return Next::Unended;
        }
        let space = matches!(b, b' ' | b'\t');
        Next::Inside(Self {
            seen: 0,
            space,
            ..self
        })
    }

    /// Whether it ends here if nothing follows, as at the end of a file.
    pub fn may_end(self) -> bool {
        self.seen >= self.len && !self.space
    }
}

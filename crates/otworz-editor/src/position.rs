//! Places in a file that a user can name.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Position {
    /// 1-based line, and 1-based column in characters.
    Line {
        line: u64,
        column: Option<u64>,
    },
    Byte(u64),
    /// Text that was found.
    Match(Range<u64>),
}

impl Position {
    /// Reads `LINE`, `LINE:COLUMN` or `@BYTE`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(byte) = text.strip_prefix('@') {
            return number(byte).map(Self::Byte);
        }
        let (line, column) = match text.split_once(':') {
            Some((line, column)) => (line, Some(one_based(column)?)),
            None => (text, None),
        };
        Some(Self::Line {
            line: one_based(line)?,
            column,
        })
    }
}

fn one_based(text: &str) -> Option<u64> {
    number(text).filter(|n| *n > 0)
}

/// Digits only: `u64::from_str` would also accept a plus sign.
fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: FR-VIEW-7
    #[test]
    fn reads_what_people_type() {
        let line = |line, column| Some(Position::Line { line, column });
        assert_eq!(Position::parse("120"), line(120, None));
        assert_eq!(Position::parse(" 120:8 "), line(120, Some(8)));
        assert_eq!(Position::parse("@4096"), Some(Position::Byte(4096)));
        assert_eq!(Position::parse("@0"), Some(Position::Byte(0)));
        for bad in [
            "",
            "0",
            "x",
            "1:",
            ":1",
            "1:0",
            "+1",
            "-1",
            "1:2:3",
            "@",
            "@x",
            "99999999999999999999",
        ] {
            assert_eq!(Position::parse(bad), None, "{bad:?}");
        }
    }
}

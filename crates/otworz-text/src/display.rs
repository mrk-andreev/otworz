//! Text for the screen. The document bytes are never changed (ADR-0006).

use std::fmt::Write;
use std::ops::Range;

use crate::charset::Charset;

pub const DEFAULT_TAB_WIDTH: usize = 4;
/// Narrowest wrap. Narrower windows still wrap at this, and scroll sideways.
pub const MIN_WRAP: usize = 8;

/// One row as visible text, and where each piece of it came from.
#[derive(Debug)]
pub struct RowText {
    pub text: String,
    /// The parts of `text` that stand for bytes that have no meaning in the charset.
    pub invalid: Vec<Range<usize>>,
    /// The parts of `text` that are visible whitespace marks (FR-VIEW-10).
    pub whitespace: Vec<Range<usize>>,
    /// `(first byte, position in text)` of every character or escape, then the end.
    units: Vec<(usize, usize)>,
}

impl RowText {
    /// `row` without its line ending (FR-VIEW-4):
    /// - bytes that have no meaning in the charset become `⟨FF⟩`;
    /// - control characters become Control Pictures such as `␀`;
    /// - tabs expand to spaces.
    #[must_use]
    pub fn new(row: &[u8], charset: Charset) -> Self {
        Self::with_tab_width(row, charset, DEFAULT_TAB_WIDTH)
    }

    /// Like [`new`](Self::new), with tabs expanding to stops every `tab_width` columns
    /// (at least 1).
    #[must_use]
    pub fn with_tab_width(row: &[u8], charset: Charset, tab_width: usize) -> Self {
        Self::format(row, charset, tab_width, false)
    }

    /// Like [`with_tab_width`](Self::with_tab_width), optionally showing visible marks
    /// for spaces, tabs and line endings without changing any bytes (FR-VIEW-10).
    #[must_use]
    pub fn format(row: &[u8], charset: Charset, tab_width: usize, show_whitespace: bool) -> Self {
        let tab = tab_width.max(1);
        let body = body(row);
        let mut text = String::with_capacity(body.len());
        let mut units = Vec::with_capacity(body.len() + 1);
        let mut invalid: Vec<Range<usize>> = Vec::new();
        let mut whitespace: Vec<Range<usize>> = Vec::new();
        let mut mark_ws = |from: usize, to: usize| match whitespace.last_mut() {
            Some(last) if last.end == from => last.end = to,
            _ => whitespace.push(from..to),
        };
        let (mut at, mut column) = (0, 0);
        for (c, len) in charset.chars(body) {
            units.push((at, text.len()));
            let byte = body[at];
            at += len;
            let Some(c) = c else {
                let from = text.len();
                // Writing to a String cannot fail.
                let _ = write!(text, "⟨{byte:02X}⟩");
                column += 4;
                match invalid.last_mut() {
                    Some(last) if last.end == from => last.end = text.len(),
                    _ => invalid.push(from..text.len()),
                }
                continue;
            };
            match c {
                ' ' if show_whitespace => {
                    let from = text.len();
                    text.push('·');
                    mark_ws(from, text.len());
                }
                '\t' => {
                    let n = tab - column % tab;
                    let from = text.len();
                    if show_whitespace {
                        text.push('→');
                        text.extend(std::iter::repeat_n(' ', n - 1));
                        mark_ws(from, text.len());
                    } else {
                        text.extend(std::iter::repeat_n(' ', n));
                    }
                    column += n;
                    continue;
                }
                '\r' if show_whitespace => {
                    let from = text.len();
                    text.push('\u{240d}');
                    mark_ws(from, text.len());
                }
                '\0'..='\x1f' => text.push(char::from_u32(0x2400 + c as u32).unwrap_or(c)),
                '\x7f' => text.push('\u{2421}'),
                _ => text.push(c),
            }
            column += 1;
        }
        units.push((at, text.len()));
        if show_whitespace {
            let eol = &row[body.len()..];
            let mark = match eol {
                b"\r\n" => Some("\u{240d}\u{240a}"),
                b"\n" => Some("\u{240a}"),
                _ => None,
            };
            if let Some(mark) = mark {
                let from = text.len();
                text.push_str(mark);
                mark_ws(from, text.len());
            }
        }
        Self {
            text,
            invalid,
            whitespace,
            units,
        }
    }

    /// The byte shown at or before position `at` of [`text`](Self::text). The end of the
    /// text is the end of the line, before its line ending.
    #[must_use]
    pub fn byte_at(&self, at: usize) -> usize {
        let after = self.units.partition_point(|u| u.1 <= at);
        self.units[after.saturating_sub(1)].0
    }

    /// The part of [`text`](Self::text) that shows `bytes` of the row. A character that
    /// is only partly in `bytes` is included, and the line ending shows as nothing.
    #[must_use]
    pub fn range(&self, bytes: &Range<usize>) -> Range<usize> {
        let last = self.units.len() - 1;
        let first_after = self.units.partition_point(|u| u.0 <= bytes.start);
        let start = self.units[first_after.saturating_sub(1)].1;
        let end = if bytes.is_empty() {
            start
        } else {
            self.units[self.units.partition_point(|u| u.0 < bytes.end).min(last)].1
        };
        start..end.max(start)
    }
}

/// `row` without its line ending.
fn body(row: &[u8]) -> &[u8] {
    match row.strip_suffix(b"\n") {
        Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
        None => row,
    }
}

/// Columns that `c` takes in a monospaced font: 2 for East Asian wide and fullwidth
/// characters and most emoji, 0 for combining marks and other characters without width,
/// 1 for the rest.
///
/// A small hand-made table rather than all of Unicode's East_Asian_Width (core crates
/// take no new dependencies, rule 7). It only decides where rows wrap and how far they
/// scroll sideways; text is placed by the font.
#[must_use]
pub fn columns(c: char) -> usize {
    match u32::from(c) {
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200B..=0x200F
        | 0x2060..=0x2064
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0xFEFF
        | 0xE0100..=0xE01EF => 0,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1F9FF
        | 0x1FA70..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// Where `row` is wrapped to fit `width` columns (FR-VIEW-6, ADR-0033): the offsets in
/// `row` at which its second, third, … screen rows start, in order.
///
/// Rows break after the last space or tab that fits, as text is read, and inside a word
/// only when the word alone is wider than the screen. One space may hang past the edge,
/// so that a row does not start with the space between two words. A character, an
/// escape such as `⟨FF⟩` and the marks combined with a character are never split, and
/// the line ending never starts a row. Tabs expand as [`RowText::new`] expands them for
/// each screen row, so the screen rows are as wide as computed here.
#[must_use]
pub fn wrap_starts(row: &[u8], charset: Charset, width: usize) -> Vec<usize> {
    wrap_starts_with_tab_width(row, charset, width, DEFAULT_TAB_WIDTH)
}

/// Like [`wrap_starts`], with tabs expanding to stops every `tab_width` columns (at
/// least 1).
#[must_use]
pub fn wrap_starts_with_tab_width(
    row: &[u8],
    charset: Charset,
    width: usize,
    tab_width: usize,
) -> Vec<usize> {
    let tab = tab_width.max(1);
    let width = width.max(MIN_WRAP);
    let mut starts = Vec::new();
    // In the current screen row: characters as RowText counts them for tab stops, and
    // columns.
    let (mut at, mut chars, mut used) = (0, 0, 0);
    // Just after the last space or tab of the current screen row.
    let mut after_space: Option<(usize, usize, usize)> = None;
    let mut previous_was_space = false;
    for (c, len) in charset.chars(body(row)) {
        // Columns, and characters for tab stops. A tab depends on where it is.
        let size = |chars: usize| match c {
            None => (4, 4),
            Some('\t') => (tab - chars % tab, tab - chars % tab),
            Some('\0'..='\x1f' | '\x7f') => (1, 1),
            Some(c) => (columns(c), 1),
        };
        let space = matches!(c, Some(' ' | '\t'));
        loop {
            let (w, _) = size(chars);
            if w == 0 || used == 0 || used + w <= width {
                break;
            }
            if c == Some(' ') && !previous_was_space {
                break; // It hangs.
            }
            let (start, before_chars, before_used) =
                after_space.take().unwrap_or((at, chars, used));
            starts.push(start);
            // What follows the last space has no tabs, so it keeps its width.
            chars -= before_chars;
            used -= before_used;
        }
        let (w, n) = size(chars);
        at += len;
        chars += n;
        used += w;
        if space {
            after_space = Some((at, chars, used));
        }
        previous_was_space = space;
    }
    starts
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn row_text(row: &[u8]) -> String {
        RowText::new(row, Charset::Utf8).text
    }

    // covers: FR-VIEW-4
    #[test]
    fn shows_every_byte() {
        assert_eq!(row_text(b"a\tb\r\n"), "a   b");
        assert_eq!(row_text(b"\x00\x1b[0m\x7f"), "␀␛[0m␡");
        assert_eq!(row_text(b"ok\xff\xfe!"), "ok⟨FF⟩⟨FE⟩!");
        assert_eq!(row_text("привет 世界 🎉".as_bytes()), "привет 世界 🎉");
        assert_eq!(row_text(b"cut \xe4\xb8"), "cut ⟨E4⟩⟨B8⟩");
        // A carriage return is a line ending only right before the newline.
        assert_eq!(row_text(b"lone\rcr\r"), "lone␍cr␍");
    }

    #[test]
    fn finds_the_text_of_a_byte_range() {
        let shown = |row: &[u8], bytes: Range<usize>| {
            let row = RowText::new(row, Charset::Utf8);
            row.text[row.range(&bytes)].to_owned()
        };
        assert_eq!(shown(b"one two\n", 4..7), "two");
        assert_eq!(shown(b"\tx", 1..2), "x");
        assert_eq!(shown(b"\tx", 0..1), "    ");
        assert_eq!(shown("я世!".as_bytes(), 2..5), "世");
        assert_eq!(shown("я世!".as_bytes(), 3..4), "世", "partly covered");
        assert_eq!(shown(b"a\xff\xfeb", 2..3), "⟨FE⟩");
        assert_eq!(shown(b"ab\r\n", 2..4), "", "the line ending");
        assert_eq!(shown(b"ab\r\n", 1..4), "b");
        assert_eq!(shown(b"ab", 1..1), "");
        assert_eq!(shown(b"", 0..1), "");
    }

    fn wrapped(row: &str, width: usize) -> Vec<&str> {
        let mut starts = wrap_starts(row.as_bytes(), Charset::Utf8, width);
        starts.insert(0, 0);
        starts.push(row.len());
        starts.windows(2).map(|w| &row[w[0]..w[1]]).collect()
    }

    // covers: FR-VIEW-6
    #[test]
    fn rows_wrap_between_words() {
        assert_eq!(
            wrapped("one two three four", 9),
            ["one two ", "three ", "four"]
        );
        assert_eq!(
            wrapped("one two three\n", 9),
            ["one two ", "three\n"],
            "the line end"
        );
        assert_eq!(
            wrapped("abcdefghijkl", 8),
            ["abcdefgh", "ijkl"],
            "a long word"
        );
        assert_eq!(wrapped("ab abcdefghijkl", 8), ["ab ", "abcdefgh", "ijkl"]);
        assert_eq!(
            wrapped("abcdefgh ij", 8),
            ["abcdefgh ", "ij"],
            "a space hangs"
        );
        assert_eq!(
            wrapped("abcdefgh   ij", 8),
            ["abcdefgh ", "  ij"],
            "only one"
        );
        assert_eq!(wrapped("short", 8), ["short"]);
        assert_eq!(wrapped("", 8), [""]);
        assert_eq!(wrapped("abcdefgh\r\n", 8), ["abcdefgh\r\n"]);
        assert_eq!(
            wrapped("abcdefghi", 1),
            ["abcdefgh", "i"],
            "at least MIN_WRAP"
        );
    }

    #[test]
    fn wide_characters_and_escapes_take_their_columns() {
        assert_eq!(wrapped("世界世界世", 8), ["世界世界", "世"]);
        assert_eq!(wrapped("abcdefg世", 8), ["abcdefg", "世"], "not split");
        assert_eq!(
            wrapped("abcdefge\u{301}x", 8),
            ["abcdefge\u{301}", "x"],
            "with its mark"
        );
        assert_eq!(columns('я'), 1);
        assert_eq!(columns('🎉'), 2);
        assert_eq!(
            wrap_starts(b"abcd\xff\xfe", Charset::Utf8, 8),
            [5],
            "⟨FE⟩ does not fit"
        );
        assert_eq!(
            wrap_starts(b"abcde\xff", Charset::Utf8, 8),
            [5],
            "nor does ⟨FF⟩ here"
        );
        assert_eq!(wrapped("a\tb\tc\td", 8), ["a\tb\t", "c\td"]);
        assert_eq!(
            wrapped("abcdefgh\tij", 8),
            ["abcdefgh", "\tij"],
            "a tab does not hang"
        );
    }

    /// Columns of a screen row as it is shown.
    fn shown_width(row: &[u8], charset: Charset) -> usize {
        RowText::new(row, charset).text.chars().map(columns).sum()
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(2000))]

        /// Screen rows fit, keep every byte in order, and break only where a row of its
        /// own would show the same text.
        // covers: FR-VIEW-6, FR-VIEW-4
        #[test]
        fn wrapped_rows_fit_and_keep_every_byte(
            parts in prop::collection::vec(prop_oneof![
                Just(&b" "[..]), Just(&b"  "[..]), Just(&b"\t"[..]), Just(&b"word"[..]),
                Just(&b"x"[..]), Just("世".as_bytes()), Just("е\u{301}".as_bytes()),
                Just(&b"\xff"[..]), Just(&b"\x00"[..]), Just("🎉".as_bytes()),
                Just(&b"longerwordthanmost"[..]),
            ], 0..60),
            ending in prop_oneof![Just(&b""[..]), Just(&b"\n"[..]), Just(&b"\r\n"[..])],
            width in 1..40usize,
            one_byte in any::<bool>(),
        ) {
            let row = [parts.concat(), ending.to_vec()].concat();
            let charset = if one_byte { Charset::Windows1252 } else { Charset::Utf8 };
            let starts = wrap_starts(&row, charset, width);
            let body_len = body(&row).len();
            let mut bounds = vec![0];
            bounds.extend(&starts);
            bounds.push(row.len());
            prop_assert!(starts.first().is_none_or(|s| *s > 0), "{:?}", starts);
            prop_assert!(starts.windows(2).all(|w| w[0] < w[1]), "{:?}", starts);
            prop_assert!(starts.iter().all(|s| *s < body_len), "the line ending stays");
            let unit_starts: Vec<usize> = {
                let mut at = 0;
                charset.chars(body(&row)).map(|(_, len)| { let s = at; at += len; s }).collect()
            };
            let width = width.max(MIN_WRAP);
            for w in bounds.windows(2) {
                prop_assert!(unit_starts.contains(&w[0]) || w[0] == 0, "split at {}", w[0]);
                let screen = &row[w[0]..w[1]];
                let shown = shown_width(screen, charset);
                let units = charset.chars(body(screen)).count();
                // A space may hang, and a unit wider than the screen has a row of its own.
                let hangs = body(screen).ends_with(b" ");
                prop_assert!(
                    shown <= width + usize::from(hangs) || units == 1,
                    "row {:?} is {} wide, more than {}", String::from_utf8_lossy(screen), shown, width
                );
            }
        }
    }
}

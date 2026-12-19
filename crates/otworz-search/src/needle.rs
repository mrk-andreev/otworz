//! What to look for.

use std::fmt;
use std::ops::Range;

use memchr::memmem;
use otworz_text::charset::Charset;
use regex_automata::util::captures::{Captures, GroupInfo};
use regex_automata::util::syntax;
use regex_automata::{Anchored, Input, meta};

/// Longest text that can be searched for, in bytes.
pub const MAX_NEEDLE: usize = 1 << 10;

/// Longest match of a regex, in bytes (FR-FIND-2). Longer ones are not found.
pub const MAX_REGEX_MATCH: usize = 1 << 20;

/// Bytes on each side of a match that the look-around of a regex sees: `\b` and `^` look
/// at one character.
const LOOK_AROUND: usize = 4;

/// Work for [`Needle::covered`], in bytes that a regex looks at. It stops there.
const COVER_WORK: u64 = 16 << 20;

/// What a byte without a character in a one-byte charset is in [`Hay`]: no character
/// of UTF-8 either, like an invalid byte in a UTF-8 file.
const NO_CHARACTER: u8 = 0xFF;

/// The bytes of a document as a needle searches them, from [`Needle::hay`]. Positions
/// are positions in `bytes`. A regex sees a one-byte charset as UTF-8: each byte is its
/// character, so that classes, case and word boundaries are those of Unicode.
#[derive(Debug)]
pub struct Hay<'a> {
    bytes: &'a [u8],
    utf8: Option<Utf8<'a>>,
}

#[derive(Debug)]
struct Utf8<'a> {
    bytes: &'a [u8],
    /// Where each byte of the document starts in `bytes`, then the end.
    starts: &'a [u32],
}

impl Utf8<'_> {
    /// The byte of the file at a position of the UTF-8: a match that starts or ends
    /// inside a character takes all of it.
    fn file_start(&self, i: usize) -> usize {
        self.starts.partition_point(|s| *s as usize <= i) - 1
    }

    fn file_end(&self, i: usize) -> usize {
        self.starts.partition_point(|s| (*s as usize) < i)
    }
}

impl Hay<'_> {
    /// The bytes of the document.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The first `end` bytes, as if the document ended there.
    #[must_use]
    pub fn until(&self, end: usize) -> Hay<'_> {
        let utf8 = self.utf8.as_ref().map(|u| Utf8 {
            bytes: &u.bytes[..u.starts[end] as usize],
            starts: &u.starts[..=end],
        });
        Hay {
            bytes: &self.bytes[..end],
            utf8,
        }
    }
}

/// Memory for [`Needle::hay`], kept from one search to the next. A regex in a one-byte
/// charset needs up to seven bytes for each byte searched: three of UTF-8 and the
/// position of each byte.
#[derive(Debug, Default)]
pub struct Scratch {
    utf8: Vec<u8>,
    starts: Vec<u32>,
}

/// Literal text or a regex, compiled for searching.
#[derive(Debug)]
pub struct Needle {
    text: String,
    charset: Charset,
    matcher: Matcher,
    max_len: usize,
    whole_word: bool,
}

#[derive(Debug)]
enum Matcher {
    Exact(Box<memmem::Finder<'static>>),
    /// The text as a regex with `(?i)`, which is Unicode simple case folding.
    IgnoreCase(Box<meta::Regex>),
    Regex {
        regex: Box<meta::Regex>,
        ignore_case: bool,
        /// Bytes before and after a match that decide it.
        look_around: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NeedleError {
    Empty,
    TooLong,
    /// The charset of the document does not have this character.
    NoSuchCharacter(char, Charset),
    /// What the regex parser says is wrong.
    Regex(String),
    /// The regex can match no text at all, which is everywhere.
    MatchesEmpty,
    /// A replacement names a group that the regex does not have.
    NoSuchGroup(String),
}

impl fmt::Display for NeedleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "nothing to search for"),
            Self::TooLong => write!(f, "the search text is too long"),
            Self::NoSuchCharacter(c, charset) => write!(f, "{} has no “{c}”", charset.name()),
            Self::Regex(problem) => write!(f, "not a regex: {problem}"),
            Self::MatchesEmpty => write!(f, "the regex matches empty text"),
            Self::NoSuchGroup(name) => write!(f, "the regex has no group “{name}”"),
        }
    }
}

impl std::error::Error for NeedleError {}

impl Needle {
    /// `charset`: how to read the document.
    pub fn new(text: &str, ignore_case: bool, charset: Charset) -> Result<Self, NeedleError> {
        if text.is_empty() {
            return Err(NeedleError::Empty);
        }
        if text.len() > MAX_NEEDLE {
            return Err(NeedleError::TooLong);
        }
        let bytes = charset
            .encode(text)
            .map_err(|c| NeedleError::NoSuchCharacter(c, charset))?;
        let (matcher, max_len) = if ignore_case {
            // Escaped by number, so no character can act as regex syntax.
            let pattern: String = match charset {
                Charset::Utf8 => {
                    let chars = text.chars();
                    chars
                        .map(|c| format!(r"\x{{{:X}}}", u32::from(c)))
                        .collect()
                }
                _ => text.chars().map(|c| any_case(c, charset)).collect(),
            };
            let regex = meta::Regex::builder()
                .syntax(syntax::Config::new().case_insensitive(true).utf8(false))
                .configure(meta::Regex::config().utf8_empty(false))
                .build(&pattern)
                .map_err(|_| NeedleError::TooLong)?;
            // Folding can change a character's length: "k" also matches U+212A.
            let max_char = if charset == Charset::Utf8 { 4 } else { 1 };
            let max_len = max_char * text.chars().count();
            (Matcher::IgnoreCase(Box::new(regex)), max_len)
        } else {
            let finder = memmem::Finder::new(&bytes).into_owned();
            (Matcher::Exact(Box::new(finder)), bytes.len())
        };
        Ok(Self {
            text: text.to_owned(),
            charset,
            matcher,
            max_len,
            whole_word: false,
        })
    }

    /// Whole-word match of a literal or regex (FR-FIND-5). Wraps the pattern in Unicode
    /// word boundaries `\b(?:...)\b`.
    pub fn whole_word(
        text: &str,
        ignore_case: bool,
        regex: bool,
        charset: Charset,
    ) -> Result<Self, NeedleError> {
        if text.is_empty() {
            return Err(NeedleError::Empty);
        }
        if text.len() > MAX_NEEDLE {
            return Err(NeedleError::TooLong);
        }
        let body = if regex {
            text.to_owned()
        } else {
            Self::escape(text)
        };
        let wrapped = format!(r"\b(?:{body})\b");
        let mut needle = Self::regex_raw(&wrapped, ignore_case, charset, MAX_REGEX_MATCH)?;
        needle.text = text.to_owned();
        needle.whole_word = true;
        Ok(needle)
    }

    /// A regex in the syntax of the `regex` crate. `^` and `$` are the ends of lines,
    /// which can end in CRLF, and `.` is not one. In a one-byte charset it sees the
    /// characters of the bytes (see [`Hay`]), so byte escapes such as `(?-u:\xE9)` are
    /// bytes of their UTF-8, not of the file.
    pub fn regex(pattern: &str, ignore_case: bool, charset: Charset) -> Result<Self, NeedleError> {
        Self::regex_with_cap(pattern, ignore_case, charset, MAX_REGEX_MATCH)
    }

    /// With matches of at most `cap` bytes. Tests use a small one.
    pub(crate) fn regex_with_cap(
        pattern: &str,
        ignore_case: bool,
        charset: Charset,
        cap: usize,
    ) -> Result<Self, NeedleError> {
        if pattern.is_empty() {
            return Err(NeedleError::Empty);
        }
        if pattern.len() > MAX_NEEDLE {
            return Err(NeedleError::TooLong);
        }
        Self::regex_raw(pattern, ignore_case, charset, cap)
    }

    fn regex_raw(
        pattern: &str,
        ignore_case: bool,
        charset: Charset,
        cap: usize,
    ) -> Result<Self, NeedleError> {
        let config = syntax::Config::new()
            .case_insensitive(ignore_case)
            .multi_line(true)
            .crlf(true)
            .utf8(false);
        let hir = syntax::parse_with(pattern, &config).map_err(|e| regex_problem(&e))?;
        let properties = hir.properties();
        if properties.minimum_len().is_none_or(|len| len == 0) {
            return Err(NeedleError::MatchesEmpty);
        }
        let longest = properties.maximum_len().filter(|len| *len <= cap);
        let look_around = if properties.look_set().is_empty() {
            0
        } else {
            LOOK_AROUND
        };
        let regex = meta::Regex::builder()
            .configure(meta::Regex::config().utf8_empty(false))
            .build_from_hir(&hir)
            .map_err(|e| match e.syntax_error() {
                Some(e) => regex_problem(e),
                None => NeedleError::Regex(e.to_string()),
            })?;
        Ok(Self {
            text: pattern.to_owned(),
            charset,
            matcher: Matcher::Regex {
                regex: Box::new(regex),
                ignore_case,
                look_around,
            },
            max_len: longest.unwrap_or(cap),
            whole_word: false,
        })
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn ignores_case(&self) -> bool {
        match &self.matcher {
            Matcher::Exact(_) => false,
            Matcher::IgnoreCase(_) => true,
            Matcher::Regex { ignore_case, .. } => *ignore_case,
        }
    }

    #[must_use]
    pub fn charset(&self) -> Charset {
        self.charset
    }

    /// The groups of a regex, `None` for literal text.
    pub(crate) fn regex_groups(&self) -> Option<&GroupInfo> {
        match &self.matcher {
            Matcher::Regex { regex, .. } => Some(regex.group_info()),
            _ => None,
        }
    }

    /// Room for the groups of a regex.
    pub(crate) fn captures(&self) -> Option<Captures> {
        match &self.matcher {
            Matcher::Regex { regex, .. } => Some(regex.create_captures()),
            _ => None,
        }
    }

    /// The groups of the match that starts at `start` of `hay`, as positions in `hay`.
    /// A group that did not take part is `None`.
    pub(crate) fn groups(
        &self,
        hay: &Hay<'_>,
        start: usize,
        captures: &mut Captures,
    ) -> Vec<Option<Range<usize>>> {
        let Matcher::Regex { regex, .. } = &self.matcher else {
            return Vec::new();
        };
        let (bytes, at) = match &hay.utf8 {
            Some(utf8) => (utf8.bytes, utf8.starts[start] as usize),
            None => (hay.bytes, start),
        };
        // The same window as the search, so the same match.
        let window = at..bytes.len().min(at + self.max_len);
        let input = Input::new(bytes).range(window).anchored(Anchored::Yes);
        regex.search_captures(&input, captures);
        let span = |i: usize| captures.get_group(i).map(|s| s.start..s.end);
        (0..captures.group_len())
            .map(|i| {
                span(i).map(|g| match &hay.utf8 {
                    Some(utf8) => utf8.file_start(g.start)..utf8.file_end(g.end),
                    None => g,
                })
            })
            .collect()
    }

    #[must_use]
    pub fn is_regex(&self) -> bool {
        matches!(self.matcher, Matcher::Regex { .. })
    }

    /// Length of the longest possible match in bytes.
    #[must_use]
    pub fn max_len(&self) -> usize {
        self.max_len
    }

    /// Bytes before the start of a match, and after the longest one, that can decide it.
    #[must_use]
    pub fn look_around(&self) -> usize {
        match &self.matcher {
            Matcher::Regex { look_around, .. } => *look_around,
            _ => 0,
        }
    }

    /// Bytes from the start of a match that decide it: the longest match and what is
    /// looked at after it.
    #[must_use]
    pub fn reach(&self) -> usize {
        self.max_len + self.look_around()
    }

    /// The bytes of a document as this needle searches them, with `scratch` for the
    /// copy that a regex in a one-byte charset needs.
    pub fn hay<'a>(&self, bytes: &'a [u8], scratch: &'a mut Scratch) -> Hay<'a> {
        if !self.is_regex() || self.charset == Charset::Utf8 {
            return Hay { bytes, utf8: None };
        }
        let Scratch { utf8, starts } = scratch;
        utf8.clear();
        starts.clear();
        let mut char_bytes = [0; 4];
        // One character for each byte.
        for (c, _) in self.charset.chars(bytes) {
            starts.push(utf8.len() as u32);
            match c {
                Some(c) => utf8.extend_from_slice(c.encode_utf8(&mut char_bytes).as_bytes()),
                None => utf8.push(NO_CHARACTER),
            }
        }
        starts.push(utf8.len() as u32);
        Hay {
            bytes,
            utf8: Some(Utf8 {
                bytes: utf8,
                starts,
            }),
        }
    }

    /// The first match in `hay` that starts at or after `from`.
    ///
    /// At most one match starts at any position, and whether it does depends only on
    /// the [`look_around`](Self::look_around) bytes before it and the
    /// [`reach`](Self::reach) from it. Searching in chunks relies on this. For literal
    /// text, each character matches exactly one character. A regex matches what it
    /// matches first at that position among matches of at most
    /// [`max_len`](Self::max_len) bytes, as if the file ended there.
    #[must_use]
    pub fn find(&self, hay: &[u8], from: usize) -> Option<Range<usize>> {
        let mut scratch = Scratch::default();
        let hay = self.hay(hay, &mut scratch);
        let (mut from, mut work) = (from, u64::MAX);
        loop {
            match self.find_within(&hay, from, &mut work) {
                Ok(found) => return found,
                Err(at) => from = at,
            }
        }
    }

    /// [`find`](Self::find) with a limit on the work, in bytes the search looks at:
    /// `Err(at)` if it is used up, and no match starts before `at`. Each call does some
    /// work, so calling again from `at` goes on. Only a regex that can match more than
    /// [`max_len`](Self::max_len) bytes runs out: it may have to look at that many
    /// bytes for each position.
    pub fn find_within(
        &self,
        hay: &Hay<'_>,
        from: usize,
        work: &mut u64,
    ) -> Result<Option<Range<usize>>, usize> {
        let bytes = hay.bytes;
        if from >= bytes.len() {
            return Ok(None);
        }
        let regex = match &self.matcher {
            Matcher::Exact(finder) => {
                *work = work.saturating_sub((bytes.len() - from) as u64);
                let found = finder.find(&bytes[from..]).map(|i| from + i);
                return Ok(found.map(|start| start..start + self.max_len));
            }
            Matcher::IgnoreCase(regex) => {
                *work = work.saturating_sub((bytes.len() - from) as u64);
                let found = regex.search(&Input::new(bytes).range(from..));
                return Ok(found.map(|m| m.range()));
            }
            Matcher::Regex { regex, .. } => regex,
        };
        let Some(utf8) = &hay.utf8 else {
            return find_regex(regex, self.max_len, bytes, from, work);
        };
        // A character is at least one byte of UTF-8, so the cap holds for the file too.
        let from = utf8.starts[from] as usize;
        match find_regex(regex, self.max_len, utf8.bytes, from, work) {
            Ok(found) => Ok(found.map(|m| utf8.file_start(m.start)..utf8.file_end(m.end))),
            Err(at) => Err(utf8.file_end(at)),
        }
    }

    /// The parts of `hay` covered by matches, including overlapping ones. This does not
    /// depend on where the search starts, so it suits a screen in the middle of a file.
    /// A regex that takes too long covers less.
    #[must_use]
    pub fn covered(&self, hay: &[u8]) -> Vec<Range<usize>> {
        let mut scratch = Scratch::default();
        let hay = self.hay(hay, &mut scratch);
        let mut out: Vec<Range<usize>> = Vec::new();
        let (mut from, mut work) = (0, COVER_WORK);
        while let Ok(Some(found)) = self.find_within(&hay, from, &mut work) {
            from = found.start + 1;
            match out.last_mut() {
                Some(last) if found.start <= last.end => last.end = last.end.max(found.end),
                _ => out.push(found),
            }
        }
        out
    }

    /// `text` as a regex that matches it literally.
    #[must_use]
    pub fn escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if r"\.+*?()|[]{}^$#&-~".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }
}

/// The first match of a regex at or after `from` among matches of at most `len` bytes,
/// for [`Needle::find_within`].
fn find_regex(
    regex: &meta::Regex,
    len: usize,
    hay: &[u8],
    from: usize,
    work: &mut u64,
) -> Result<Option<Range<usize>>, usize> {
    let mut from = from;
    // A match that starts at `from + len` or before ends in this span. The search sees
    // the bytes around it, so look-around is decided by the whole file.
    while from < hay.len() {
        let end = hay.len().min(from.saturating_add(2 * len));
        *work = work.saturating_sub((end - from) as u64);
        let found = regex.search(&Input::new(hay).range(from..end));
        let sure = end == hay.len() || found.as_ref().is_some_and(|m| m.start() + len <= end);
        match found {
            // A match that starts later may be cut off by the end of the span.
            _ if !sure => from = end - len + 1,
            None => return Ok(None),
            Some(m) if m.len() <= len => return Ok(Some(m.range())),
            Some(m) => {
                let window = m.start()..hay.len().min(m.start() + len);
                *work = work.saturating_sub(len as u64);
                let input = Input::new(hay).range(window).anchored(Anchored::Yes);
                if let Some(m) = regex.search(&input) {
                    return Ok(Some(m.range()));
                }
                from = m.start() + 1;
            }
        }
        if *work == 0 {
            return Err(from);
        }
    }
    Ok(None)
}

/// The last line of the parser's message, which says what is wrong. The lines before it
/// repeat the regex.
fn regex_problem(error: &impl fmt::Display) -> NeedleError {
    let message = error.to_string();
    let last = message.lines().last().unwrap_or_default();
    NeedleError::Regex(last.trim_start_matches("error: ").to_owned())
}

/// A regex for the bytes that are this letter in either case, where one byte is one
/// character.
fn any_case(c: char, charset: Charset) -> String {
    let same = (0..=u8::MAX).filter(|b| {
        let mut chars = charset.chars(std::slice::from_ref(b));
        chars
            .next()
            .and_then(|(d, _)| d)
            .is_some_and(|d| same_letter(c, d))
    });
    let same: String = same.map(|b| format!(r"\x{b:02X}")).collect();
    format!("(?-u:[{same}])")
}

/// Like Unicode simple case folding, for the characters of the one-byte charsets.
fn same_letter(a: char, b: char) -> bool {
    let fold = |c: char| c.to_uppercase().flat_map(char::to_lowercase);
    // The Turkish letters have no simple folding.
    a == b || (!matches!((a, b), ('ı' | 'İ', _) | (_, 'ı' | 'İ')) && fold(a).eq(fold(b)))
}

impl PartialEq for Needle {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.charset == other.charset
            && self.ignores_case() == other.ignores_case()
            && self.is_regex() == other.is_regex()
            && self.whole_word == other.whole_word
    }
}

impl Eq for Needle {}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // ranges are what is compared
mod tests {
    use super::*;

    fn all(text: &str, ignore_case: bool, hay: &[u8]) -> Vec<Range<usize>> {
        let needle = Needle::new(text, ignore_case, Charset::Utf8).unwrap();
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(m) = needle.find(hay, from) {
            from = m.end;
            assert!(m.len() <= needle.max_len());
            out.push(m);
        }
        out
    }

    // covers: FR-FIND-1
    #[test]
    fn matches_literally() {
        assert_eq!(all("a.c", false, b"abc a.c"), [4..7]);
        assert_eq!(all("a.c", true, b"abc A.C"), [4..7]);
        assert_eq!(all(r"\d[", true, br"1 \D["), [2..5]);
        assert!(all("Abc", false, b"abc").is_empty());
        assert_eq!(all("b", false, b"\xff\xfeb\xff"), [2..3]);
        assert_eq!(all("b", true, b"\xff\xfeB\xff"), [2..3]);
    }

    #[test]
    fn ignores_case_beyond_ascii() {
        assert_eq!(all("привет", true, "ПРИВЕТ".as_bytes()), [0..12]);
        // The Kelvin sign folds to "k" and is three bytes long.
        assert_eq!(all("k", true, "kK\u{212a}".as_bytes()), [0..1, 1..2, 2..5]);
    }

    #[test]
    fn covers_overlapping_matches() {
        let needle = Needle::new("aa", false, Charset::Utf8).unwrap();
        assert_eq!(needle.covered(b"aaaaa b aa"), [0..5, 8..10]);
    }

    #[test]
    fn refuses_empty_and_huge_text() {
        assert_eq!(
            Needle::new("", true, Charset::Utf8).unwrap_err(),
            NeedleError::Empty
        );
        for ignore_case in [false, true] {
            let longest = "я".repeat(MAX_NEEDLE / 2);
            assert!(Needle::new(&longest, ignore_case, Charset::Utf8).is_ok());
            let err = Needle::new(&(longest + "x"), ignore_case, Charset::Utf8).unwrap_err();
            assert_eq!(err, NeedleError::TooLong);
        }
    }

    // covers: FR-FIND-1, FR-ENC-4
    #[test]
    fn finds_text_in_one_byte_charsets() {
        let hay = b"\xcf\xf0\xe8\xe2\xe5\xf2, \xef\xd0\xc8\xc2\xc5\xd2 [x]";
        let find = |text, ignore_case| {
            let needle = Needle::new(text, ignore_case, Charset::Windows1251).unwrap();
            (needle.covered(hay), needle.max_len())
        };
        assert_eq!(find("Привет", false), (vec![0..6], 6));
        assert_eq!(find("привет", true), (vec![0..6, 8..14], 6));
        assert_eq!(find("[X]", true), (vec![15..18], 3));
        let error = Needle::new("a世", true, Charset::Windows1251).unwrap_err();
        assert_eq!(error.to_string(), "Windows-1251 has no “世”");
    }

    fn regex(pattern: &str, ignore_case: bool, cap: usize) -> Needle {
        Needle::regex_with_cap(pattern, ignore_case, Charset::Utf8, cap).unwrap()
    }

    fn all_of(needle: &Needle, hay: &[u8]) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(m) = needle.find(hay, from) {
            from = m.end;
            assert!(m.len() <= needle.max_len());
            out.push(m);
        }
        out
    }

    // covers: FR-FIND-2
    #[test]
    fn regexes_match_lines_of_utf8_bytes() {
        let find = |pattern, ignore_case, hay: &str| {
            all_of(
                &regex(pattern, ignore_case, MAX_REGEX_MATCH),
                hay.as_bytes(),
            )
        };
        assert_eq!(find(r"\d+", false, "a12 b3"), [1..3, 5..6]);
        assert_eq!(find("Привет", true, "ПРИВЕТ привет"), [0..12, 13..25]);
        assert!(find("Abc", false, "abc").is_empty());
        // Lines end in LF or CRLF, and `.` is no part of an end.
        assert_eq!(find("^b.*$", false, "a\r\nbc\r\nd"), [3..5]);
        assert_eq!(find(r"\bfoo\b", false, "xfoo foo"), [5..8]);
        // Invalid bytes are no characters, but a byte class matches them.
        let needle = regex(r"a.(?-u:\xFF)", false, MAX_REGEX_MATCH);
        assert_eq!(all_of(&needle, b"a\xffa b\xffay\xff"), [6..9]);
        assert_eq!(needle.max_len(), 6, "a bounded regex needs no window");
        assert!(needle.is_regex() && !needle.ignores_case());
        assert_eq!(Needle::escape("a.b*"), r"a\.b\*");
        assert_eq!(find(&Needle::escape("(a.b)*"), false, "(a.b)*"), [0..6]);
    }

    // covers: FR-FIND-2
    #[test]
    fn a_regex_match_is_at_most_as_long_as_the_cap() {
        let needle = regex("a.*b", false, 8);
        assert_eq!(needle.max_len(), 8);
        // The first match at a position among those that fit, as if the file ended.
        assert_eq!(all_of(&needle, b"a..b....b"), [0..4]);
        assert_eq!(all_of(&needle, b"a......b"), [0..8]);
        assert!(all_of(&needle, b"a.......b").is_empty(), "nine bytes");
        assert_eq!(all_of(&needle, b"a.......ab"), [8..10]);
        // Look-around sees past the window and before where the search starts.
        let needle = regex(r"\Ba+", false, 3);
        assert_eq!(needle.find(b"aaaaaa", 0), Some(1..4));
        assert_eq!(needle.find(b" aaaa", 1), Some(2..5));
        let needle = regex("a+$", false, 3);
        assert_eq!(needle.find(b"aaaa", 0), Some(1..4));
    }

    // covers: FR-FIND-2, NFR-RES-3
    #[test]
    fn a_slow_regex_stops_when_its_work_is_done_and_goes_on() {
        // Each position is a match longer than the cap until 10 bytes before the `z`.
        let needle = regex(".*z", false, 10);
        let mut bytes = vec![b'x'; 1000];
        bytes.push(b'z');
        let mut scratch = Scratch::default();
        let hay = needle.hay(&bytes, &mut scratch);
        let (mut from, mut pauses) = (0, 0);
        let found = loop {
            let mut work = 100;
            match needle.find_within(&hay, from, &mut work) {
                Ok(found) => break found,
                Err(at) => {
                    assert!(at > from, "each call goes on");
                    (from, pauses) = (at, pauses + 1);
                }
            }
        };
        assert_eq!(found, Some(991..1001));
        assert!(pauses > 10);
        assert_eq!(needle.find(&bytes, 0), found);
    }

    /// Classes, case and word boundaries are those of the characters, in any charset.
    // covers: FR-FIND-2, FR-ENC-4
    #[test]
    fn regexes_read_one_byte_charsets_as_characters() {
        // "Привет, мир!" and a byte without a character in Windows-1251.
        let hay = b"\xcf\xf0\xe8\xe2\xe5\xf2, \xec\xe8\xf0!\x98\xec\xe8\xf0";
        let find = |pattern, ignore_case| {
            let needle = Needle::regex(pattern, ignore_case, Charset::Windows1251).unwrap();
            all_of(&needle, hay)
        };
        assert_eq!(find(r"\w+", false), [0..6, 8..11, 13..16]);
        assert_eq!(find(r"\bмир\b", false), [8..11, 13..16]);
        assert_eq!(find(r"\bир", false), Vec::<Range<usize>>::new());
        assert_eq!(find("привет", true), [0..6]);
        assert_eq!(find("[а-я]{3}", false), [1..4, 8..11, 13..16]);
        assert_eq!(
            find("!.", false),
            Vec::<Range<usize>>::new(),
            "no character"
        );
        assert_eq!(find(r"!(?-u:\xFF)", false), [11..13], "as UTF-8 sees it");
        // A screen in the middle of a document, and a search from inside it.
        let needle = Needle::regex(r"\bмир", false, Charset::Windows1251).unwrap();
        assert_eq!(needle.covered(hay), [8..11, 13..16]);
        assert_eq!(needle.find(hay, 9), Some(13..16));
    }

    // covers: FR-FIND-2
    #[test]
    fn what_cannot_be_a_regex_search() {
        let error = |pattern, charset| Needle::regex(pattern, false, charset).unwrap_err();
        assert_eq!(error("", Charset::Utf8), NeedleError::Empty);
        assert_eq!(error("a*", Charset::Utf8), NeedleError::MatchesEmpty);
        assert_eq!(error("^", Charset::Utf8), NeedleError::MatchesEmpty);
        assert_eq!(
            error("(a", Charset::Utf8).to_string(),
            "not a regex: unclosed group"
        );
        let long = "a".repeat(MAX_NEEDLE + 1);
        assert_eq!(error(&long, Charset::Utf8), NeedleError::TooLong);
        let literal = Needle::new("a", false, Charset::Utf8).unwrap();
        assert_ne!(literal, regex("a", false, MAX_REGEX_MATCH));
    }

    /// The same letters are equal as in UTF-8.
    // covers: FR-FIND-1, FR-ENC-4
    #[test]
    fn ignoring_case_means_the_same_in_every_charset() {
        for charset in &Charset::ALL[1..] {
            let all: Vec<u8> = (0..=u8::MAX).collect();
            let chars = charset.chars(&all).map(|(c, _)| c);
            let chars: Vec<(u8, char)> = all
                .iter()
                .zip(chars)
                .filter_map(|(b, c)| Some((*b, c?)))
                .collect();
            for (_, c) in &chars {
                let text = c.to_string();
                let here = Needle::new(&text, true, *charset).unwrap();
                let utf8 = Needle::new(&text, true, Charset::Utf8).unwrap();
                for (byte, d) in &chars {
                    let expected = utf8.find(d.to_string().as_bytes(), 0).is_some();
                    let found = here.find(&[*byte], 0).is_some();
                    assert_eq!(found, expected, "{c:?} {d:?} in {charset:?}");
                }
            }
        }
    }

    // covers: FR-FIND-5
    #[test]
    fn whole_word_and_multiline_patterns_match_accurately() {
        let mut scratch = Scratch::default();
        let needle = Needle::whole_word("cat", false, false, Charset::Utf8).unwrap();
        let hay = needle.hay(b"concatenate cat scatter _cat cat!", &mut scratch);
        let mut at = 0;
        let mut found = Vec::new();
        let mut work = u64::MAX;
        while let Ok(Some(m)) = needle.find_within(&hay, at, &mut work) {
            found.push(m.clone());
            at = m.end;
        }
        assert_eq!(found, vec![12..15, 29..32]);

        let multi = Needle::regex(r"one\ntwo", false, Charset::Utf8).unwrap();
        let hay = multi.hay(b"zero\none\ntwo\nthree", &mut scratch);
        let mut work = u64::MAX;
        assert_eq!(multi.find_within(&hay, 0, &mut work), Ok(Some(5..12)));
    }
}

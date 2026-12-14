//! What a match is replaced by (ADR-0028).

use std::ops::Range;
use std::sync::Arc;

use regex_automata::PatternID;
use regex_automata::util::captures::Captures;

use crate::needle::{Hay, MAX_NEEDLE, Needle, NeedleError};

/// The text that replaces each match, as bytes of the document's charset and groups of
/// the match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    needle: Arc<Needle>,
    text: String,
    parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Bytes(Vec<u8>),
    Group(usize),
}

impl Replacement {
    /// For the matches of `needle`. For a literal search the text is taken as it is. For
    /// a regex, `$n`, `${n}`, `${name}` and `$name` (the longest name) insert a group,
    /// `$0` is the whole match, `$$` is a `$`, and a `$` that names nothing is itself.
    pub fn new(text: &str, needle: Arc<Needle>) -> Result<Self, NeedleError> {
        if text.len() > MAX_NEEDLE {
            return Err(NeedleError::TooLong);
        }
        let mut parts = Vec::new();
        match needle.regex_groups() {
            None => parts.push(Part::Bytes(text.as_bytes().to_vec())),
            Some(groups) => parse(text, &mut parts, |name| {
                let index = match name.parse::<usize>() {
                    Ok(n) => (n < groups.group_len(PatternID::ZERO)).then_some(n),
                    Err(_) => groups.to_index(PatternID::ZERO, name),
                };
                index.ok_or_else(|| NeedleError::NoSuchGroup(name.to_owned()))
            })?,
        }
        // Into the charset of the document, which may lack a character.
        let charset = needle.charset();
        for part in &mut parts {
            if let Part::Bytes(bytes) = part {
                let text = String::from_utf8_lossy(bytes).into_owned();
                let encoded = charset
                    .encode(&text)
                    .map_err(|c| NeedleError::NoSuchCharacter(c, charset))?;
                *bytes = encoded.into_owned();
            }
        }
        parts.retain(|p| !matches!(p, Part::Bytes(b) if b.is_empty()));
        Ok(Self {
            needle,
            text: text.to_owned(),
            parts,
        })
    }

    /// What it replaces.
    #[must_use]
    pub fn needle(&self) -> &Arc<Needle> {
        &self.needle
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Splits `text` into literal parts and groups, which `group` finds by name or number.
fn parse(
    text: &str,
    parts: &mut Vec<Part>,
    group: impl Fn(&str) -> Result<usize, NeedleError>,
) -> Result<(), NeedleError> {
    let is_name = |c: char| c == '_' || c.is_ascii_alphanumeric();
    let mut literal = String::new();
    let mut rest = text;
    while let Some(i) = rest.find('$') {
        literal.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, next) = if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) if end > 0 => (Some(&braced[..end]), &braced[end + 1..]),
                _ => (None, after),
            }
        } else if let Some(next) = after.strip_prefix('$') {
            literal.push('$');
            rest = next;
            continue;
        } else {
            let end = after.find(|c| !is_name(c)).unwrap_or(after.len());
            ((end > 0).then(|| &after[..end]), &after[end..])
        };
        match name {
            Some(name) => {
                if !literal.is_empty() {
                    parts.push(Part::Bytes(std::mem::take(&mut literal).into_bytes()));
                }
                parts.push(Part::Group(group(name)?));
            }
            None => literal.push('$'),
        }
        rest = next;
    }
    literal.push_str(rest);
    parts.push(Part::Bytes(literal.into_bytes()));
    Ok(())
}

/// Room for the groups of a match, to expand a replacement without allocating.
#[derive(Debug)]
pub struct Groups(Option<Captures>);

impl Replacement {
    /// Room to expand it, from [`expand`](Self::expand) to `expand`.
    #[must_use]
    pub fn groups(&self) -> Groups {
        let has_groups = self.parts.iter().any(|p| matches!(p, Part::Group(_)));
        Groups(has_groups.then(|| self.needle.captures()).flatten())
    }

    /// Appends what replaces `found`, a match of the needle in `hay` that
    /// [`Needle::find_within`] returned. `hay` holds its reach.
    pub fn expand(
        &self,
        groups: &mut Groups,
        hay: &Hay<'_>,
        found: Range<usize>,
        out: &mut Vec<u8>,
    ) {
        let spans = match &mut groups.0 {
            Some(captures) => self.needle.groups(hay, found.start, captures),
            None => Vec::new(),
        };
        for part in &self.parts {
            match part {
                Part::Bytes(bytes) => out.extend_from_slice(bytes),
                Part::Group(i) => {
                    if let Some(Some(range)) = spans.get(*i) {
                        out.extend_from_slice(&hay.bytes()[range.clone()]);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use otworz_text::charset::Charset;

    use super::*;
    use crate::needle::Scratch;

    /// Replaces every match of `pattern` in `text`, as Replace All does.
    fn replace_all(
        pattern: &str,
        regex: bool,
        with: &str,
        text: &[u8],
        charset: Charset,
    ) -> Vec<u8> {
        let needle = Arc::new(
            if regex {
                Needle::regex(pattern, false, charset)
            } else {
                Needle::new(pattern, false, charset)
            }
            .unwrap(),
        );
        let replacement = Replacement::new(with, needle.clone()).unwrap();
        let mut groups = replacement.groups();
        let mut scratch = Scratch::default();
        let hay = needle.hay(text, &mut scratch);
        let (mut out, mut at) = (Vec::new(), 0);
        while let Some(m) = needle.find_within(&hay, at, &mut u64::MAX.clone()).unwrap() {
            out.extend_from_slice(&text[at..m.start]);
            replacement.expand(&mut groups, &hay, m.clone(), &mut out);
            at = m.end;
        }
        out.extend_from_slice(&text[at..]);
        out
    }

    fn utf8(pattern: &str, with: &str, text: &str) -> String {
        let out = replace_all(pattern, true, with, text.as_bytes(), Charset::Utf8);
        String::from_utf8(out).unwrap()
    }

    // covers: FR-FIND-4
    #[test]
    fn groups_by_number_and_name() {
        assert_eq!(
            utf8(r"(\w+)@(\w+)", "$2 at $1", "me@home, you@work"),
            "home at me, work at you"
        );
        assert_eq!(
            utf8(r"(?<y>\d{4})-(?<m>\d\d)", "${m}/$y", "2026-12"),
            "12/2026"
        );
        assert_eq!(utf8(r"(a)", "[$0$1]", "xay"), "x[aa]y");
        // The longest name: `$1a` is a group named "1a", so `${1}a` is needed.
        assert_eq!(utf8(r"(a)", "${1}b", "a"), "ab");
        assert_eq!(utf8(r"a", "$$ $ $. ${", "a"), "$ $ $. ${");
        assert_eq!(
            utf8(r"(a)|(b)", "<$2>", "ab"),
            "<><b>",
            "a group that did not match"
        );
        let needle = Arc::new(Needle::regex("(a)", false, Charset::Utf8).unwrap());
        let error = Replacement::new("$1a", needle.clone()).unwrap_err();
        assert_eq!(error.to_string(), "the regex has no group “1a”");
        assert!(Replacement::new("$2", needle).is_err());
    }

    // covers: FR-FIND-4
    #[test]
    fn literal_text_is_taken_as_it_is() {
        let out = replace_all("a.b", false, "$1 $$", b"xa.by", Charset::Utf8);
        assert_eq!(out, b"x$1 $$y");
    }

    /// Groups are the file's own bytes, and the text is in its charset.
    // covers: FR-FIND-4, FR-ENC-4
    #[test]
    fn replacing_in_a_one_byte_charset() {
        // "мир и мир" in Windows-1251, with a byte that has no character.
        let text = b"\xec\xe8\xf0 \xe8 \xec\xe8\xf0\x98";
        let out = replace_all(r"(\w)ир", true, "[$1ор]", text, Charset::Windows1251);
        assert_eq!(out, b"[\xec\xee\xf0] \xe8 [\xec\xee\xf0]\x98");
        let needle = Arc::new(Needle::regex("a", false, Charset::Windows1251).unwrap());
        let error = Replacement::new("世", needle).unwrap_err();
        assert_eq!(
            error,
            NeedleError::NoSuchCharacter('世', Charset::Windows1251)
        );
    }
}

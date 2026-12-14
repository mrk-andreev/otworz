//! Finds out which charset a file that is not UTF-8 is in (ADR-0020).
//!
//! Every byte is a character in these charsets, so nothing in the bytes rules one of them
//! out. But text in a wrong charset has letters that its language does not have, or has
//! them in strange places. So this asks for each language and charset how likely the text
//! is, and answers only if one of them is clearly the best and also fits by itself.

use super::{Charset, MACROMAN, Table, WINDOWS1252, languages::LANGUAGES};

/// Pairs of bytes of which at least one is not ASCII say all that is needed. So the
/// memory does not depend on the length of the text, nor the result on how it was cut.
#[derive(Debug)]
pub struct Detector {
    /// How often a byte follows another. Empty while there is only ASCII.
    pairs: Vec<u32>,
    last: u8,
    len: u64,
    controls: u64,
    has_zero: bool,
}

impl Default for Detector {
    fn default() -> Self {
        Self {
            pairs: Vec::new(),
            last: b'\n', // a text starts like a line
            len: 0,
            controls: 0,
            has_zero: false,
        }
    }
}

/// Natural logarithms of how much more likely the best answer must be: than the next one,
/// and than bytes without any meaning.
const MARGIN: f32 = 3.;
const ABOVE_CHANCE: f32 = 1.;
/// The same for each byte that is not ASCII. Other encodings can fit by accident in many
/// small steps.
const ABOVE_CHANCE_PER_BYTE: f32 = 0.5;

impl Detector {
    /// Takes the next part of the text.
    pub fn add(&mut self, bytes: &[u8]) {
        self.len += bytes.len() as u64;
        self.has_zero |= memchr::memchr(0, bytes).is_some();
        let is_control = |b: &&u8| matches!(b, 1..=8 | 14..=26 | 28..=31 | 127);
        self.controls += bytes.iter().filter(is_control).count() as u64;
        if bytes.is_ascii() && self.last.is_ascii() {
            self.last = bytes.last().copied().unwrap_or(self.last);
            return;
        }
        if self.pairs.is_empty() {
            self.pairs = vec![0; 1 << 16];
        }
        for b in bytes {
            let pair = usize::from(self.last) << 8 | usize::from(*b);
            self.pairs[pair] = self.pairs[pair].saturating_add(1);
            self.last = *b;
        }
    }

    /// What all of the text is in, if that is clear. Never UTF-8, which needs no guess.
    #[must_use]
    pub fn guess(&self) -> Option<Charset> {
        let pairs = self.pairs();
        if pairs.is_empty() || self.is_binary(&pairs) || is_damaged_utf8(&pairs) {
            return None;
        }
        // The best language for each table.
        let mut found: Vec<(Candidate, f32)> = Vec::new();
        for language in LANGUAGES {
            for candidate in language.family.candidates() {
                let score = candidate.prior + Fit::new(language, candidate.table).score(&pairs);
                match found.iter_mut().find(|(c, _)| c.table == candidate.table) {
                    Some((_, best)) => *best = best.max(score),
                    None => found.push((*candidate, score)),
                }
            }
        }
        let (best, score) = found
            .iter()
            .copied()
            .reduce(|a, b| if b.1 > a.1 { b } else { a })?;

        // Charsets that show this text in the same way are no rivals.
        let mut used = [false; 128];
        for pair in &pairs {
            for b in [pair.first, pair.second] {
                if let Some(high) = b.checked_sub(0x80) {
                    used[usize::from(high)] = true;
                }
            }
        }
        let is_same = |table: &Table| {
            let chars = table.iter().zip(best.table).zip(used);
            chars.into_iter().all(|((a, b), used)| !used || a == b)
        };
        let rivals = found.iter().filter(|(c, _)| !is_same(c.table));
        let rival = rivals.map(|(_, score)| *score).fold(f32::MIN, f32::max);

        let high = pairs.iter().filter(|p| !p.second.is_ascii());
        let high = high.map(|p| p.count).sum::<f32>();
        let above_chance = score + high * 128_f32.ln();
        if score - rival < MARGIN
            || above_chance < ABOVE_CHANCE.max(ABOVE_CHANCE_PER_BYTE * high)
            || best.charset.is_none()
        {
            return None;
        }
        // The usual one of them.
        let mut all = Charset::ALL.into_iter();
        all.find(|c| c.table().is_some_and(is_same))
    }

    /// Those with a byte that is not ASCII, and the end of the text.
    fn pairs(&self) -> Vec<Pair> {
        let pair = |(i, count): (usize, &u32)| Pair {
            first: (i >> 8) as u8,
            second: i as u8,
            count: *count as f32,
        };
        let last = Pair {
            first: self.last,
            second: b'\n',
            count: 1.,
        };
        let pairs = self.pairs.iter().enumerate().map(pair).chain([last]);
        pairs
            .filter(|p| p.count > 0. && !(p.first.is_ascii() && p.second.is_ascii()))
            .collect()
    }

    /// Pictures can have few control characters, but text has no zeros. Nor does it repeat
    /// 0xff, which is the most usual byte to fill a gap with.
    fn is_binary(&self, pairs: &[Pair]) -> bool {
        let high = pairs.iter().filter(|p| !p.second.is_ascii());
        let high = high.map(|p| p.count).sum::<f32>();
        let is_filler = |p: &&Pair| p.first == 0xff && p.second == 0xff;
        let filler = pairs.iter().find(is_filler).map_or(0., |p| p.count);
        self.has_zero || self.controls * 100 > self.len || filler * 10. > high
    }
}

#[derive(Clone, Copy, Debug)]
struct Pair {
    first: u8,
    second: u8,
    count: f32,
}

/// Whether more bytes form characters of UTF-8 than do not. Single invalid bytes in a log
/// do not change what the rest of it is.
fn is_damaged_utf8(pairs: &[Pair]) -> bool {
    let (mut valid, mut invalid) = (0., 0.);
    for pair in pairs {
        let is_start = (0xc2..0xf5).contains(&pair.first);
        let continues = (0x80..0xc0).contains(&pair.second);
        if is_start && continues {
            valid += pair.count;
        } else if is_start || (continues && pair.first.is_ascii()) {
            invalid += pair.count;
        }
    }
    valid > invalid
}

/// Measured, see `languages.rs`.
pub(super) struct Language {
    pub family: Family,
    /// The letters that are not ASCII, in lower case. Rare ones are left out.
    pub letters: &'static [Letter],
    /// How many of 100 characters that are not ASCII are no letters.
    pub symbols: u8,
    /// How much more likely than by chance a letter from `a` to `z` is before and after
    /// those letters: the natural logarithm times 32. Empty if such words do not exist.
    pub before: &'static [i8],
    pub after: &'static [i8],
}

pub(super) struct Letter(
    pub char,
    /// How many of 10,000 it is.
    pub u16,
    /// In how many of 100 cases another letter is before it.
    pub u8,
    /// And after it.
    pub u8,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Family {
    Western,
    CentralEuropean,
    Cyrillic,
    Greek,
    Turkish,
    Baltic,
    Hebrew,
}

#[derive(Clone, Copy)]
struct Candidate {
    /// `None`: it is recognized only so that it is not mistaken for another one.
    charset: Option<Charset>,
    table: &'static Table,
    /// The logarithm of how common it is, roughly. Decides when there is little text.
    prior: f32,
}

impl Candidate {
    const fn new(charset: Charset, prior: f32) -> Self {
        let Some(table) = charset.table() else {
            panic!("UTF-8 is not a candidate");
        };
        Self {
            charset: Some(charset),
            table,
            prior,
        }
    }

    const fn other(table: &'static Table) -> Self {
        Self {
            charset: None,
            table,
            prior: -1.,
        }
    }
}

impl Family {
    fn candidates(self) -> &'static [Candidate] {
        const WESTERN: &[Candidate] = &[
            Candidate::new(Charset::Windows1252, 0.),
            Candidate::new(Charset::Iso8859_15, -0.5),
            Candidate::new(Charset::MacRoman, -1.5),
            Candidate::new(Charset::Cp437, -1.5),
        ];
        const CENTRAL_EUROPEAN: &[Candidate] = &[
            Candidate::new(Charset::Windows1250, -0.5),
            Candidate::new(Charset::Iso8859_2, -0.5),
        ];
        const CYRILLIC: &[Candidate] = &[
            Candidate::new(Charset::Windows1251, 0.),
            Candidate::new(Charset::Koi8R, -1.),
            Candidate::new(Charset::Koi8U, -1.),
            Candidate::new(Charset::Cp866, -1.),
            Candidate::other(&MAC_CYRILLIC),
        ];
        match self {
            Self::Western => WESTERN,
            Self::CentralEuropean => CENTRAL_EUROPEAN,
            Self::Cyrillic => CYRILLIC,
            Self::Greek => const { &[Candidate::new(Charset::Windows1253, -0.5)] },
            Self::Turkish => const { &[Candidate::new(Charset::Windows1254, -0.5)] },
            Self::Baltic => const { &[Candidate::new(Charset::Windows1257, -0.5)] },
            Self::Hebrew => const { &[Candidate::other(&WINDOWS1255)] },
        }
    }

    fn is_latin(self) -> bool {
        matches!(
            self,
            Self::Western | Self::CentralEuropean | Self::Turkish | Self::Baltic
        )
    }
}

/// Like Windows-1251, but with the capitals elsewhere.
static MAC_CYRILLIC: Table = {
    let mut table = MACROMAN; // the same symbols, nearly
    let mut i = 0;
    while i < 32 {
        table[i] = 0x0410 + i as u16;
        table[96 + i] = 0x0430 + i as u16;
        i += 1;
    }
    table[0xa1 - 0x80] = 0x00b0;
    table[0xa7 - 0x80] = 0x0406;
    table[0xb4 - 0x80] = 0x0456;
    table[0xb8 - 0x80] = 0x0404;
    table[0xb9 - 0x80] = 0x0454;
    table[0xba - 0x80] = 0x0407;
    table[0xbb - 0x80] = 0x0457;
    table[0xdc - 0x80] = 0x2116;
    table[0xdd - 0x80] = 0x0401;
    table[0xde - 0x80] = 0x0451;
    table[0xdf - 0x80] = 0x044f;
    table[0xff - 0x80] = 0x20ac;
    table
};

/// Hebrew, without the vowel points.
static WINDOWS1255: Table = {
    let mut table = WINDOWS1252;
    let mut i = 0xc0 - 0x80;
    while i < 128 {
        table[i] = match i {
            0x60..=0x7a => 0x05d0 + (i - 0x60) as u16,
            _ => 0,
        };
        i += 1;
    }
    table
};

/// Symbols of ordinary text: how common they are, and in how many of 100 cases a letter is
/// before and after them. Estimates.
const SYMBOLS: &[(char, f32, u8, u8)] = &[
    ('’', 20., 90, 60),
    ('“', 8., 35, 60), // closes a quote in German
    ('”', 8., 90, 5),
    ('–', 6., 15, 15),
    ('—', 5., 15, 15),
    ('…', 5., 90, 5),
    ('«', 4., 5, 95),
    ('»', 4., 90, 5),
    ('\u{a0}', 6., 50, 50),
    ('©', 3., 15, 15),
    ('°', 3., 15, 15),
    ('‘', 3., 5, 95),
    ('„', 2., 5, 95),
    ('•', 2., 15, 15),
    ('€', 2., 15, 15),
    ('®', 1., 15, 15),
    ('§', 1., 15, 15),
    ('£', 1., 15, 15),
    ('·', 1., 15, 15),
    ('™', 1., 15, 15),
    ('№', 1., 15, 15),
    ('½', 0.5, 15, 15),
    ('²', 0.5, 15, 15),
    ('´', 0.5, 15, 15),
    ('¿', 0.5, 15, 15),
    ('¡', 0.5, 15, 15),
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    Lower,
    Upper,
    #[default]
    Other,
}

/// What a byte is in one charset and one language.
#[derive(Clone, Copy, Default)]
struct Meaning {
    kind: Kind,
    /// Of `a` to `z`, so not for the other bytes.
    letter: Option<u8>,
    /// The rest are logarithms. By itself:
    alone: f32,
    /// With another character or a letter before it, and the same after it.
    before: [f32; 2],
    after: [f32; 2],
}

/// How well a text fits one language in one charset.
struct Fit {
    language: &'static Language,
    meanings: [Meaning; 256],
}

impl Fit {
    fn new(language: &'static Language, table: &Table) -> Self {
        let total: f32 = SYMBOLS.iter().map(|(_, weight, ..)| weight).sum();
        let symbols = f32::from(language.symbols) / 100.;
        let mut meanings = [Meaning::default(); 256];
        for byte in 0..=u8::MAX {
            let meaning = &mut meanings[usize::from(byte)];
            let Some(c) = Charset::char_of(table, byte) else {
                meaning.alone = 1e-6_f32.ln();
                continue;
            };
            let is_letter = c.is_alphabetic() && !matches!(c, 'ª' | 'º');
            meaning.kind = match (is_letter, c.is_uppercase()) {
                (false, _) => Kind::Other,
                (true, false) => Kind::Lower,
                (true, true) => Kind::Upper,
            };
            if byte.is_ascii() {
                let letter = byte.to_ascii_lowercase().wrapping_sub(b'a');
                meaning.letter = Some(letter).filter(|l| *l < 26);
                continue;
            }
            // How likely it is, and a letter before and after it.
            let (chance, around) = if is_letter {
                let lower = c.to_lowercase().next();
                let known = language.letters.iter().find(|l| Some(l.0) == lower);
                let case = if meaning.kind == Kind::Upper {
                    0.25
                } else {
                    0.75
                };
                known.map_or((1e-5, None), |Letter(_, share, before, after)| {
                    let share = f32::from(*share) / 1e4;
                    (
                        (1. - symbols) * share * case + 1e-5,
                        Some((*before, *after)),
                    )
                })
            } else {
                let known = SYMBOLS.iter().find(|s| s.0 == c);
                match (known, c) {
                    // A space in DOS 437, but much more often a sign that this is no text.
                    _ if byte == 0xff => (1e-4, None),
                    (Some((_, weight, before, after)), _) => {
                        let chance = symbols * weight / total + 1e-4;
                        (chance, Some((*before, *after)))
                    }
                    // Lines and boxes in DOS programs.
                    (None, '\u{2500}'..='\u{25a0}') => (6e-4, None),
                    (None, _) => (1e-4, Some((15, 15))),
                }
            };
            meaning.alone = chance.ln();
            if let Some((before, after)) = around {
                let sides = |percent: u8| {
                    let share = f32::from(percent.clamp(1, 99)) / 100.;
                    [(2. * (1. - share)).ln(), (2. * share).ln()]
                };
                meaning.before = sides(before);
                meaning.after = sides(after);
            }
        }
        Self { language, meanings }
    }

    /// The logarithm of how likely the bytes are that are not ASCII.
    fn score(&self, pairs: &[Pair]) -> f32 {
        let rare = 0.01_f32.ln();
        let seldom = 0.2_f32.ln();
        let is_latin = self.language.family.is_latin();
        // Counts less than it could, because neighbours depend on the letter as well.
        let near = |weights: &[i8], letter: Option<u8>| {
            let weight = letter.and_then(|l| weights.get(usize::from(l)));
            weight.map_or(0., |w| f32::from(*w) / 64.)
        };
        let score = |pair: &Pair| {
            let [a, b] = [pair.first, pair.second].map(|b| self.meanings[usize::from(b)]);
            let [a_is_letter, b_is_letter] = [a, b].map(|m| m.kind != Kind::Other);
            let mut score = 0.;
            if !pair.second.is_ascii() {
                score += b.alone + b.before[usize::from(a_is_letter)];
                if b_is_letter {
                    score += near(self.language.before, a.letter);
                }
            }
            if !pair.first.is_ascii() {
                score += a.after[usize::from(b_is_letter)];
                if a_is_letter {
                    score += near(self.language.after, b.letter);
                }
            }
            if a_is_letter && b_is_letter {
                if a.kind == Kind::Lower && b.kind == Kind::Upper {
                    score += rare;
                }
                let both_high = !pair.first.is_ascii() && !pair.second.is_ascii();
                if both_high && is_latin {
                    score += seldom;
                }
                // Words are not written in two alphabets.
                if !both_high && !is_latin {
                    score += rare;
                }
            }
            score * pair.count
        };
        pairs.iter().map(score).sum()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn guess(bytes: &[u8]) -> Option<Charset> {
        let mut detector = Detector::default();
        detector.add(bytes);
        detector.guess()
    }

    const WESTERN: &[Charset] = &[
        Charset::Windows1252,
        Charset::Iso8859_15,
        Charset::MacRoman,
        Charset::Cp437,
    ];
    const CENTRAL_EUROPEAN: &[Charset] = &[Charset::Windows1250, Charset::Iso8859_2];
    const CYRILLIC: &[Charset] = &[
        Charset::Windows1251,
        Charset::Koi8R,
        Charset::Koi8U,
        Charset::Cp866,
    ];

    // covers: FR-ENC-7
    #[test]
    fn all_charsets_are_recognized() {
        let texts: &[(&[Charset], &str)] = &[
            (
                WESTERN,
                "Über die Brücke fährt früh am Morgen ein großer, schöner Bus.",
            ),
            (
                WESTERN,
                "Le garçon a déjà mangé la crème brûlée près de la fenêtre.",
            ),
            (
                WESTERN,
                "El niño cumplió tres años y mañana irá al jardín con mamá.",
            ),
            (
                WESTERN,
                "Perché la città è così bella? Andrò lunedì, poi tornerò giù.",
            ),
            (
                WESTERN,
                "Vår gäst åkte över sjön på lördag och åt smörgås i båten.",
            ),
            (
                CENTRAL_EUROPEAN,
                "Zażółć gęślą jaźń, a potem wróć już do łóżka, proszę.",
            ),
            (
                CENTRAL_EUROPEAN,
                "Příliš žluťoučký kůň úpěl ďábelské ódy, říkal děda.",
            ),
            (
                CENTRAL_EUROPEAN,
                "Árvíztűrő tükörfúrógép, öt hűtőházból kértünk színhúst.",
            ),
            (
                CYRILLIC,
                "Съешь же ещё этих мягких французских булок, да выпей чаю.",
            ),
            (
                &CYRILLIC[..1],
                "Жебракують філософи при ґанку церкви в Гадячі, їхні є.",
            ),
            (
                &CYRILLIC[2..3],
                "Жебракують філософи при ґанку церкви в Гадячі, їхні є.",
            ),
            (
                &[Charset::Windows1253],
                "Ξεσκεπάζω την ψυχοφθόρα βδελυγμία, είπε ο γιατρός.",
            ),
            (
                &[Charset::Windows1254],
                "Pijamalı hasta yağız şoföre çabucak güvendi, değil mi?",
            ),
            (
                &[Charset::Windows1257],
                "Įlinkdama fechtuotojo špaga sublykčiojusi pragręžė apvalų.",
            ),
            (
                &[Charset::Windows1257],
                "Glāžšķūņa rūķīši dzērumā čiepj Baha koncertflīģeļu vākus.",
            ),
        ];
        for (charsets, text) in texts {
            for charset in *charsets {
                let bytes = charset.encode(text).unwrap();
                let found = guess(&bytes).map(|c| c.decode(&bytes));
                assert_eq!(found.as_deref(), Some(*text), "{}", charset.name());
            }
        }
        // One word is enough if it is clear, and quotes are enough in English.
        assert_eq!(
            guess(b"\xcf\xf0\xe8\xe2\xe5\xf2"),
            Some(Charset::Windows1251)
        );
        let english = b"It\x92s what they call \x93plain text\x94. Isn\x92t it?";
        assert_eq!(guess(english), Some(Charset::Windows1252));
    }

    // covers: FR-ENC-7
    #[test]
    fn what_is_not_clear_is_not_guessed() {
        let hebrew =
            b"\xf9\xec\xe5\xed \xf2\xe5\xec\xed, \xee\xe4 \xf9\xec\xe5\xee\xea \xe4\xe9\xe5\xed?";
        // "Windows" and other words in Shift-JIS.
        let japanese = b"\x83E\x83B\x83\x93\x83h\x83E\x82\xf0\x95\xc2\x82\xb6\x82\xe9";
        let binary: Vec<u8> = (0..4000_u32).map(|i| (i * i / 7) as u8).collect();
        let utf8_log = "Найдено: Привет, мир\n".repeat(3) + "\u{fffd}";
        let mut damaged = utf8_log.into_bytes();
        damaged.truncate(damaged.len() - 1);
        for bytes in [
            &b""[..],
            b"plain",
            b"\xff",
            b"a,b\n\xff\xff\xff\xff,\xff\xff\n",
            b"a \x81\x8d\x8f\x90 b",
            &[&b"picture\0"[..], &[0xff; 300]].concat(),
            hebrew,
            japanese,
            &binary,
            &damaged,
        ] {
            assert_eq!(guess(bytes), None, "{bytes:x?}");
        }
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(256))]
        // covers: FR-ENC-7
        #[test]
        fn the_parts_of_a_text_do_not_matter(
            bytes in prop::collection::vec(any::<u8>(), 0..300),
            cuts in prop::collection::vec(any::<prop::sample::Index>(), 3),
        ) {
            let mut detector = Detector::default();
            let mut cuts: Vec<_> = cuts.iter().map(|cut| cut.index(bytes.len() + 1)).collect();
            cuts.sort_unstable();
            let mut from = 0;
            for to in cuts.into_iter().chain([bytes.len()]) {
                detector.add(&bytes[from..to]);
                from = to;
            }
            let mut whole = Detector::default();
            whole.add(&bytes);
            prop_assert_eq!(detector.last, whole.last);
            let pairs = |d: &Detector| {
                let pairs = d.pairs().into_iter();
                pairs.map(|p| (p.first, p.second, p.count as u32)).collect::<Vec<_>>()
            };
            prop_assert_eq!(pairs(&detector), pairs(&whole));
            prop_assert_eq!(detector.guess(), whole.guess());
        }
    }
}

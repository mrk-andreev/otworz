//! Recognizes words of a fixed list, also when the input is cut inside a word.

use crate::Class;

/// A word of a list, and what it is.
pub type Entry = (&'static str, Class);

/// A list, with what is needed to reject most other words without a comparison.
#[derive(Debug)]
pub struct Words {
    /// Sorted by word.
    list: &'static [Entry],
    /// By first byte: the index of the first entry.
    starts: [u8; 128],
    /// By first byte: the bit `1 << n` is set if there is an entry of `n` bytes.
    lengths: [u32; 128],
}

impl Words {
    /// A word that the index cannot hold is an error when compiling.
    pub const fn new(list: &'static [Entry]) -> Self {
        assert!(list.len() < u8::MAX as usize);
        let mut starts = [0; 128];
        let mut lengths = [0; 128];
        let mut i = list.len();
        while i > 0 {
            i -= 1;
            let word = list[i].0.as_bytes();
            starts[word[0] as usize] = i as u8;
            lengths[word[0] as usize] |= 1 << word.len();
        }
        Self {
            list,
            starts,
            lengths,
        }
    }

    pub fn get(&self, index: u8) -> Option<&'static Entry> {
        self.list.get(usize::from(index))
    }

    pub fn find(&self, word: &[u8]) -> Option<&'static Entry> {
        let first = usize::from(*word.first()?);
        let lengths = *self.lengths.get(first)?;
        if word.len() >= 32 || lengths & (1 << word.len()) == 0 {
            return None;
        }
        let rest = &self.list[usize::from(self.starts[first])..];
        let mut same = rest.iter().take_while(|(w, _)| w.as_bytes()[0] == word[0]);
        same.find(|(w, _)| w.as_bytes() == word)
    }
}

/// The part of a word seen so far: the first `len` bytes of the list's entry `index`, or
/// something that no entry starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    index: u8,
    len: u8,
}

impl Prefix {
    pub const EMPTY: Self = Self { index: 0, len: 0 };
    pub const UNKNOWN: Self = Self {
        index: u8::MAX,
        len: 0,
    };

    pub fn then(self, words: &Words, bytes: &[u8]) -> Self {
        bytes.iter().fold(self, |prefix, b| prefix.step(words, *b))
    }

    pub fn step(self, words: &Words, next: u8) -> Self {
        let len = usize::from(self.len);
        let Some((word, _)) = words.list.get(usize::from(self.index)) else {
            return Self::UNKNOWN;
        };
        let seen = &word.as_bytes()[..len];
        let rest = words.list.iter().enumerate().skip(usize::from(self.index));
        rest.take_while(|(_, (word, _))| word.as_bytes().starts_with(seen))
            .find(|(_, (word, _))| word.as_bytes().get(len) == Some(&next))
            .map_or(Self::UNKNOWN, |(index, _)| Self {
                index: index as u8,
                len: self.len + 1,
            })
    }

    /// The entry that equals the word, if it ends here.
    pub fn entry(self, words: &Words) -> Option<&'static Entry> {
        let entry = words.list.get(usize::from(self.index))?;
        (entry.0.len() == usize::from(self.len)).then_some(entry)
    }

    /// The index of [`entry`](Self::entry), for [`Words::get`].
    pub fn index(self, words: &Words) -> Option<u8> {
        self.entry(words).map(|_| self.index)
    }
}

/// Stands for a word that ends something, such as the delimiter of a raw string. Another
/// word has the same value once in 16 million.
pub type Hash = [u8; 3];

/// Of no bytes, and of nothing else.
pub const NO_HASH: Hash = [0; 3];

pub fn hash(seen: Hash, next: u8) -> Hash {
    let [a, b, c] = seen;
    let n = u32::from_le_bytes([a, b, c, 0]);
    let n = n.wrapping_mul(16_777_619);
    let n = n.wrapping_add(u32::from(next) + 1);
    match n.to_le_bytes() {
        [0, 0, 0, _] => [1, 0, 0],
        [a, b, c, _] => [a, b, c],
    }
}

/// Length of the word at the start of `bytes`. Non-ASCII characters count as letters.
pub fn word_len(bytes: &[u8]) -> usize {
    let end = bytes.iter().position(|b| !is_word(*b));
    end.unwrap_or(bytes.len())
}

pub fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

#[cfg(test)]
pub fn check(words: &Words) {
    assert!(words.list.is_sorted_by(|a, b| a.0 < b.0));
    for (word, class) in words.list {
        let prefix = Prefix::EMPTY.then(words, word.as_bytes());
        assert_eq!(prefix.entry(words), Some(&(*word, *class)));
        assert_eq!(words.find(word.as_bytes()), Some(&(*word, *class)));
        assert_eq!(prefix.then(words, b"~").entry(words), None);
    }
}

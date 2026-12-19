//! Screen rows without a full-file scan.
//!
//! A row starts at offset 0, after every `\n`, and at a *forced break* inside a long
//! line. Forced breaks come from the multiples `m` of [`BREAK`] whose preceding
//! `BREAK` bytes contain no `\n`; the break is moved back by up to 3 bytes so that it
//! does not split a UTF-8 character.
//!
//! The rule is local, so it can be evaluated anywhere in a file of any size:
//! - a row is at most [`MAX_ROW_LEN`] bytes, even in a 1 GiB single-line file;
//! - row starts computed from any window equal those computed from the whole file, so
//!   scrolling up, scrolling down and jumping all agree.
//!
//! With soft wrap the breaks are [`WRAP_BREAK`] apart instead, and the text between them
//! is wrapped (ADR-0033): far apart, so that lines shorter than that wrap as a whole.

use std::ops::Range;

/// Spacing of forced breaks, and the lookback needed to decide one.
pub const BREAK: u64 = 512;
/// Longest possible row: the next multiple, one more `BREAK`, and the 3-byte shift.
pub const MAX_ROW_LEN: u64 = 2 * BREAK + 3;
/// Spacing of forced breaks while rows are soft-wrapped.
pub const WRAP_BREAK: u64 = 8 << 10;
/// Longest text between two breaks while rows are soft-wrapped, and so the longest
/// wrapped row.
pub const WRAP_MAX_ROW_LEN: u64 = 2 * WRAP_BREAK + 3;
/// Bytes after `to` that can influence a break at or before `to`.
const LOOKAHEAD: u64 = 4;

/// The bytes [`row_starts`] needs to find the row starts in `from..=to`.
#[must_use]
pub fn window(size: u64, from: u64, to: u64) -> Range<u64> {
    window_every(BREAK, size, from, to)
}

/// [`window`] for breaks `every` bytes apart.
#[must_use]
pub fn window_every(every: u64, size: u64, from: u64, to: u64) -> Range<u64> {
    from.saturating_sub(every)..to.saturating_add(LOOKAHEAD).min(size)
}

/// All row starts `s` with `from <= s <= to`, in order. `buf` must hold exactly the
/// bytes of [`window`]`(size, from, to)`.
///
/// `size` itself is a row start if the file ends with `\n` (the empty last line).
#[must_use]
pub fn row_starts(buf: &[u8], size: u64, from: u64, to: u64) -> Vec<u64> {
    row_starts_every(BREAK, buf, size, from, to)
}

/// [`row_starts`] for breaks `every` bytes apart, at least 4. `buf` must hold exactly
/// the bytes of [`window_every`]`(every, size, from, to)`.
#[must_use]
pub fn row_starts_every(every: u64, buf: &[u8], size: u64, from: u64, to: u64) -> Vec<u64> {
    let to = to.min(size);
    let win = window_every(every, size, from, to);
    assert_eq!(buf.len() as u64, win.end.saturating_sub(win.start));
    let at = |offset: u64| (offset - win.start) as usize;
    let mut out = Vec::new();
    if from == 0 {
        out.push(0);
    }
    if from > to {
        return out;
    }
    let newlines = &buf[at(from.saturating_sub(1))..at(to)];
    let first = from.saturating_sub(1) + 1;
    out.extend(memchr::memchr_iter(b'\n', newlines).map(|i| first + i as u64));

    let mut m = from.div_ceil(every).max(1) * every;
    while m < size && m <= to + 3 {
        if memchr::memchr(b'\n', &buf[at(m - every)..at(m)]).is_none() {
            let start = m - split_char_len(&buf[..=at(m)]);
            if (from..=to).contains(&start) {
                out.push(start);
            }
        }
        m += every;
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// How many bytes before the last byte of `buf` the UTF-8 character containing that
/// byte starts; 0 if it starts a character or is not part of a valid one.
fn split_char_len(buf: &[u8]) -> u64 {
    let last = buf.len() - 1;
    for back in 0..=3.min(last) {
        let expected = match buf[last - back] {
            0x80..=0xBF => continue, // continuation byte: keep looking for the lead
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return 0,
        };
        return if back < expected { back as u64 } else { 0 };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn all(file: &[u8]) -> Vec<u64> {
        let size = file.len() as u64;
        row_starts(file, size, 0, size)
    }

    fn file() -> impl Strategy<Value = Vec<u8>> {
        let line = prop_oneof![
            3 => prop::collection::vec(b'a'..=b'z', 0..40),
            2 => prop::collection::vec(b'a'..=b'z', 400..2500),
            2 => (0..4usize, 100..900usize)
                .prop_map(|(shift, n)| ["x".repeat(shift), "я世🎉".repeat(n / 3)].concat().into_bytes()),
            1 => prop::collection::vec(0x80..=0xFFu8, 400..1500), // invalid UTF-8
        ];
        (prop::collection::vec(line, 0..10), any::<bool>()).prop_map(|(lines, newline_at_end)| {
            let mut v = lines.join(&b'\n');
            if newline_at_end {
                v.push(b'\n');
            }
            v
        })
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(2000))]

        // covers: FR-VIEW-5
        #[test]
        fn rows_are_bounded_and_every_newline_ends_one(f in file()) {
            let mut s = all(&f);
            prop_assert_eq!(s[0], 0);
            for (i, _) in f.iter().enumerate().filter(|(_, b)| **b == b'\n') {
                prop_assert!(s.binary_search(&(i as u64 + 1)).is_ok());
            }
            s.push(f.len() as u64);
            for w in s.windows(2) {
                prop_assert!(w[1] - w[0] <= MAX_ROW_LEN, "row {}..{}", w[0], w[1]);
            }
        }

        // covers: FR-VIEW-2
        #[test]
        fn any_window_agrees_with_the_whole_file(f in file(), a in 0.0..=1.0f64, b in 0.0..=1.0f64) {
            let size = f.len() as u64;
            let (a, b) = ((a * size as f64) as u64, (b * size as f64) as u64);
            let (from, to) = (a.min(b), a.max(b));
            let win = window(size, from, to);
            let got = row_starts(&f[win.start as usize..win.end as usize], size, from, to);
            let expected: Vec<u64> =
                all(&f).into_iter().filter(|s| (from..=to).contains(s)).collect();
            prop_assert_eq!(got, expected);
        }

        /// Other spacings, as soft wrap uses, keep both properties.
        // covers: FR-VIEW-2, FR-VIEW-5, FR-VIEW-6
        #[test]
        fn other_spacings_are_bounded_and_local(
            f in file(),
            every in prop_oneof![Just(4u64), Just(100), Just(700)],
            a in 0.0..=1.0f64,
            b in 0.0..=1.0f64,
        ) {
            let size = f.len() as u64;
            let mut whole = row_starts_every(every, &f, size, 0, size);
            let (a, b) = ((a * size as f64) as u64, (b * size as f64) as u64);
            let (from, to) = (a.min(b), a.max(b));
            let win = window_every(every, size, from, to);
            let got =
                row_starts_every(every, &f[win.start as usize..win.end as usize], size, from, to);
            let expected: Vec<u64> =
                whole.iter().copied().filter(|s| (from..=to).contains(s)).collect();
            prop_assert_eq!(got, expected);
            whole.push(size);
            for w in whole.windows(2) {
                prop_assert!(w[1] - w[0] <= 2 * every + 3, "row {}..{}", w[0], w[1]);
            }
        }

        #[test]
        fn breaks_never_split_a_character(shift in 0..8usize, n in 200..900usize) {
            let text = ["x".repeat(shift), "я世🎉".repeat(n)].concat();
            for s in all(text.as_bytes()) {
                prop_assert!(text.is_char_boundary(s as usize), "split at {s}");
            }
        }
    }

    #[test]
    fn examples() {
        assert_eq!(all(b""), [0]);
        assert_eq!(all(b"ab\ncd"), [0, 3]);
        assert_eq!(all(b"ab\n"), [0, 3]);
        assert_eq!(all(&[b'x'; 1300]), [0, 512, 1024]);
        // The newline at 2 is within the lookback of 512, so the first break is 1024.
        assert_eq!(
            all(&[b"hi\n".as_slice(), &[b'x'; 1300]].concat()),
            [0, 3, 1024]
        );
    }
}

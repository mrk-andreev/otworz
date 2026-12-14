//! Screen rows without a full-file scan.
//!
//! A row starts at offset 0, after every `\n`, and at every multiple `m` of
//! [`MAX_ROW`] whose preceding `MAX_ROW` bytes contain no `\n` (a forced break inside
//! a long line). The rule is local: deciding whether `m` is a row start needs only
//! `[m - MAX_ROW, m)`. Consequences, checked by the tests:
//! - every row is at most `2 * MAX_ROW` bytes, so rendering and reading stay bounded
//!   even for a 1 GiB single-line file;
//! - row starts computed from any window equal those computed from the whole file,
//!   so scrolling up and down and jumping to an offset all agree.

pub const MAX_ROW: u64 = 512;

/// Row starts `b` with `from <= b <= to` and `b <= len`.
///
/// `buf` holds bytes `[base, base + buf.len())` of a file of `len` bytes and must
/// cover `[from.saturating_sub(MAX_ROW), min(to, len))`.
pub fn row_starts(buf: &[u8], base: u64, len: u64, from: u64, to: u64) -> Vec<u64> {
    let to = to.min(len);
    let lookback = from.saturating_sub(MAX_ROW);
    assert!(base <= lookback, "window starts after the lookback");
    assert!(base + buf.len() as u64 >= to, "window ends before `to`");
    let at = |off: u64| (off - base) as usize;
    let mut out = Vec::new();
    if from == 0 {
        out.push(0);
    }
    // Newline starts: b = i + 1 for '\n' at i, with from <= i + 1 <= to.
    let lo = from.saturating_sub(1).max(base);
    let nl: Vec<u64> = memchr::memchr_iter(b'\n', &buf[at(lo)..at(to)])
        .map(|i| lo + i as u64 + 1)
        .filter(|&b| b >= from)
        .collect();
    // Forced starts: multiples of MAX_ROW in [from, to], below len, with no '\n'
    // in the preceding MAX_ROW bytes.
    let mut forced = Vec::new();
    let mut m = from.div_ceil(MAX_ROW).max(1) * MAX_ROW;
    while m <= to && m < len {
        if memchr::memchr(b'\n', &buf[at(m - MAX_ROW)..at(m)]).is_none() {
            forced.push(m);
        }
        m += MAX_ROW;
    }
    // Merge the two sorted lists, dropping duplicates.
    let (mut i, mut j) = (0, 0);
    while i < nl.len() || j < forced.len() {
        let next = match (nl.get(i), forced.get(j)) {
            (Some(&a), Some(&b)) if a <= b => {
                i += 1;
                if a == b {
                    j += 1;
                }
                a
            }
            (_, Some(&b)) => {
                j += 1;
                b
            }
            (Some(&a), None) => {
                i += 1;
                a
            }
            (None, None) => unreachable!(),
        };
        if out.last() != Some(&next) {
            out.push(next);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn all(file: &[u8]) -> Vec<u64> {
        row_starts(file, 0, file.len() as u64, 0, file.len() as u64)
    }

    fn file() -> impl Strategy<Value = Vec<u8>> {
        // Mostly short lines, sometimes runs long enough to force breaks.
        prop::collection::vec(
            prop_oneof![
                prop::collection::vec(b'a'..=b'z', 0..40),
                prop::collection::vec(b'a'..=b'z', 400..2500),
            ]
            .prop_map(|mut v| {
                v.push(b'\n');
                v
            }),
            0..12,
        )
        .prop_flat_map(|lines| {
            let v: Vec<u8> = lines.concat();
            let n = v.len();
            (Just(v), 0..=n) // optionally drop a tail, so files need not end in '\n'
        })
        .prop_map(|(mut v, keep)| {
            v.truncate(keep);
            v
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 3000, ..ProptestConfig::default() })]

        #[test]
        fn rows_are_bounded_and_cover_the_file(f in file()) {
            let s = all(&f);
            let len = f.len() as u64;
            prop_assert_eq!(s[0], 0);
            for w in s.windows(2) {
                prop_assert!(w[0] < w[1]);
                prop_assert!(w[1] - w[0] <= 2 * MAX_ROW, "row {}..{} too long", w[0], w[1]);
            }
            prop_assert!(len - s.last().unwrap() <= 2 * MAX_ROW);
            // Every newline ends a row.
            for (i, &b) in f.iter().enumerate() {
                if b == b'\n' {
                    prop_assert!(s.contains(&(i as u64 + 1)));
                }
            }
        }

        #[test]
        fn any_window_agrees_with_the_whole_file(f in file(), a in 0.0..=1.0f64, b in 0.0..=1.0f64) {
            let len = f.len() as u64;
            let (from, to) = {
                let (x, y) = ((a * len as f64) as u64, (b * len as f64) as u64);
                (x.min(y), x.max(y))
            };
            let base = from.saturating_sub(MAX_ROW);
            let expected: Vec<u64> = all(&f).into_iter().filter(|&s| s >= from && s <= to).collect();
            let got = row_starts(&f[base as usize..to as usize], base, len, from, to);
            prop_assert_eq!(got, expected);
        }
    }

    #[test]
    fn examples() {
        assert_eq!(all(b""), vec![0]);
        assert_eq!(all(b"ab\ncd"), vec![0, 3]);
        assert_eq!(all(b"ab\n"), vec![0, 3]); // empty last row after a final newline
        let long = vec![b'x'; 1300];
        assert_eq!(all(&long), vec![0, 512, 1024]);
        let mut shifted = b"hi\n".to_vec();
        shifted.extend(vec![b'x'; 1300]);
        // 512's lookback contains the '\n' at 2, so the first forced break is 1024.
        assert_eq!(all(&shifted), vec![0, 3, 1024]);
    }
}

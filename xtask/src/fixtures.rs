//! Deterministic test-file generators (docs/benchmarks.md §5).
//!
//! The same `(kind, size, seed)` always produces the same bytes on every platform.
//! Output is streamed, so terabyte files need no memory beyond the write buffer.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = Options::parse(args)?;
    let file = File::create(&opts.out)
        .map_err(|e| format!("cannot create {}: {e}", opts.out.display()))?;
    let mut sink = BufWriter::with_capacity(1 << 20, file);
    let started = Instant::now();
    generate(opts.kind, opts.size, opts.seed, &mut sink)
        .and_then(|()| sink.flush())
        .map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    let secs = started.elapsed().as_secs_f64();
    println!(
        "wrote {} bytes ({:?}, seed {}) to {} in {:.2}s ({:.0} MB/s)",
        opts.size,
        opts.kind,
        opts.seed,
        opts.out.display(),
        secs,
        opts.size as f64 / secs.max(1e-9) / 1e6
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Timestamped log lines of 80–200 bytes with a rare needle about once per
    /// million lines.
    Log,
    /// One line of minified JSON, padded to the exact size with whitespace.
    LongLine,
    /// Multi-script UTF-8 with ~0.01% invalid bytes and mixed LF/CRLF endings.
    Mixed,
    /// Random bytes with sparse newlines (about one per 4 KiB).
    Binaryish,
}

/// The needle planted in `log` fixtures for rare-match search benchmarks.
pub const RARE_NEEDLE: &str = "NEEDLE_RARE_7f3c";

struct Options {
    kind: Kind,
    size: u64,
    seed: u64,
    out: PathBuf,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let (mut kind, mut size, mut seed, mut out) = (None, None, 1, None);
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let mut value = || {
                it.next()
                    .ok_or_else(|| format!("{flag} needs a value"))
                    .cloned()
            };
            match flag.as_str() {
                "--kind" => kind = Some(parse_kind(&value()?)?),
                "--size" => size = Some(parse_size(&value()?)?),
                "--seed" => {
                    seed = value()?.parse().map_err(|e| format!("bad --seed: {e}"))?;
                }
                "--out" => out = Some(PathBuf::from(value()?)),
                other => return Err(format!("unknown fixtures option `{other}`")),
            }
        }
        Ok(Self {
            kind: kind.ok_or("--kind is required")?,
            size: size.ok_or("--size is required")?,
            seed,
            out: out.ok_or("--out is required")?,
        })
    }
}

fn parse_kind(s: &str) -> Result<Kind, String> {
    match s {
        "log" => Ok(Kind::Log),
        "longline" => Ok(Kind::LongLine),
        "mixed" => Ok(Kind::Mixed),
        "binaryish" => Ok(Kind::Binaryish),
        _ => Err(format!(
            "unknown kind `{s}` (log | longline | mixed | binaryish)"
        )),
    }
}

/// Parses `123`, `10MB` (10^6), `1GiB` (2^30) and so on.
pub fn parse_size(s: &str) -> Result<u64, String> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (digits, suffix) = s.split_at(split);
    let n: u64 = digits.parse().map_err(|_| format!("bad size `{s}`"))?;
    let mult: u64 = match suffix {
        "" | "B" => 1,
        "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return Err(format!("bad size suffix in `{s}`")),
    };
    n.checked_mul(mult)
        .ok_or_else(|| format!("size `{s}` overflows u64"))
}

/// Writes exactly `size` bytes of `kind` content to `out`.
pub fn generate(kind: Kind, size: u64, seed: u64, out: &mut impl Write) -> std::io::Result<()> {
    let mut rng = SplitMix64(seed);
    let mut sink = Limited {
        out,
        remaining: size,
    };
    match kind {
        Kind::Log => log(&mut rng, &mut sink),
        Kind::LongLine => longline(&mut rng, &mut sink, size),
        Kind::Mixed => mixed(&mut rng, &mut sink),
        Kind::Binaryish => binaryish(&mut rng, &mut sink),
    }
}

/// Truncates the stream at exactly `remaining` bytes.
struct Limited<'a, W: Write> {
    out: &'a mut W,
    remaining: u64,
}

impl<W: Write> Limited<'_, W> {
    fn full(&self) -> bool {
        self.remaining == 0
    }

    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let n = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        self.out.write_all(&bytes[..n])?;
        self.remaining -= n as u64;
        Ok(())
    }
}

/// SplitMix64: tiny, fast and identical on every platform.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (n > 0); the modulo bias is irrelevant for fixtures.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

fn log<W: Write>(rng: &mut SplitMix64, sink: &mut Limited<W>) -> std::io::Result<()> {
    const LEVELS: &[&str] = &["INFO ", "INFO ", "INFO ", "DEBUG", "WARN ", "ERROR"];
    const PATHS: &[&str] = &[
        "/api/v1/items",
        "/api/v1/users",
        "/health",
        "/api/v2/search",
        "/static/app.js",
    ];
    // 2026-01-01T00:00:00Z in milliseconds since the Unix epoch.
    let mut ms: u64 = 1_767_225_600_000;
    let mut line = String::with_capacity(256);
    while !sink.full() {
        ms += rng.below(50);
        line.clear();
        push_timestamp(&mut line, ms);
        let level = rng.pick(LEVELS);
        let worker = rng.below(64);
        let path = rng.pick(PATHS);
        let id = rng.next();
        let status = *rng.pick(&[200, 200, 200, 201, 204, 304, 404, 500]);
        let dur = rng.below(2_000);
        line.push_str(&format!(
            " {level} [worker-{worker:02}] req={id:016x} path={path}/{} status={status} dur_ms={dur}",
            rng.below(100_000)
        ));
        // Pad to a length of 80–200 bytes with a message tail.
        let target = 80 + rng.below(121) as usize;
        if rng.below(1_000_000) == 0 {
            line.push(' ');
            line.push_str(RARE_NEEDLE);
        }
        if line.len() < target {
            line.push_str(" msg=");
            while line.len() < target {
                line.push(char::from(b'a' + rng.below(26) as u8));
            }
        }
        line.push('\n');
        sink.put(line.as_bytes())?;
    }
    Ok(())
}

fn longline<W: Write>(
    rng: &mut SplitMix64,
    sink: &mut Limited<W>,
    size: u64,
) -> std::io::Result<()> {
    if size < 2 {
        return sink.put(&b"[]"[..size as usize]);
    }
    // Reserve one byte for the closing bracket; pad with spaces before it so the
    // output is valid JSON of exactly `size` bytes.
    let mut budget = size - 1;
    let mut first = true;
    let mut obj = String::with_capacity(128);
    sink.put(b"[")?;
    budget -= 1;
    let mut id: u64 = 0;
    loop {
        obj.clear();
        if !first {
            obj.push(',');
        }
        id += 1;
        obj.push_str(&format!(
            r#"{{"id":{id},"name":"item-{:x}","tags":["t{}","t{}"],"value":{}.{:02},"ok":{}}}"#,
            rng.next() & 0xFFFF_FFFF,
            rng.below(50),
            rng.below(50),
            rng.below(100_000),
            rng.below(100),
            rng.below(2) == 0
        ));
        if obj.len() as u64 > budget {
            break;
        }
        budget -= obj.len() as u64;
        sink.put(obj.as_bytes())?;
        first = false;
    }
    const SPACES: [u8; 4096] = [b' '; 4096];
    while budget > 0 {
        let n = budget.min(SPACES.len() as u64) as usize;
        sink.put(&SPACES[..n])?;
        budget -= n as u64;
    }
    sink.put(b"]")
}

fn mixed<W: Write>(rng: &mut SplitMix64, sink: &mut Limited<W>) -> std::io::Result<()> {
    const WORDS: &[&str] = &[
        "hello",
        "otwórz",
        "plik",
        "Привет",
        "файл",
        "γειά",
        "αρχείο",
        "ファイル",
        "開く",
        "文件",
        "🙂",
        "🚀",
        "naïve",
        "Straße",
        "مرحبا",
        "שלום",
        "→",
        "\t",
        "x",
    ];
    const INVALID: &[&[u8]] = &[b"\xFF", b"\x80", b"\xE2\x82", b"\xC0\xAF", b"\xED\xA0\x80"];
    let mut line = Vec::with_capacity(512);
    while !sink.full() {
        line.clear();
        let words = 1 + rng.below(20);
        for i in 0..words {
            if i > 0 {
                line.push(b' ');
            }
            // About 0.01% of bytes invalid: one invalid sequence per ~10,000 bytes.
            if rng.below(1_500) == 0 {
                line.extend_from_slice(rng.pick(INVALID));
            } else {
                line.extend_from_slice(rng.pick(WORDS).as_bytes());
            }
        }
        line.extend_from_slice(if rng.below(3) == 0 { b"\r\n" } else { b"\n" });
        sink.put(&line)?;
    }
    Ok(())
}

fn binaryish<W: Write>(rng: &mut SplitMix64, sink: &mut Limited<W>) -> std::io::Result<()> {
    let mut block = [0u8; 8192];
    while !sink.full() {
        for chunk in block.chunks_mut(8) {
            let bytes = rng.next().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        for b in &mut block {
            if *b == b'\n' {
                *b = b' ';
            }
        }
        // About one newline per 4 KiB.
        for _ in 0..2 {
            let at = rng.below(block.len() as u64) as usize;
            block[at] = b'\n';
        }
        sink.put(&block)?;
    }
    Ok(())
}

/// Appends an ISO 8601 UTC timestamp with milliseconds.
fn push_timestamp(out: &mut String, unix_ms: u64) {
    let secs = unix_ms / 1000;
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    out.push_str(&format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        unix_ms % 1000
    ));
}

/// Days since 1970-01-01 to (year, month, day), from Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(kind: Kind, size: u64, seed: u64) -> Vec<u8> {
        let mut out = Vec::new();
        generate(kind, size, seed, &mut out).unwrap();
        out
    }

    const KINDS: [Kind; 4] = [Kind::Log, Kind::LongLine, Kind::Mixed, Kind::Binaryish];

    #[test]
    fn exact_size_for_every_kind() {
        for kind in KINDS {
            for size in [0, 1, 2, 3, 100, 4095, 65_537] {
                assert_eq!(make(kind, size, 7).len() as u64, size, "{kind:?} {size}");
            }
        }
    }

    #[test]
    fn deterministic_per_seed() {
        for kind in KINDS {
            assert_eq!(make(kind, 50_000, 42), make(kind, 50_000, 42), "{kind:?}");
            assert_ne!(make(kind, 50_000, 42), make(kind, 50_000, 43), "{kind:?}");
        }
    }

    /// Golden check: guards against accidental generator changes, which would
    /// silently invalidate benchmark comparisons across commits.
    #[test]
    fn log_prefix_is_stable() {
        let out = make(Kind::Log, 24, 1);
        assert_eq!(&out, b"2026-01-01T00:00:00.015Z");
    }

    #[test]
    fn log_lines_are_80_to_200_bytes() {
        let out = make(Kind::Log, 1_000_000, 3);
        let mut lines = out.split(|&b| b == b'\n').collect::<Vec<_>>();
        lines.pop(); // the last line may be truncated by the size limit
        assert!(lines.len() > 1000);
        assert!(lines.iter().all(|l| (80..=200).contains(&l.len())));
    }

    #[test]
    fn longline_is_one_line_of_balanced_json() {
        let out = make(Kind::LongLine, 100_000, 5);
        assert!(!out.contains(&b'\n'));
        assert_eq!(out.first(), Some(&b'['));
        assert_eq!(out.last(), Some(&b']'));
        let opens = out.iter().filter(|&&b| b == b'{').count();
        let closes = out.iter().filter(|&&b| b == b'}').count();
        assert_eq!(opens, closes);
    }

    #[test]
    fn mixed_contains_invalid_utf8_and_both_line_endings() {
        let out = make(Kind::Mixed, 2_000_000, 9);
        assert!(std::str::from_utf8(&out).is_err());
        assert!(out.windows(2).any(|w| w == b"\r\n"));
        assert!(out.windows(2).any(|w| w[0] != b'\r' && w[1] == b'\n'));
    }

    #[test]
    fn binaryish_has_sparse_newlines() {
        let out = make(Kind::Binaryish, 8192 * 100, 11);
        let newlines = out.iter().filter(|&&b| b == b'\n').count();
        assert!((100..=200).contains(&newlines), "{newlines}");
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("123"), Ok(123));
        assert_eq!(parse_size("10MB"), Ok(10_000_000));
        assert_eq!(parse_size("1GiB"), Ok(1 << 30));
        assert_eq!(parse_size("1TB"), Ok(1_000_000_000_000));
        assert!(parse_size("1XB").is_err());
        assert!(parse_size("MB").is_err());
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }
}

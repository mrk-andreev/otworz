//! `cargo xtask bench <suite>`: runs a benchmark suite and writes its report to
//! `target/bench/<suite>/<unix-time>-<commit>.json` (docs/benchmarks.md §9).
//!
//! Engine suites are in `crates/otworz-editor/benches/engine.rs`. App suites run the
//! release binary, which opens windows: they need a visible display, because GPUI draws
//! nothing for a window that is covered (docs/benchmarks.md §4.1). `frames` drives the
//! off-screen window of the UI tests (`crates/otworz-app/src/pane/tests/frames.rs`), so it
//! needs no display.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::fixtures::{self, Kind, RARE_NEEDLE};

pub const SUITES: &[&str] = &[
    "first_viewport",
    "memory",
    "edit",
    "search",
    "index",
    "replace",
    "startup",
    "handoff",
    "frames",
];

/// The app prints `first_content_frame NAME` when this is set.
const REPORT_FRAMES: &str = "OTWORZ_REPORT_FRAMES";
/// Longer means the window is not on the screen, or something is wrong.
const FRAME_LIMIT: Duration = Duration::from_secs(15);

/// Size of the generated file for `search` and `index`, unless `--file` names one.
const FIXTURE_SIZE: u64 = 1_000_000_000;

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let Some(suite) = args.first() else {
        return Err(format!("which suite? one of {}", SUITES.join(", ")));
    };
    if !SUITES.contains(&suite.as_str()) {
        return Err(format!(
            "unknown suite `{suite}`, expected one of {}",
            SUITES.join(", ")
        ));
    }
    let mut passed: Vec<String> = args[1..].to_vec();
    let machine = take(&mut passed, "--machine")
        .or_else(|| std::env::var("OTWORZ_MACHINE").ok())
        // Targets hold on the reference machines only (benchmarks.md §2).
        .unwrap_or_else(|| "unlisted".to_owned());
    if matches!(suite.as_str(), "search" | "index") && !passed.iter().any(|a| a == "--file") {
        let file = fixture(root)?;
        passed.extend(["--file".to_owned(), file.display().to_string()]);
        if suite == "search" {
            passed.extend(["--needle".to_owned(), RARE_NEEDLE.to_owned()]);
        }
    }

    let body = match suite.as_str() {
        "startup" | "handoff" => app_suite(root, suite, &mut passed)?,
        "frames" => frames_suite(root, &mut passed)?,
        _ => engine_suite(root, suite, &passed)?,
    };

    let (commit, dirty) = commit(root);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // The suite's own fields follow these, inside the same object.
    let report = format!(
        "{{\"commit\": \"{commit}\", \"dirty\": {dirty}, \"machine\": \"{}\", \
         \"os\": \"{}-{}\", \"suite\": \"{suite}\", \"args\": [{}], \"unix_time\": {time}, {}",
        escape(&machine),
        std::env::consts::OS,
        std::env::consts::ARCH,
        passed
            .iter()
            .map(|a| format!("\"{}\"", escape(a)))
            .collect::<Vec<_>>()
            .join(", "),
        &body[1..]
    );
    let short = &commit[..commit.len().min(12)];
    let dir = root.join("target/bench").join(suite);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{time}-{short}.json"));
    std::fs::write(&path, report + "\n")
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!("report: {}", path.display());
    if machine == "unlisted" {
        println!(
            "note: not a reference machine (docs/benchmarks.md §2); these numbers are not \
             a basis for claims"
        );
    }
    Ok(())
}

/// Runs a suite of `crates/otworz-editor/benches/engine.rs` and returns its report.
fn engine_suite(root: &Path, suite: &str, passed: &[String]) -> Result<String, String> {
    let output = Command::new(cargo())
        .current_dir(root)
        .args(["bench", "-p", "otworz-editor", "--bench", "engine", "--"])
        .arg(suite)
        .args(passed)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run cargo bench: {e}"))?;
    if !output.status.success() {
        return Err(format!("the benchmark failed: {}", output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .rev()
        .find(|line| line.starts_with('{') && line.ends_with('}'))
        .map(str::to_owned)
        .ok_or_else(|| "the benchmark printed no report".to_owned())
}

/// `frames`: frame time while scrolling and input to frame while typing (NFR-PERF-4,
/// NFR-PERF-5), from an ignored test of the app built for release. `--frames N`,
/// `--long-line BYTES` and `--typed N` change the sizes.
fn frames_suite(root: &Path, passed: &mut Vec<String>) -> Result<String, String> {
    let mut command = Command::new(cargo());
    command.current_dir(root).args([
        "test",
        "--release",
        "-p",
        "otworz-app",
        "--bin",
        "otworz",
        "--",
        "--ignored",
        "--exact",
        "pane::tests::frames::frame_times",
        "--nocapture",
    ]);
    for (option, variable) in [
        ("--frames", "OTWORZ_BENCH_SCROLL_FRAMES"),
        ("--long-line", "OTWORZ_BENCH_LONG_LINE"),
        ("--typed", "OTWORZ_BENCH_TYPED"),
    ] {
        if let Some(value) = take(passed, option) {
            command.env(variable, value);
        }
    }
    let output = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run cargo test: {e}"))?;
    if !output.status.success() {
        return Err(format!("the benchmark failed: {}", output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("frames_report "))
        .map(str::to_owned)
        .ok_or_else(|| "the benchmark printed no report".to_owned())
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

/// `startup`: from spawning `otworz FILE` with no instance running to the frame after
/// the first rows (docs/benchmarks.md §4.1, §4.2), for a one-line file.
/// `handoff`: the same while an instance runs, to the new tab's first rows
/// (NFR-PERF-1a). Warm: three runs first that are not counted.
// covers: NFR-PERF-1, NFR-PERF-1a
fn app_suite(root: &Path, suite: &str, passed: &mut Vec<String>) -> Result<String, String> {
    let iterations: usize = take(passed, "--iterations")
        .map(|n| n.parse().map_err(|e| format!("--iterations: {e}")))
        .transpose()?
        .unwrap_or(30);
    let status = Command::new(cargo())
        .current_dir(root)
        .args(["build", "--release", "-p", "otworz-app"])
        .status()
        .map_err(|e| format!("cannot build the app: {e}"))?;
    if !status.success() {
        return Err("building the app failed".to_owned());
    }
    let exe = root
        .join("target/release/otworz")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let home = root.join("target/bench/run").join(suite);
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).map_err(|e| format!("cannot create {}: {e}", home.display()))?;
    let file = |name: &str| -> Result<PathBuf, String> {
        let path = home.join(name);
        std::fs::write(&path, "one line\n").map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    };
    let mut times = Vec::new();
    if suite == "startup" {
        for i in 0..iterations + 3 {
            let path = file("one.txt")?;
            // A new runtime directory each time, so that no instance is found.
            let run = home.join(format!("run-{i}"));
            let started = Instant::now();
            let mut app = Watched::spawn(&exe, &run, &path)?;
            let shown = app.wait_for("one.txt");
            app.end();
            times.push(shown?.saturating_duration_since(started));
        }
    } else {
        let run = home.join("run");
        let mut instance = Watched::spawn(&exe, &run, &file("first.txt")?)?;
        let result = (|| -> Result<(), String> {
            instance.wait_for("first.txt")?;
            for i in 0..iterations + 3 {
                let name = format!("tab-{i}.txt");
                let path = file(&name)?;
                let started = Instant::now();
                let mut invocation = isolated(&exe, &run)
                    .arg(&path)
                    .stdout(Stdio::null())
                    .spawn()
                    .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
                let shown = instance.wait_for(&name)?;
                let _ = invocation.wait();
                times.push(shown.saturating_duration_since(started));
            }
            Ok(())
        })();
        instance.end();
        result?;
    }
    let _ = std::fs::remove_dir_all(&home);
    let times = times.split_off(3);
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let mut sorted: Vec<f64> = times.iter().copied().map(ms).collect();
    sorted.sort_by(f64::total_cmp);
    let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
    eprintln!("{suite}: median {:.1} ms, p95 {:.1} ms", at(0.5), at(0.95));
    Ok(format!(
        "{{\"measured\": \"end to end: process spawn to the frame after the first rows; \
         warm binary\", \"dataset\": \"one-line file\", \"size\": 9, \"cache\": \"warm\", \
         \"metrics\": {{\"first_content_frame_ms\": {{\"median\": {:.3}, \"p95\": {:.3}, \
         \"p99\": {:.3}, \"min\": {:.3}, \"max\": {:.3}, \"samples\": {}}}}}}}",
        at(0.5),
        at(0.95),
        at(0.99),
        sorted[0],
        sorted[sorted.len() - 1],
        sorted.len()
    ))
}

/// `otworz` with its own home, temporary and runtime directories, so that it neither
/// finds the user's instance nor touches the user's settings and recent files.
fn isolated(exe: &Path, dir: &Path) -> Command {
    let _ = std::fs::create_dir_all(dir);
    let mut command = Command::new(exe);
    for var in [
        "HOME",
        "TMPDIR",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        command.env(var, dir);
    }
    command.env(REPORT_FRAMES, "1").stdin(Stdio::null());
    command
}

/// An app process whose reports are read on a thread.
struct Watched {
    child: Child,
    lines: mpsc::Receiver<(String, Instant)>,
}

impl Watched {
    fn spawn(exe: &Path, dir: &Path, file: &Path) -> Result<Self, String> {
        let mut child = isolated(exe, dir)
            .arg(file)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send((line, Instant::now())).is_err() {
                    break;
                }
            }
        });
        Ok(Self { child, lines })
    }

    /// When the tab of `name` showed its first rows.
    fn wait_for(&mut self, name: &str) -> Result<Instant, String> {
        let expected = format!("first_content_frame {name}");
        let deadline = Instant::now() + FRAME_LIMIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok((line, at)) if line == expected => return Ok(at),
                Ok(_) => {}
                Err(_) => {
                    return Err(format!(
                        "no frame with {name} within {FRAME_LIMIT:?}; the window must be \
                         visible on the screen"
                    ));
                }
            }
        }
    }

    fn end(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Removes `name VALUE` from `args` and returns `VALUE`.
fn take(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    let value = args.get(i + 1).cloned()?;
    args.drain(i..=i + 1);
    Some(value)
}

/// The log file for search and index, generated once.
fn fixture(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join("target/bench/data");
    let path = dir.join(format!("log-{FIXTURE_SIZE}-seed1.txt"));
    let complete = std::fs::metadata(&path).is_ok_and(|m| m.len() == FIXTURE_SIZE);
    if !complete {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        eprintln!("generating {}", path.display());
        let file = std::fs::File::create(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let mut sink = std::io::BufWriter::with_capacity(1 << 20, file);
        fixtures::generate(Kind::Log, FIXTURE_SIZE, 1, &mut sink)
            .and_then(|()| std::io::Write::flush(&mut sink))
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    Ok(path)
}

/// The commit, and whether the working tree differs from it.
fn commit(root: &Path) -> (String, bool) {
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    let dirty = git(&["status", "--porcelain"]).is_none_or(|s| !s.is_empty());
    (commit, dirty)
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_taken_out() {
        let mut args: Vec<String> = ["--machine", "REF-MAC", "--size", "1GB"]
            .map(String::from)
            .to_vec();
        assert_eq!(take(&mut args, "--machine").as_deref(), Some("REF-MAC"));
        assert_eq!(args, ["--size", "1GB"]);
        assert_eq!(take(&mut args, "--file"), None);
    }

    #[test]
    fn unknown_suites_are_refused() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let err = run(&root, &["nope".to_owned()]).unwrap_err();
        assert!(err.contains("unknown suite"), "{err}");
        assert!(run(&root, &[]).is_err());
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(escape(r#"C:\a "b""#), r#"C:\\a \"b\""#);
    }
}

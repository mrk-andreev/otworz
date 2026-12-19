//! Local-only crash log writer (M7, NFR-SEC-1).
//!
//! Writes a bounded diagnostic report to `<user_data>/crashes/` on uncaught panics so
//! users can attach it to a bug report. Contains only version, OS/arch, panic message,
//! source location and backtrace — never document contents, and never sent over the
//! network.

use std::backtrace::Backtrace;
use std::fs;
use std::io;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::user_data;

/// Maximum number of crash logs kept on disk.
const MAX_LOGS: usize = 20;
/// Maximum bytes written for a single crash log (256 KiB).
const MAX_LOG_BYTES: usize = 256 << 10;

/// Installs a panic hook that writes a local crash log and chains to the previous hook.
pub fn install() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = crash_dir()
            && let Ok(path) = write_report(&dir, &format_report(info))
        {
            eprintln!("otworz: crash log written to {}", path.display());
        }
        previous(info);
    }));
}

fn crash_dir() -> Option<PathBuf> {
    Some(user_data::folder()?.join("crashes"))
}

fn format_report(info: &PanicHookInfo<'_>) -> String {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(non-string panic payload)");
    let location = info.location().map_or_else(
        || "unknown".to_owned(),
        |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
    );
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("unnamed");
    let backtrace = Backtrace::capture();
    let mut report = format!(
        "otworz {} ({} / {})\nthread: {thread_name}\nlocation: {location}\nmessage: {payload}\n\nbacktrace:\n{backtrace}\n",
        env!("OTWORZ_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    if report.len() > MAX_LOG_BYTES {
        let mut end = MAX_LOG_BYTES;
        while !report.is_char_boundary(end) {
            end -= 1;
        }
        report.truncate(end);
        report.push_str("\n[truncated]\n");
    }
    report
}

fn write_report(dir: &Path, report: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let pid = std::process::id();
    let path = dir.join(format!("crash-{secs}-{pid}.log"));
    fs::write(&path, report.as_bytes())?;
    prune(dir, MAX_LOGS);
    Ok(path)
}

/// Removes the oldest `crash-*.log` files when more than `keep` exist.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".log"))
        })
        .collect();
    if logs.len() <= keep {
        return;
    }
    logs.sort();
    let drop_count = logs.len() - keep;
    for old in logs.into_iter().take(drop_count) {
        let _ = fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_logs_are_written_and_pruned_to_bound() {
        let dir = std::env::temp_dir().join(format!("otworz-crash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        for i in 0..25 {
            let p = dir.join(format!("crash-{i:010}-1.log"));
            fs::write(&p, b"log").unwrap();
        }
        prune(&dir, MAX_LOGS);
        let remaining: Vec<_> = fs::read_dir(&dir).unwrap().filter_map(Result::ok).collect();
        assert_eq!(remaining.len(), MAX_LOGS);

        let written = write_report(&dir, "test crash report\n").unwrap();
        assert!(written.exists());
        assert_eq!(fs::read_to_string(&written).unwrap(), "test crash report\n");
        let _ = fs::remove_dir_all(&dir);
    }
}

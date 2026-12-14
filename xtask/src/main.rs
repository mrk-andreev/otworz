//! Project automation. Run with `cargo xtask <command>`.

#![allow(clippy::print_stdout, clippy::print_stderr)]

mod bench;
mod check_deps;
mod fixtures;
mod trace;

use std::process::ExitCode;

const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  check-deps                       enforce crate dependency rules (docs/architecture.md §3.2)
  fixtures --kind K --size S --seed N --out PATH
                                   write a deterministic test file
                                   K: log | longline | mixed | binaryish
                                   S: bytes with optional suffix, e.g. 64KiB, 10MB, 1GiB
  bench SUITE [--machine ID] [--size S] [--file PATH] [--iterations N]
                                   run a benchmark and write its report to
                                   target/bench/SUITE/ (docs/benchmarks.md)
                                   engine: first_viewport | memory | edit | search | index
                                   app (opens windows): startup | handoff
  trace                            list MVP requirements that no test covers
                                   (docs/requirements.md §8)
";

/// The workspace.
fn root() -> std::path::PathBuf {
    let xtask = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask.parent().unwrap_or(xtask).to_owned()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("check-deps") => check_deps::run(),
        Some("fixtures") => fixtures::run(&args[1..]),
        Some("bench") => bench::run(&root(), &args[1..]),
        Some("trace") => trace::run(&root()),
        Some("-h" | "--help") | None => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

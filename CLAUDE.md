# CLAUDE.md: engineering instructions for coding agents

Otworz is a cross-platform desktop text editor for files of any size. Its slogan is
"Just open a file. Any file. Any size." It is written in Rust with a GPUI front end.

## Current phase

**MVP in progress.** M0 (workspace, tooling, CI) is done, and `otworz FILE...`
views, searches, edits and saves files, in tabs of a single instance (written for
Windows, but not yet run there), with colours for the languages in ADR-0017. What is still missing from the MVP is
in `docs/roadmap.md`.
Spike code goes in `spikes/<id>-<name>/`, outside the workspace, and is throw-away.

Links between crates are added when code first needs them, not ahead of time,
because Cargo warns about unused dependencies. The allowed directions are in
`docs/architecture.md` §3.2 and are enforced by `cargo xtask check-deps`.

## Read before changing anything

| Topic | File |
|---|---|
| Scope, non-goals, requirement IDs | `docs/requirements.md` |
| Crates, boundaries, data flows | `docs/architecture.md` |
| Decisions and their status | `docs/adr/` |
| How things are tested | `docs/testing.md` |
| Performance targets and how they are measured | `docs/benchmarks.md` |
| Milestones, spikes, MVP, risks | `docs/roadmap.md` |
| Product decisions D-1 to D-7 (binding) | `docs/requirements.md` §10 |

## Hard rules

1. **No blocking I/O on the UI thread.** That includes `open`, `stat`, `read`,
   `write`, `fsync`, `close`, `rename` and path canonicalization. The UI reads through
   `try_read`, and blocking reads need an `IoCtx` that only background jobs have
   (ADR-0008). Dropping a file handle counts as `close`, so drops go through the I/O
   pool.
2. **The core is GUI-free and runtime-free.** Only `otworz-app` may depend on `gpui`.
   No crate may depend on tokio, async-std or smol. Core jobs are synchronous,
   resumable `step(budget, cancel)` functions.
3. **The document is bytes.** No `&str`/`String` for document content in core APIs.
   Positions are `u64` byte offsets. Never normalize encodings, line endings, BOMs or
   whitespace unless the user explicitly asks (ADR-0006).
4. **Everything is bounded.** Every cache, queue, history, result list and index has
   an explicit budget, set by configuration, with a default. Unbounded growth is a
   bug. No code path may read, allocate or scan in proportion to file size on the way
   to the first frame.
5. **Never do `mmap` for document content** (ADR-0005).
6. **Save strategy (ADR-0011).** Normal saves use temp file, flush (`F_FULLFSYNC` on
   macOS), rename, directory flush. If the file changed on disk or has hard links,
   *always* notify and require confirmation. A confirmed override writes in place
   with no backup, in an order that never overwrites bytes still to be read. Never
   reload or overwrite silently.
7. **No new dependency in core crates** (`otworz-storage`, `otworz-text`,
   `otworz-search`) without an ADR. Elsewhere, justify the dependency in the PR, and
   `cargo deny` must pass.
8. **No telemetry or network access** at runtime. The only exception is the
   per-user local IPC endpoint for single instance (ADR-0014).
9. **Architectural changes need an ADR.** That covers boundaries, on-disk formats,
   dependency rules and targets. Never edit the decision of an Accepted ADR. Supersede
   it with a new one.
10. **Highlighting uses hand-written resumable lexers only.** No Tree-sitter, no
    regex-grammar engines (ADR-0013). Lexer state must fit in ≤ 16 bytes and resume
    exactly from a checkpoint.

## Correctness and testing

- Correctness first, then measurement, then optimization.
- Each buffer or index operation needs a differential test against the
  `Vec<u8>` reference model in `otworz-testkit`, plus boundary cases: page and piece
  edges, CRLF split across pieces, and invalid UTF-8 split across pieces.
- Randomized tests must be reproducible from a printed seed (`SEED=<n>`).
- No `sleep` and no wall-clock time in tests. Use virtual time (`advance_clock`,
  `run_until_parked`) and condition-based waiting.
- Tag tests with the requirement they cover: `// covers: FR-SAVE-5`.
- Storage behaviour is tested with `SimStorage` fault injection first and real
  filesystems second (`docs/testing.md` §7).
- No `unwrap()`/`expect()` on I/O results or user data. A panic in a background job
  must not lose edits.

## Performance claims

- Never state a performance number as fact without a benchmark artifact
  (`target/bench/*.json`) on reference hardware. Otherwise write "target".
- When reporting results, say whether the cache was cold or warm, separate
  application heap from page cache and RSS, and separate first viewport from
  full-file processing (`docs/benchmarks.md` §1).
- Label claims about competitors as verified (source or docs, with a date) or as
  assumptions (`docs/competitive-analysis.md`).

## Style

- Rust stable, pinned in `rust-toolchain.toml`. `cargo fmt`; `cargo clippy -D
  warnings`.
- Avoid premature abstraction. Introduce a trait only when two implementations exist
  or a test double needs it (as `Storage` does). No `utils` or `common` crates.
- Comments explain *why*, not *what*. Document invariants on data structures.
- Prefer explicit ownership and lifetimes over `Arc<Mutex<_>>` webs. Shared mutable
  state between the UI and jobs goes through snapshots and versioned results.

## Commands

```sh
cargo test --workspace --all-targets            # all tests, including xtask
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cargo xtask check-deps                          # enforce crate dependency rules
cargo xtask fixtures --kind log --size 10GB --seed 1 --out /path/file
                                                # kinds: log, longline, mixed, binaryish
cargo xtask trace                               # MVP requirements without a covers: test
cargo xtask bench <suite>                       # writes target/bench/<suite>/*.json
                                                # startup and handoff open windows
cargo deny check                                # licences, advisories, bans
cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings
                                                # checks the Windows code from macOS
UPDATE_SCREENSHOTS=1 cargo test -p otworz-app screenshot_of
                                                # rewrites the screenshot baselines
```

A failing property test prints `SEED=<n>`; run it again with that variable set
(`otworz_testkit::proptest_config`). Every `proptest!` block uses that config.

The toolchain is pinned in `rust-toolchain.toml` (1.100.1). Never pass `+nightly` or
another toolchain to build or test.

## Repository gotcha

The current `.gitignore` contains Python and VirtualEnv templates that ignore
`[Bb]in`, `[Ll]ib`, `[Ss]cripts`, `[Ii]nclude`, `[Ll]ocal`, `instance/`, `build/` and
`*.log`. `crates/otworz-app/src/instance/` is let through by a rule at the end of the
file.
Check `git status` after creating files in directories with those names, for example
`src/bin/`, or `.log` fixtures.

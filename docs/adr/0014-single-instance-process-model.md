# ADR-0014: Single-instance process model with one GUI executable

- Status: Accepted (decisions D-1 and D-2, 2026-12-13)
- Date: 2026-12-13

## Context

Users run `otworz FILE` from terminals and open files from the desktop. Decision D-1
requires that files open as tabs in the running instance. Decision D-2 requires one
executable on Windows rather than a separate console shim.

## Decision

- **One binary per OS.** On Windows it is a GUI-subsystem executable that calls
  `AttachConsole(ATTACH_PARENT_PROCESS)` to print `--help`, `--version` and errors.
- **Startup protocol:** the binary first tries the per-user IPC endpoint:
  - Unix domain socket, mode 0600, in `$XDG_RUNTIME_DIR` (Linux) or the per-user
    temp dir (macOS);
  - on Windows, a named pipe with a current-user-only ACL.

  If an instance answers, the binary sends `{protocol_version, cwd, paths (OS-encoded), flags}`,
  waits for the acknowledgement and exits. With `--wait` it waits until the tabs close.
  If nothing answers, it becomes the instance: it takes a lock file and binds the
  endpoint, and it removes a stale endpoint after a failed connect.
- **Where files open:** in tabs of the last-focused window. `--new-window` opens a
  new window in the same process. A file that is already open is focused
  (FR-OPEN-6).
- **Version mismatch:** if the CLI and the instance disagree on `protocol_version`,
  the CLI shows the instance's version and opens a separate process.
- **macOS:** Apple Events ("open documents") route into the same open command.

## Alternatives considered

- **One process per invocation:** simpler and isolates crashes. It was rejected by D-1.
- **Separate console shim on Windows:** reliable console output and a reliable
  `--wait`. It was rejected by D-2 in favour of a single file.

## Consequences

- One crash closes every window. That makes background-job isolation and the crash
  journal more important (risk R-13).
- On Windows, console output is unreliable: the prompt returns before output appears,
  and `--wait` only blocks with `start /wait` (risk R-16).
- The IPC endpoint is local-only and per-user. It is the only listening endpoint
  Otworz creates.
- Hand-off latency gets its own target (NFR-PERF-1a, < 150 ms).

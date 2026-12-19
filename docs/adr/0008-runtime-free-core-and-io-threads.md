# ADR-0008: Runtime-free core, budgeted jobs, disposable I/O threads

- Status: Accepted
- Date: 2026-12-13

## Context

- No blocking filesystem operations may run on the UI thread (NFR-RES-1).
- Background work must be cancellable and budgeted (NFR-RES-3).
- Tests must be deterministic (NFR-ENG-4).
- The core must not depend on GPUI (NFR-ENG-1).
- A thread blocked in the kernel on a hung network mount cannot be cancelled.

## Decision

1. **No async runtime** in any crate. Core work is synchronous and resumable:
   `step(&mut self, snapshot, &Budget, &CancelToken) -> Progress`. The app layer runs
   steps on GPUI's background executor. Tests drive them directly.
2. **Two read paths.** `try_read` never blocks (UI). `read_blocking` requires an
   `IoCtx` capability that only exists inside jobs, so blocking on the UI thread is a
   type error, not a code-review item. A debug-build checker also asserts that no
   storage syscall originates on the UI thread.
3. **Blocking I/O runs on a dedicated, small, capped pool.** A thread stuck past its
   deadline is abandoned: its result is discarded and a replacement is spawned, up
   to a hard cap. When the cap is reached, that storage is marked stalled.
   `close()` and handle drops also go through the pool.
4. **Results carry snapshot versions.** Stale results are dropped or rebased, and
   nobody waits for them.
5. **In tests, I/O completions** from `SimStorage` are delivered as scheduler tasks,
   so GPUI's seeded scheduler controls their ordering.

## Alternatives considered

- **tokio in the core:** a second executor beside GPUI's. Async file I/O in tokio is
  thread-pool-backed anyway. Deterministic testing becomes harder.
- **rayon for CPU work:** good for data parallelism, but cancellation and budgets
  would have to be added on top, and it is a second pool. It may be used *inside* a
  job later if profiling justifies it.
- **io_uring / IOCP:** better syscall efficiency, but platform-specific, and a
  request already submitted cannot be withdrawn when the device hangs. Reconsider
  if spike S3 shows the thread pool cannot meet the bandwidth targets.

## Consequences

- Abandoned threads leak until the kernel returns, which is bounded by the cap.
- Job code is written as explicit state machines rather than `async fn`, which is
  more verbose but deterministic and testable.

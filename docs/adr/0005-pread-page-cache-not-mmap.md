# ADR-0005: `pread` with a bounded page cache, not `mmap`

- Status: Accepted
- Date: 2026-12-13

## Context

Reading the original on demand could be done by memory-mapping the file and letting
the OS page it in, or by explicit positional reads into an application cache.

## Decision

Use positional reads (`pread` / `ReadFile` with OVERLAPPED offset) on I/O threads into
a bounded, application-managed page cache: fixed-size pages, byte budget, CLOCK or LRU
eviction, and a pinned set for visible pages. Do not use `mmap` for document content.

## Alternatives considered

- **mmap:**
  - Truncation by another process (log rotation with copytruncate) raises **SIGBUS**
    on access, and handling it needs signal-handler tricks.
  - Network filesystem errors surface as SIGBUS too.
  - On Windows, an active mapping stops other processes from truncating the file
    (`ERROR_USER_MAPPED_FILE`), which breaks log writers.
  - Page faults happen on whatever thread touches the memory, including the UI
    thread, which violates NFR-RES-1 invisibly.
  - Mapped memory cannot be bounded or attributed per document.
- **O_DIRECT / unbuffered I/O only:** loses OS readahead and cross-process caching,
  has alignment constraints, and is not portable (macOS uses `F_NOCACHE`).

## Consequences

- Hot data is double-cached in the OS page cache and Otworz's cache. This is bounded
  by the cache budget (64 MiB) and accepted.
- A copy from kernel to user space per read. Negligible at viewport sizes, and
  bypassed for sequential scans that use their own buffers.
- Errors (EIO, ESTALE, short reads) arrive as values and can be handled.

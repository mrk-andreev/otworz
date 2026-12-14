# ADR-0010: Search with `memchr` and `regex-automata`, no custom SIMD

- Status: Accepted
- Date: 2026-12-13

## Context

The brief proposed "SIMD-accelerated search". The target is literal search near
sequential storage bandwidth (NFR-PERF-8).

## Decision

- **Literal search:** `memchr::memmem`, which is SIMD-accelerated (SSE2, AVX2, NEON)
  and has runtime dispatch.
- **Case-insensitive and regex search:** `regex-automata` over bytes. Its prefilters
  include SIMD Teddy and Aho-Corasick.
- **Chunking:** search runs over snapshot pieces in chunks (default 4 MiB), with
  overlap `max_match_len - 1`. Regex matches are length-capped (FR-FIND-2).
- **Parallelism:** independent regions run as separate jobs. The degree of
  parallelism depends on the storage class (spike S3).
- **No hand-written SIMD** unless profiling shows these crates are the bottleneck on
  reference hardware.

## Consequences

- Cold search is I/O-bound, so the work goes into the I/O path (readahead,
  `fadvise`, parallelism), not the kernels.
- These are the same engines ripgrep uses, which makes ripgrep a fair baseline for
  warm-cache performance.

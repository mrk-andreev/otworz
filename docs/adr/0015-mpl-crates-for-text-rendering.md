# ADR-0015: Accept two MPL-2.0 crates for text rendering

- **Status:** Accepted
- **Date:** 2026-12-14

## Context

GPUI draws text on macOS only with `gpui_platform`'s `font-kit` feature. That feature
brings in `option-ext` (macOS, through `dirs`) and `dwrote` (Windows), both MPL-2.0. The licence
policy (requirements.md §6, `deny.toml`) allows only permissive licences.

## Decision

Allow MPL-2.0 for exactly these two crates, as per-crate exceptions in `deny.toml`.
MPL-2.0 stays rejected for everything else.

## Consequences

- MPL-2.0 is copyleft per file. Otworz's own code stays MIT.
- We use both crates unmodified. Changing them would oblige us to publish the changed
  files.
- Release packages must include the MPL-2.0 notice and say where the source is. This is
  a release task for v1.

## Alternatives considered

- **A text system of our own on Core Text and DirectWrite:** a large amount of platform
  code to avoid two small dependencies.
- **Another UI framework:** would reopen ADR-0003 for a licence that does not restrict us.

# ADR-0001: Record architecture decisions

- Status: Accepted
- Date: 2026-12-13

## Context

The project has several decisions that are tempting to revisit: the UI framework,
the buffer model, the save strategy. The engineering principles (requirements.md
NFR-ENG-3) require them to be documented.

## Decision

Record each significant architectural decision as an ADR in `docs/adr/`, using the
template. "Significant" means any of the following:

- it changes a crate boundary or the dependency rules;
- it adds a dependency to a core crate;
- it changes a data format on disk (journal, settings);
- it affects a performance target or a requirement;
- it reintroduces a non-goal.

## Consequences

- PRs that make such changes must reference or add an ADR.
- ADRs that depend on spikes stay *Proposed* until the spike reports.

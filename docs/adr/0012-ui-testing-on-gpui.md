# ADR-0012: UI testing as a thin facade over GPUI's test infrastructure

- Status: Proposed. Depends on spike S6.
- Date: 2026-12-13

## Context

Testing needs Playwright-like capabilities: semantic locators, input automation,
auto-waiting, screenshots, traces, isolation, determinism.

GPUI, verified 2026-12-13 (testing.md §3), already provides:

- seeded deterministic scheduling and virtual time;
- `TestAppContext` and `VisualTestContext` with keystroke, mouse and prompt
  simulation;
- `debug_selector` and `debug_bounds` element lookup;
- `HeadlessAppContext::capture_screenshot` with real renderers;
- proptest integration.

## Decision

Build `tests/ui` as a **thin facade** over these:

- **Locators:** role and name (through AccessKit if reachable, otherwise a test-only
  registry), test IDs (`debug_selector`), and editor text (through the model).
- **Waiting:** auto-wait expectations driven by `run_until_parked` and
  `advance_clock`.
- **Screenshots:** per-OS screenshot baselines.
- **Traces:** JSON Lines execution traces.
- **Isolation:** each test gets its own isolated `App`.

Do not build an out-of-process driver or an OS accessibility-based automation tool.

## Alternatives considered

- **OS-level automation:** XCUITest, UI Automation, AT-SPI or WebDriver-style
  drivers. They are slow, non-deterministic and need a different implementation per
  OS. They might be useful later for a small smoke suite on packaged builds.
- **Pixel-based testing only:** brittle and opaque.

## Consequences

- Tests run in-process and are deterministic and fast. Packaged-binary behaviour
  (installers, file associations) needs a few separate smoke tests.
- The facade depends on GPUI test APIs, so GPUI upgrades may break it.

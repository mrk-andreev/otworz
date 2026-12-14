# ADR-0003: GPUI for the UI, confined to `otworz-app`

- Status: Proposed. Becomes Accepted when spike S1 passes its exit criteria.
- Date: 2026-12-13
- Validation: spike S1 (roadmap.md)

## Context

Otworz needs a fast custom text view, GPU rendering, IME, accessibility and
deterministic UI tests on macOS, Windows and Linux.

Facts about GPUI, verified against `zed-industries/gpui` on 2026-12-13:

- It is published on crates.io as `gpui`, version 0.3.0 (2026-12-09), and is
  developed in its own repository.
- It supports macOS (Metal), Windows (Direct3D 11) and Linux (wgpu), with WebAssembly
  and iOS as experimental. It is licensed Apache-2.0.
- It is pre-1.0 with breaking changes, has no MSRV, and tracks the latest stable Rust.
- It ships a deterministic test scheduler, mock and headless platforms,
  real-renderer screenshots, and AccessKit roles and labels.
- Its README asks applications to add `[patch.crates-io]` entries for some
  transitive dependency fixes (calloop and khronos-egl on Linux).

## Decision

1. Use GPUI as the UI framework, pinned to an exact version or git revision.
2. Only `otworz-app` depends on `gpui`, enforced by `xtask check-deps`. All editor
   logic lives in GUI-free crates (`otworz-editor` and below), which produce a
   `DisplaySnapshot` that the app layer renders.
3. Upgrade GPUI deliberately, at most once per quarter unless a fix is needed, in
   PRs labelled `gpui-upgrade`.

## Exit criteria (from S1)

- Warm start < 300 ms on all three OSes.
- Baseline heap ≤ 40 MiB.
- IME works on macOS and Windows.
- No blocking defects on Wayland or X11.

If any of these fails, evaluate the fallbacks below with the same harness.

## Spike S1 results so far (macOS, 2026-12-13)

> **Withdrawn 2026-12-14.** The spike was built without the `font-kit` feature, so
> GPUI drew no text. The numbers below exclude all text work and must be re-measured.
> `font-kit` also pulls in `option-ext` (macOS) and `dwrote` (Windows), both MPL-2.0,
> accepted in ADR-0015.

Details are in `spikes/s1-gpui/RESULTS.md`. Measured on an M4 Pro (not a reference
machine), using runtime-compiled shaders, so startup is an upper bound.

- Warm start to first frame: **163 ms** median.
- Rust heap: **2.6 MB**.
- CPU frame time while scrolling 1M lines: **0.46 ms** p50, **0.95 ms** p99.
- Binary: 8.4 MB stripped. Dependencies: 259 crates on macOS.
- Policy: GPUI passes `cargo deny` after limiting checks to the desktop targets and
  adding narrow exceptions:
  - `cbindgen`: build-only, MPL-2.0.
  - `smol`: allowed only inside `gpui_platform_linux`.

**Open:** Linux (Wayland and X11), Windows, and manual IME testing. The ADR stays
Proposed until those pass.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| egui (+ wgpu) | Simple, mature, cross-platform | Immediate mode redraws cost power; text-editing quality and IME are weaker; you build your own text view anyway |
| Iced | Elm architecture, wgpu, active project | Custom text view needed; testing story is weaker |
| Slint | Declarative, good tooling, testing support | Licensing (GPL, commercial or royalty-free terms need review); custom text view needed |
| Floem (Lapce) | Built for an editor | Smaller community; Lapce's own large-file behaviour is not a model to follow |
| Xilem / Masonry | Promising architecture | Early-stage |
| Native per platform (AppKit, Win32, GTK) | Truly native look and accessibility | Three UI implementations to maintain |
| Tauri or another web stack | Fast to build | Contradicts the startup, memory and latency targets |

## Consequences

- **Positive:** a proven editor-grade renderer, and test infrastructure that covers
  most of the Playwright-like needs (ADR-0012).
- **Negative:** a heavy dependency tree, which partly contradicts the "minimal
  dependency footprint" goal (accepted, see requirements.md §9.4). Breaking changes
  have to be absorbed, and the toolchain must track latest stable.
- **Reversibility:** if it is replaced, only `otworz-app` and the UI tests are
  rewritten.

# ADR-0023: The application icon, and how each system gets it

- Status: Accepted (requested by the user, 2026-12-16)
- Date: 2026-12-16
- Validation: by hand, since no automated test sees the Dock, the taskbar or a window
  manager. On macOS, the application starts with the icon code; the Dock is still to be
  looked at. The Windows and Linux builds run in CI, but nobody has looked at the icon
  there yet.

## Context

The user chose a picture for the icon: a document with lines of text and a caret, in an
orbit of neon green, cyan and magenta, on a transparent background (1254 × 1254 pixels).
Otworz has no installer or application bundle yet; `otworz` runs as a plain executable.
Each system takes the icon from somewhere else: macOS from a bundle or from the running
application, Windows from a resource in the executable, X11 from the window, and
Wayland from the desktop file named by the window's `app_id`.

## Decision

- **The picture** in `crates/otworz-app/icons/otworz.png` (1024 × 1024) is the source of
  all others. It was made once from the user's file:
  1. Pixels with alpha below 4, a faint haze left by removing the background, became
     transparent.
  2. The picture's alpha of 253 became 255, so the document is not see-through.
  3. The picture was centred in a square so that it is 880 of 1024 pixels wide, about the
     size other icons look in the Dock.
  4. `sips` scaled it to every size below.
- **macOS:** the icon is set in the Dock and the app switcher at start, from
  `otworz-512.png`, which is compiled into the executable (176 kB), with
  `NSApplication.setApplicationIconImage`. AppKit decodes the image only when the Dock
  draws it. That one call is `unsafe` and is allowed for this function alone, with a
  SAFETY comment, as `Cargo.toml` asks of platform code. Tests do not set it.
- **Windows:** `build.rs` compiles `otworz.rc` into the executable with `embed-resource`,
  which GPUI builds already for its manifest. The `.rc` holds `otworz.ico` (16 to 256
  pixels, as PNG) as icon resource 1. Explorer shows it, and GPUI's windows load icon 1
  for the title bar and the taskbar.
- **Linux:** windows on X11 get `otworz-128.rgba`, 128 × 128 raw RGBA, so nothing is
  decoded at start. `image` is used for its type only, with no formats. Windows have the
  `app_id` `otworz`, so a desktop file `otworz.desktop` with an icon named `otworz` will
  give Wayland the icon once packages install them.
- **The look stays the user's:** no rounded-square background is added. The picture is
  used as given, with transparency.

## Alternatives considered

- **An application bundle (`Otworz.app`) with `AppIcon.icns` now.** It would also show the
  icon in Finder and before start. It belongs with packaging (the `.app` bundle and the CLI
  link in architecture.md §10), which does not exist yet. `iconutil` makes the `.icns`
  from `otworz.png` then. Since macOS 26, a bundle icon that is not a rounded square
  is drawn on a grey rounded square. Packaging will need to choose between that, a
  rounded square background, or an Icon Composer icon.
- **Making the sizes at build time, in `xtask`.** That needs an image crate in `xtask`,
  which is free of dependencies on purpose. The pictures change rarely; they are kept in
  the repository instead.
- **Decoding a PNG for X11.** It would need the `png` feature of `image` and time at
  start; 64 kB of raw pixels need neither.

## Consequences

- About 1 MB of pictures in the repository. The executable grows by 176 kB on macOS,
  80 kB on Windows and 64 kB on Linux.
- A new icon means making all four files again from a new `otworz.png`, as above.
- On Wayland there is no icon until a package installs `otworz.desktop` and the icon.
- At 16 and 24 pixels the lines of the document blur together. A simpler picture for
  small sizes can come later.

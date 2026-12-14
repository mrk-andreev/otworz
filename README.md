# Otworz

![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon%20%7C%20Intel-000000?logo=apple&logoColor=white)
![Linux](https://img.shields.io/badge/Linux-Debian%2FUbuntu%20%7C%20Fedora%2FRHEL%20%7C%20Arch%20%7C%20AppImage-FCC624?logo=linux&logoColor=black)
![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?logo=windows&logoColor=white)
![License](https://img.shields.io/badge/license-MIT-blue)

**Just open a file. Any file. Any size.**

Otworz (Polish *otwórz*, "open!") is a fast, open-source, cross-platform desktop text editor built in Rust and GPUI. It opens 1 KB config files and 1 TB logs with the same bounded memory, instant startup, and byte-exact fidelity — no projects, no workspace setup, no telemetry.

![Otworz editing Cargo.toml in dark theme on macOS](docs/screenshots/otworz-dark.png)

## Why Otworz?

Modern code editors load the entire file into RAM and stall or refuse once files grow past tens of megabytes. Large-file viewers are commercial, single-platform, or read-only. **Otworz bridges both worlds:**

- **Constant memory at any file size** — positional `pread` with a bounded page cache and sparse line index (no `mmap`, never loads the whole file into RAM).
- **Byte-exact editing & safe saves** — only the bytes you touch change; invalid UTF-8, line endings, permissions, symlinks, and extended attributes survive round-trips. Atomic saves with crash recovery journals protect unsaved work.
- **Everyday editor feel** — multiple cursors (up to 10,000), syntax highlighting for 25 languages (with manual override), incremental literal/regex/whole-word search, lazy whole-file Replace All and LF/CRLF/UTF-8 conversion, Follow Tail for live logs, dark/light/system themes, and single-instance tabs (`otworz path[:line[:col]]`).
- **Offline & private by design** — zero network crates, zero telemetry, zero accounts. Local crash logs only.

## Installation

Download prebuilt packages for **macOS** (`.tar.gz` with `Otworz.app`), **Linux** (`.deb`, `.rpm`, `.AppImage`, `.tar.gz`), and **Windows** (`.zip`) from **[GitHub Releases](https://github.com/mrk-andreev/otworz/releases)**.

See **[docs/install.md](docs/install.md)** for full platform setup, OS "Open with" integration, unsigned-build instructions, and building from source.

> **Status:** Early release candidate. Tested on macOS; Linux and Windows CI & desktop verification are in progress. Performance targets in [docs/benchmarks.md](docs/benchmarks.md) remain targets until published reference-machine runs back them.

## Documentation

- [Installation & file associations](docs/install.md)
- [Requirements & design decisions](docs/requirements.md)
- [Architecture](docs/architecture.md) · [ADRs](docs/adr/)
- [Benchmarks](docs/benchmarks.md) · [Competitive analysis](docs/competitive-analysis.md)
- [Roadmap](docs/roadmap.md) · [Testing strategy](docs/testing.md)

## License

MIT. See [LICENSE](LICENSE).

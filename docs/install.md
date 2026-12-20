# Installing Otworz

Release archives are published on [GitHub Releases](https://github.com/mrk-andreev/otworz/releases) with `SHA256SUMS.txt`.

> **Unsigned builds (decision D-6):** Release binaries are currently unsigned. Both macOS Gatekeeper and Windows SmartScreen will show a warning on first launch until you allow the app.

## macOS

1. Download `otworz-macos-arm64.tar.gz` (Apple Silicon) or `otworz-macos-x86_64.tar.gz` (Intel) and extract `Otworz.app` to `/Applications/`.
2. Optional CLI symlink:
   ```sh
   ln -sf /Applications/Otworz.app/Contents/MacOS/otworz /usr/local/bin/otworz
   ```
3. **Gatekeeper workaround:** The app is signed ad hoc, not by an identified developer. On first launch macOS says it cannot verify Otworz: open **System Settings › Privacy & Security** and click **Open Anyway**. Or remove the quarantine attribute, which is also the only fix for v0.0.1, whose bundle macOS reports as "damaged":
   ```sh
   xattr -dr com.apple.quarantine /Applications/Otworz.app
   ```
4. Finder **Open With** works automatically via `Otworz.app/Contents/Info.plist`.

## Linux

Release binaries are built on Rocky Linux 9 (`glibc 2.34`) so they run across Ubuntu 22.04+, Debian 12+, Fedora 38+, RHEL/Rocky/Alma 9+, openSUSE, and Arch.

### Debian / Ubuntu / Mint / Pop!_OS (`.deb`)
```sh
sudo apt install ./otworz_*_amd64.deb
```

### Fedora / RHEL / Rocky / Alma / openSUSE (`.rpm`)
```sh
sudo dnf install ./otworz-*.x86_64.rpm
# or on openSUSE:
sudo zypper install ./otworz-*.x86_64.rpm
```

### Arch / Manjaro / EndeavourOS (`PKGBUILD`)
Build and install using [packaging/linux/PKGBUILD](https://github.com/mrk-andreev/otworz/blob/main/packaging/linux/PKGBUILD):
```sh
makepkg -si
```

### Universal (`AppImage`)
```sh
chmod +x Otworz-*-x86_64.AppImage
./Otworz-*-x86_64.AppImage
```

### Tarball (`.tar.gz`)
Extract `otworz-linux-x86_64.tar.gz`, place `otworz` on your `PATH`, and copy `otworz.desktop` into `~/.local/share/applications/`:
```sh
install -Dm755 otworz ~/.local/bin/otworz
install -Dm644 otworz.desktop ~/.local/share/applications/otworz.desktop
update-desktop-database ~/.local/share/applications 2>/dev/null || true
```

## Windows

1. Download and extract `otworz-windows-x86_64.zip` (for example to `%LOCALAPPDATA%\Programs\Otworz\`).
2. **SmartScreen workaround:** On first launch, click **More info** → **Run anyway**.
3. **Open with registration (optional, per-user, no admin required):** Edit the path in `otworz-assoc.reg` if needed and double-click it to add Otworz to the Windows **Open with** menu.
4. **Using as `$EDITOR`:** Because `otworz.exe` is a GUI-subsystem binary, use `start /wait otworz --wait FILE` when a shell must wait for the tab to close.

## Building from source

### 1. Prerequisites
- **Rust toolchain:** install via [rustup](https://rustup.rs). The repo pins its toolchain in `rust-toolchain.toml` and `rustup` downloads it automatically.
- **Linux system libraries** (skip on macOS and Windows):
  - **Debian / Ubuntu:**
    ```sh
    sudo apt-get install -y libfontconfig-dev libwayland-dev libxkbcommon-x11-dev libx11-xcb-dev
    ```
  - **Fedora / RHEL:**
    ```sh
    sudo dnf install -y fontconfig-devel wayland-devel libxkbcommon-x11-devel libxcb-devel
    ```
  - **Arch:**
    ```sh
    sudo pacman -S --needed fontconfig wayland libxkbcommon-x11 libxcb
    ```

### 2. Clone and install
```sh
git clone https://github.com/mrk-andreev/otworz.git
cd otworz
cargo install --path crates/otworz-app
```
This builds Otworz once in release mode and installs the `otworz` binary into `~/.cargo/bin/otworz` (`%USERPROFILE%\.cargo\bin\otworz.exe` on Windows).

### 3. Make sure Cargo's bin directory is on your `PATH`
- **macOS / Linux (`~/.zshrc` or `~/.bashrc`):**
  ```sh
  export PATH="$HOME/.cargo/bin:$PATH"
  ```
- **Windows:** `rustup` adds `%USERPROFILE%\.cargo\bin` to `PATH` automatically (open a new terminal if it isn't picked up yet).

### 4. Run
```sh
otworz --version
otworz path/to/file.txt
```

### 5. Update or uninstall
```sh
# Update
git pull && cargo install --path crates/otworz-app

# Uninstall
cargo uninstall otworz-app
```

## Local crash logs (no telemetry)

Otworz never connects to the network and collects no telemetry. If an unexpected panic occurs, Otworz writes a local diagnostic log (version, OS/arch, panic message, and backtrace — never document contents) to:

- **macOS:** `~/Library/Application Support/Otworz/crashes/`
- **Linux:** `~/.config/otworz/crashes/` (or `$XDG_CONFIG_HOME/otworz/crashes/`)
- **Windows:** `%APPDATA%\Otworz\crashes\`

At most 20 crash logs are retained on disk. You can attach the relevant file when reporting an issue via **Help › Report an Issue**.

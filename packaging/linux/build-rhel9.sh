#!/usr/bin/env bash
# Builds the Linux release binary. Runs as root inside a Rocky Linux 9 container, from
# the repository root, with the host's CARGO_HOME and RUSTUP_HOME mounted in.
#
# A binary takes the newest symbol version of each glibc function it calls from the
# glibc it is linked against. Built on Ubuntu 22.04 (glibc 2.35), otworz needed
# hypotf@GLIBC_2.35 and would not start on RHEL 9 (glibc 2.34), which docs/install.md
# promises. RHEL 9 keeps glibc 2.34 for its whole life, so building here keeps the
# floor that packaging/verify/linux.sh checks.
#
# Usage: build-rhel9.sh TARGET OWNER
#   OWNER (uid:gid) gets back everything the build writes into the mounted
#   directories, so the runner's later steps and its cache can read and replace them.
set -euo pipefail

target=$1 owner=$2

# libxkbcommon-x11-devel is in CodeReady Builder (crb), which is off by default.
# freetype-sys compiles its bundled FreeType as C++: it takes the system one only from
# libtool version 24.3.18 (FreeType 2.12.1), and RHEL 9 has 2.10. Hence g++, and no
# freetype-devel.
dnf install -y -q dnf-plugins-core
dnf config-manager --set-enabled crb
dnf install -y -q gcc gcc-c++ pkgconf-pkg-config \
  fontconfig-devel wayland-devel libxkbcommon-x11-devel libxcb-devel libX11-devel

trap 'chown -R "$owner" "${CARGO_TARGET_DIR:-target}" "$CARGO_HOME"' EXIT
cargo build --release --locked -p otworz-app --target "$target"

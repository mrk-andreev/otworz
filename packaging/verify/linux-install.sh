#!/usr/bin/env bash
# Installs a Linux release package on a clean distribution with its own package
# manager, as docs/install.md tells users to, and checks that the declared
# dependencies are enough. Runs as root inside a distribution's container image.
#
# Usage: packaging/verify/linux-install.sh DIST_DIR VERSION
set -euo pipefail

version=$2
# Absolute, because apt takes "dist/x.deb" for a package name, not a file.
dist=$(cd "$1" && pwd)
fail() { echo "::error title=Linux install ($(. /etc/os-release && echo "$PRETTY_NAME"))::$*" >&2; exit 1; }
step() { echo "--- $*"; }

. /etc/os-release
echo "on $PRETTY_NAME, glibc $(ldd --version | head -1 | grep -oE '[0-9]+\.[0-9]+$')"

step "install"
shopt -s nullglob
if command -v apt-get >/dev/null; then
  pkgs=( "$dist"/otworz_"$version"_amd64.deb )
  [[ ${#pkgs[@]} -eq 1 ]] || fail "expected one .deb, found ${#pkgs[@]}"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq "${pkgs[0]}" || fail "apt cannot install ${pkgs[0]##*/}"
elif command -v dnf >/dev/null; then
  pkgs=( "$dist"/otworz-"${version//-/\~}"-*.x86_64.rpm )
  [[ ${#pkgs[@]} -eq 1 ]] || fail "expected one .rpm, found ${#pkgs[@]}"
  dnf install -y -q "${pkgs[0]}" || fail "dnf cannot install ${pkgs[0]##*/}"
elif command -v zypper >/dev/null; then
  pkgs=( "$dist"/otworz-"${version//-/\~}"-*.x86_64.rpm )
  [[ ${#pkgs[@]} -eq 1 ]] || fail "expected one .rpm, found ${#pkgs[@]}"
  zypper --non-interactive install --allow-unsigned-rpm "${pkgs[0]}" || fail "zypper cannot install ${pkgs[0]##*/}"
else
  fail "no apt-get, dnf or zypper here"
fi

step "files"
for f in /usr/bin/otworz /usr/share/applications/otworz.desktop /usr/share/icons/hicolor/512x512/apps/otworz.png; do
  [[ -f $f ]] || fail "the package did not install $f"
done

step "libraries"
missing=$(ldd /usr/bin/otworz 2>&1 | grep -E 'not found|version .* not found' || true)
[[ -z $missing ]] || fail "linked libraries are missing after install:
$missing"
# Loaded with dlopen, so ldd does not list them. GPUI draws with Vulkan, so the
# editor cannot open a window without it. Wayland is needed only in Wayland
# sessions, so its absence is reported, not failed.
libs=$(ldconfig -p)
grep -q 'libvulkan\.so\.1 ' <<<"$libs" || fail "libvulkan.so.1 is not installed; the package must depend on the Vulkan loader"
for lib in libwayland-client.so.0 libwayland-egl.so.1 libEGL.so.1; do
  grep -q "$lib " <<<"$libs" || echo "note: $lib is not installed (needed only on Wayland)"
done

step "runs and reports its version"
out=$(otworz --version) || fail "otworz --version exited with $?"
[[ $out == "otworz $version" ]] || fail "--version printed '$out', expected 'otworz $version'"

echo "OK: installed and ran on $PRETTY_NAME"

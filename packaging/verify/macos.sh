#!/usr/bin/env bash
# Checks a macOS release archive the way a user receives it: unpacked from the
# tarball, not from the build tree. Run by the release workflow before upload.
#
# Usage: packaging/verify/macos.sh ARCHIVE VERSION ARCH
#   ARCH is the one architecture the binary must contain: arm64 or x86_64.
#
# Gatekeeper's own verdict cannot be checked here: `spctl` rejects every build that
# is not notarized, signed ad hoc or not. What it needs from an ad-hoc build is a
# signature that covers the whole bundle, and a broken one makes macOS call the
# downloaded app "damaged", as v0.0.1 was. `codesign --verify --strict` finds that.
set -euo pipefail

archive=$1 version=$2 arch=$3
fail() { echo "::error title=macOS package::$(basename "$archive"): $*" >&2; exit 1; }
step() { echo "--- $*"; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

step "archive holds only Otworz.app"
tops=$(tar -tzf "$archive" | cut -d/ -f1 | sort -u)
[[ $tops == "Otworz.app" ]] || fail "top-level entries are: $(echo $tops)"
tar -xzf "$archive" -C "$work"
app=$work/Otworz.app
plist=$app/Contents/Info.plist

step "Info.plist"
plutil -lint "$plist" >/dev/null || fail "Info.plist does not parse"
get() { /usr/libexec/PlistBuddy -c "Print :$1" "$plist" 2>/dev/null || fail "Info.plist has no $1"; }
exe=$(get CFBundleExecutable)
[[ -x $app/Contents/MacOS/$exe ]] || fail "CFBundleExecutable $exe is not an executable in Contents/MacOS"
icon=$(get CFBundleIconFile)
[[ -f $app/Contents/Resources/$icon ]] || fail "CFBundleIconFile $icon is not in Contents/Resources"
for key in CFBundleShortVersionString CFBundleVersion; do
  [[ $(get $key) == "$version" ]] || fail "$key is $(get $key), expected $version"
done
[[ $(get CFBundlePackageType) == APPL ]] || fail "CFBundlePackageType is not APPL"

step "architecture"
bin=$app/Contents/MacOS/$exe
archs=$(lipo -archs "$bin")
[[ $archs == "$arch" ]] || fail "binary architectures are '$archs', expected '$arch'"

step "linked libraries are part of macOS"
# A library from Homebrew or the build machine would be missing on users' Macs.
foreign=$(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -vE '^(/usr/lib/|/System/Library/)' || true)
[[ -z $foreign ]] || fail "links libraries outside macOS: $foreign"

step "code signature covers the bundle"
codesign --verify --deep --strict --verbose=2 "$app" 2>&1 || fail "the bundle signature is missing or broken; macOS will report the app as damaged"
details=$(codesign -dv "$app" 2>&1)
grep -q 'Sealed Resources=none' <<<"$details" && fail "the signature seals no resources"
grep -q 'Info.plist=not bound' <<<"$details" && fail "the signature does not bind Info.plist"

step "runs and reports its version"
if [[ $arch == "$(uname -m)" ]] || arch -"$arch" /usr/bin/true 2>/dev/null; then
  out=$(arch -"$arch" "$bin" --version) || fail "--version exited with $?"
  [[ $out == "otworz $version" ]] || fail "--version printed '$out', expected 'otworz $version'"
else
  echo "skipped: this machine cannot run $arch"
fi

echo "OK: $(basename "$archive")"

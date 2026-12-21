#!/usr/bin/env bash
# Checks the Linux release packages as built, before upload: their names, metadata
# and file lists, that every package carries the same binary, and that the binary
# runs and needs no newer glibc than the oldest distribution docs/install.md names.
# Installing them on clean distributions is packaging/verify/linux-install.sh.
#
# Usage: packaging/verify/linux.sh DIST_DIR VERSION
# Needs dpkg-deb, rpm, rpm2cpio, cpio, objdump and desktop-file-validate.
set -euo pipefail

version=$2
# Absolute, because the rpm and AppImage checks run from inside the work directory.
dist=$(cd "$1" && pwd)
# The oldest glibc among the distributions docs/install.md promises: RHEL 9 and its
# rebuilds ship 2.34. Change both together.
glibc_floor=${GLIBC_FLOOR:-2.34}
rpm_version=${version//-/\~}

fail() { echo "::error title=Linux package::$*" >&2; exit 1; }
step() { echo "--- $*"; }
one() { # exactly one file matches the pattern
  # shellcheck disable=SC2206 # the pattern is meant to glob
  local matches=( $1 )
  [[ ${#matches[@]} -eq 1 && -f ${matches[0]} ]] || fail "expected one file matching $1, found: ${matches[*]}"
  echo "${matches[0]}"
}
same_files() { # the listing in $1 equals the lines in $2
  diff <(sort <<<"$1") <(sort <<<"$2") >/dev/null || fail "$3 holds:
$1
expected:
$2"
}
runs() { # the binary $1 prints the version
  local out
  out=$("$1" --version) || fail "$2: --version exited with $?"
  [[ $out == "otworz $version" ]] || fail "$2: --version printed '$out', expected 'otworz $version'"
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

tarball=$(one "$dist/otworz-linux-x86_64.tar.gz")
deb=$(one "$dist/otworz_${version}_amd64.deb")
rpm=$(one "$dist/otworz-${rpm_version}-*.x86_64.rpm")
appimage=$(one "$dist/Otworz-${version}-x86_64.AppImage")

step "tarball $(basename "$tarball")"
same_files "$(tar -tzf "$tarball" | grep -v '/$')" "otworz/otworz
otworz/otworz.desktop
otworz/LICENSE
otworz/README.md" "the tarball"
mkdir "$work/tar" && tar -xzf "$tarball" -C "$work/tar"
bin=$work/tar/otworz/otworz
desktop-file-validate "$work/tar/otworz/otworz.desktop" || fail "otworz.desktop does not validate"
runs "$bin" "tarball"

step "binary"
grep -q 'ELF 64-bit LSB pie executable, x86-64' <<<"$(file -b "$bin")" || fail "not an x86-64 executable: $(file -b "$bin")"
needed=$(objdump -T "$bin" | grep -oE 'GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?' | sed 's/GLIBC_//' | sort -uV | tail -1)
echo "needs glibc $needed (floor $glibc_floor)"
if [[ $(printf '%s\n%s\n' "$needed" "$glibc_floor" | sort -V | tail -1) != "$glibc_floor" ]]; then
  fail "the binary needs glibc $needed, newer than $glibc_floor, which docs/install.md promises (RHEL 9). Symbols:
$(objdump -T "$bin" | grep -E "GLIBC_$needed\b")"
fi
# The ELF build ID names the build and survives stripping, which rpmbuild does.
build_id() { readelf -n "$1" | awk '/Build ID/ {print $3}'; }
id=$(build_id "$bin")
[[ -n $id ]] || fail "the binary has no ELF build ID"
same_binary() { [[ $(build_id "$1") == "$id" ]] || fail "$2 carries a different build than the tarball"; }

step "deb $(basename "$deb")"
[[ $(dpkg-deb -f "$deb" Package) == otworz ]] || fail "deb Package is not otworz"
[[ $(dpkg-deb -f "$deb" Version) == "$version" ]] || fail "deb Version is $(dpkg-deb -f "$deb" Version)"
[[ $(dpkg-deb -f "$deb" Architecture) == amd64 ]] || fail "deb Architecture is not amd64"
same_files "$(dpkg-deb -c "$deb" | awk '$1 !~ /^d/ {print $6}')" "./usr/bin/otworz
./usr/share/applications/otworz.desktop
./usr/share/icons/hicolor/512x512/apps/otworz.png" "the deb"
dpkg-deb -x "$deb" "$work/deb"
[[ $(stat -c %a "$work/deb/usr/bin/otworz") == 755 ]] || fail "deb: /usr/bin/otworz is not mode 755"
same_binary "$work/deb/usr/bin/otworz" "the deb"

step "rpm $(basename "$rpm")"
[[ $(rpm -qp --qf '%{NAME} %{VERSION} %{ARCH}' "$rpm") == "otworz $rpm_version x86_64" ]] ||
  fail "rpm metadata is '$(rpm -qp --qf '%{NAME} %{VERSION} %{ARCH}' "$rpm")'"
rpm -K --nosignature "$rpm" >/dev/null || fail "rpm digests do not match"
# rpmbuild adds /usr/lib/.build-id links to every package.
same_files "$(rpm -qlp "$rpm" | grep -v '^/usr/lib/.build-id')" "/usr/bin/otworz
/usr/share/applications/otworz.desktop
/usr/share/icons/hicolor/512x512/apps/otworz.png" "the rpm"
mkdir "$work/rpm" && (cd "$work/rpm" && rpm2cpio "$rpm" | cpio -idm --quiet)
same_binary "$work/rpm/usr/bin/otworz" "the rpm"

step "AppImage $(basename "$appimage")"
[[ -x $appimage ]] || chmod +x "$appimage"
# Extracting needs no FUSE, which CI runners and containers often lack.
(cd "$work" && "$appimage" --appimage-extract >/dev/null) || fail "the AppImage does not extract"
root=$work/squashfs-root
for f in AppRun otworz.desktop otworz.png usr/bin/otworz; do
  [[ -e $root/$f ]] || fail "the AppImage has no $f"
done
desktop-file-validate "$root/otworz.desktop" || fail "the AppImage's otworz.desktop does not validate"
same_binary "$root/usr/bin/otworz" "the AppImage"
runs "$root/AppRun" "AppImage"

echo "OK: Linux packages $version"

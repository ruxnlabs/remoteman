#!/usr/bin/env bash
# Build KWin from the distribution's own PKGBUILD with the patches in this folder, for Arch Linux
# and CachyOS. See README.md here.
#
#   ./build-arch.sh                 build in a container (podman), package to ./out
#   CHECK_ONLY=1 ./build-arch.sh    only fetch the sources and apply the patches
#
# Settings (environment):
#   IMAGE       container image: docker.io/cachyos/cachyos-v3:latest (default) for CachyOS,
#               docker.io/library/archlinux:latest for Arch
#   VERSION     the KWin package version to build against, e.g. 6.8.3-3.1; default: whatever the
#               image's repositories have now (that is the one to build: see README.md)
#   OUT         where the package goes (default ./out)
#   JOBS        parallel compile jobs (default 3)
#   MEMORY      the container's memory limit (default 6g)
#   MARCH       -march for the compiler (default x86-64-v3, as CachyOS's v3 packages; the image's
#               makepkg.conf says -march=native, which would tie the package to the build machine)
#   LTO         1 builds with link-time optimisation like the distribution (needs much more memory)
#   CHECK_ONLY  1 stops after the patches are applied (makepkg --nobuild)
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ARCH_PACKAGING=https://gitlab.archlinux.org/archlinux/packaging/packages/kwin.git
MARKER="remoteman kwin-vrr"

if [[ -z "${KWIN_VRR_IN_CONTAINER:-}" ]]; then
    IMAGE=${IMAGE:-docker.io/cachyos/cachyos-v3:latest}
    OUT=${OUT:-$PWD/out}
    mkdir -p "$OUT"
    OUT=$(cd "$OUT" && pwd)
    exec podman run --rm --security-opt label=disable --memory="${MEMORY:-6g}" \
        -e KWIN_VRR_IN_CONTAINER=1 -e VERSION="${VERSION:-}" -e JOBS="${JOBS:-3}" -e MARCH="${MARCH:-x86-64-v3}" \
        -e LTO="${LTO:-0}" -e CHECK_ONLY="${CHECK_ONLY:-0}" -e IMAGE="$IMAGE" \
        -v "$HERE":/patches:ro -v "$OUT":/out "$IMAGE" bash /patches/build-arch.sh
fi

# --- in the container, as root ---
say() { printf '\n== %s\n' "$*"; }

say "Updating the build system to the repositories' state"
# pacman 7 refuses to run some hooks with network access in a container; they don't matter here.
pacman -Syu --noconfirm --needed base-devel git sudo >/tmp/pacman.log 2>&1 || { tail -20 /tmp/pacman.log; exit 1; }

repo_version=$(LC_ALL=C pacman -Si kwin | awk '/^Version/ { print $3; exit }')
VERSION=${VERSION:-$repo_version}
if [[ "$VERSION" != "$repo_version" ]]; then
    echo "The repositories have kwin $repo_version, not $VERSION. A package has to be built against the" >&2
    echo "libraries of the system it goes on, and the repositories only have their current ones: update" >&2
    echo "that system first (pacman -Syu) and build for the version it then has." >&2
    exit 1
fi
pkgver=${VERSION%-*}
pkgrel=${VERSION#*-}
# CachyOS rebuilds Arch's package unchanged and adds .1, .2 to its pkgrel (6.8.3-3.1 is Arch's 6.8.3-3).
arch_tag="$pkgver-${pkgrel%%.*}"
say "KWin $VERSION from Arch's PKGBUILD $arch_tag"

mkdir -p /build && cd /build
git clone -q --depth 1 --branch "$arch_tag" "$ARCH_PACKAGING" kwin
cd kwin
arch_commit=$(git rev-parse --short HEAD)
mapfile -t patches < <(cd /patches && ls -1 [0-9][0-9][0-9][0-9]-*.patch)
cp "${patches[@]/#//patches/}" .
sums=()
for p in "${patches[@]}"; do sums+=("'$(sha256sum "$p" | cut -d' ' -f1)'"); done

# The PKGBUILD as the distribution has it, plus: our pkgrel (the distribution's own, so that the
# next distribution package replaces this one), a marker, the patches, and a prepare() that
# applies them after the distribution's own patches.
cat >>PKGBUILD <<EOF

# --- added by build-arch.sh ($MARKER) ---
pkgrel=$pkgrel
pkgdesc+=' ($MARKER: adaptive sync on virtual outputs)'
provides+=('kwin-vrr=$pkgver')
source+=(${patches[*]})
sha256sums+=(${sums[*]})
if declare -F prepare >/dev/null; then
  eval "_distro_\$(declare -f prepare)"
else
  _distro_prepare() { :; }
fi
prepare() {
  _distro_prepare
  cd "\$srcdir/\$pkgname-\$pkgver"
  local p
  for p in ${patches[*]}; do
    echo "Applying \$p"
    patch -p1 -N -i "\$srcdir/\$p"
  done
}
EOF

# The image's makepkg.conf, with a portable -march, our job count and (unless LTO=1) no LTO.
cp /etc/makepkg.conf /build/makepkg.conf
cat >>/build/makepkg.conf <<EOF

# --- build-arch.sh ---
CFLAGS="\${CFLAGS//-march=native/-march=$MARCH -mtune=generic}"
CXXFLAGS="\${CXXFLAGS//-march=native/-march=$MARCH -mtune=generic}"
MAKEFLAGS="-j$JOBS"
NINJAFLAGS="-j$JOBS"
PACKAGER="$MARKER build-arch.sh <kwin-vrr@localhost.invalid>"
EOF
if [[ "$LTO" != 1 ]]; then
    # shellcheck disable=SC2016 # expanded by makepkg
    echo 'OPTIONS=("${OPTIONS[@]/#lto/!lto}")' >>/build/makepkg.conf
fi
export CMAKE_BUILD_PARALLEL_LEVEL=$JOBS

useradd -m bau 2>/dev/null || true
chown -R bau: /build
mode=()
if [[ "$CHECK_ONLY" == 1 ]]; then
    mode=(--nobuild --nodeps)
else
    say "Installing the build dependencies"
    mapfile -t deps < <(sudo -u bau makepkg --printsrcinfo | awk -F' = ' '/^\t(make)?depends = / { print $2 }')
    pacman -S --noconfirm --needed "${deps[@]}" >>/tmp/pacman.log 2>&1 || { tail -20 /tmp/pacman.log; exit 1; }
fi

# The release tarball's checksum is in the PKGBUILD; its PGP signature isn't checked (no keyring here).
say "makepkg ${mode[*]}"
if ! sudo -u bau env CMAKE_BUILD_PARALLEL_LEVEL="$JOBS" makepkg --config /build/makepkg.conf --skippgpcheck --noconfirm "${mode[@]}" 2>&1 | tee /build/makepkg.log; then
    if grep -q "A failure occurred in prepare()" /build/makepkg.log; then
        echo >&2
        echo "The patches don't apply to KWin $VERSION. Stay on the distribution's KWin (everything works," >&2
        echo "only adaptive sync on remoteman's monitor is missing) until the patches are brought up to date." >&2
        exit 2
    fi
    exit 1
fi

if [[ "$CHECK_ONLY" == 1 ]]; then
    say "The patches apply to KWin $VERSION"
    exit 0
fi

pkg=$(ls /build/kwin/kwin-"$VERSION"-*.pkg.tar.zst)
cp "$pkg" /out/
{
    echo "package:     $(basename "$pkg")"
    echo "sha256:      $(sha256sum "$pkg" | cut -d' ' -f1)"
    echo "built:       $(date -u +%Y-%m-%dT%H:%MZ) in $IMAGE"
    echo "PKGBUILD:    Arch $arch_tag ($arch_commit), pkgrel $pkgrel"
    echo "flags:       -march=$MARCH, LTO=$LTO"
    for p in "${patches[@]}"; do echo "patch:       $p $(sha256sum "/patches/$p" | cut -d' ' -f1)"; done
    echo
    echo "Built against (the system it goes on must have the same, see README.md):"
    pacman -Q qt6-base qt6-declarative qt6-wayland libplasma kwayland kdecoration wayland mesa libdrm libdisplay-info libpipewire 2>/dev/null || true
} | tee "/out/$(basename "$pkg" .pkg.tar.zst).txt"
say "Done: /out/$(basename "$pkg")"

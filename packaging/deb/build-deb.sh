#!/usr/bin/env bash
# Build a .deb for Cordial by hand. cargo-deb and dh_auto_install assume one crate is the package
# and this is a virtual workspace, so the binaries are compiled directly, staged, and packed with
# dpkg-deb.
#
# Usage:
#     packaging/deb/build-deb.sh [--outdir DIR]
#
# Needs: cargo (stable, matching the workspace's rust-version), clang and clang++ as CC/CXX (GCC
# cannot compile bionic, see native/CMakeLists.txt), cmake, pkg-config, dpkg-deb, and:
#
#     apt install libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev \
#         libpipewire-0.3-dev libpulse-dev libasound2-dev libboost-dev
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
outdir="$repo/dist/deb"
while [ $# -gt 0 ]; do
    case "$1" in
        --outdir) outdir=$2; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

cd "$repo"
eval "$(packaging/version.sh)"

# Debian version syntax: '+' sorts a snapshot after the tag it follows. '~' would sort it before,
# which is for pre-releases.
if [ "$CORDIAL_COMMITS" = "0" ]; then
    pkgversion="$CORDIAL_VERSION"
else
    pkgversion="${CORDIAL_VERSION}+${CORDIAL_COMMITS}.g${CORDIAL_SHORTHASH}"
fi
debversion="${pkgversion}-1"

echo "==> building cordial ${CORDIAL_DESCRIBE} (deb version ${debversion})"

export CC=clang CXX=clang++
# `CORDIAL_GIT_SHA`, not a version: `Cargo.toml` is the version and a packager may not override it.
# The build may run outside a git checkout, so the commit is passed in.
export CORDIAL_GIT_SHA

# Both crates' `webview` features: with only one, the linker drops webview::open and the build
# succeeds with no WebKitGTK, which the readelf check below catches. `cordial-runtime/vr` is Play in
# VR (ADR-053), and why the build needs libboost-dev.
cargo build --release --locked \
    --features cordial-shell/webview,cordial-runtime/webview,cordial-runtime/vr

readelf -d target/release/cordial-run | grep -qi webkit || {
    echo "cordial-run linked no WebKitGTK; the webview features did not take" >&2
    exit 1
}

root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT

# Both binaries side by side: launch.rs looks for the loader only as the sibling of current_exe.
install -Dm755 target/release/cordial-shell "$root/usr/bin/cordial-shell"
# **`cordial` is the command; `cordial-shell` is the file.** A symlink, so anything that already
# invokes `cordial-shell` keeps working. `cordial-run` gets no alias: it is not run by hand.
ln -sf cordial-shell "$root/usr/bin/cordial"
install -Dm755 target/release/cordial-run   "$root/usr/bin/cordial-run"
install -Dm755 target/release/cordial-rosemary "$root/usr/bin/cordial-rosemary"
install -Dm755 target/release/cordial-session "$root/usr/bin/cordial-session"

# **Strip our own binaries, which are almost entirely debug info** (`cordial-run` is 207 MB
# unstripped, 16 MB stripped). `[profile.release]` sets `debug = true` for debugging on a
# developer's machine, and dpkg-deb, unlike debhelper's dh_strip, strips nothing.
strip --strip-debug "$root/usr/bin/cordial-shell" "$root/usr/bin/cordial-run" "$root/usr/bin/cordial-rosemary" "$root/usr/bin/cordial-session"

# The square icons, not the README banner. Both: Frostbite is the holiday name in
# crates/cordial-host-core/src/branding.rs, and a missing icon is blank in the task switcher.
install -Dm644 packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg \
    "$root/usr/share/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg"
install -Dm644 packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg \
    "$root/usr/share/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg"

# Exec=cordial-shell %u, and the %u is not decorative: the entry registers
# x-scheme-handler/roblox-player, which is how a Play button on the website
# reaches a client at all.
# First-party plugins, read-only beside the binary -- see the same block in
# packaging/rpm/cordial.spec for why this is per-package rather than a path
# compiled in.
for plugin in plugins/*/; do
    id=$(basename "$plugin")
    [ -f "$plugin/plugin.json" ] || continue
    install -Dm644 -t "$root/usr/share/cordial/plugins/$id" "$plugin"*
done
install -Dm644 packaging/io.github.luohoa97.Cordial.desktop \
    "$root/usr/share/applications/io.github.luohoa97.Cordial.desktop"
install -Dm644 packaging/io.github.luohoa97.Cordial.metainfo.xml \
    "$root/usr/share/metainfo/io.github.luohoa97.Cordial.metainfo.xml"

packaging/install-translations.sh "$root/usr"

docdir="$root/usr/share/doc/cordial"
install -Dm644 THIRD-PARTY-NOTICES.md "$docdir/THIRD-PARTY-NOTICES.md"
# Apache-2.0 section 4(d): the NOTICE for mocktail-webview, the basis for Cordial's in-experience
# web window, has to travel with a binary distribution.
install -Dm644 NOTICE "$docdir/NOTICE"
install -Dm644 third_party/libbadcpu/LICENSE.upstream "$docdir/libbadcpu-MIT.txt"
install -Dm644 third_party/mcpelauncher-linker/LICENSE "$docdir/mcpelauncher-linker-MIT.txt"
install -Dm644 third_party/mcpelauncher-linker/core/NOTICE "$docdir/aosp-NOTICE.txt"
install -Dm644 third_party/libjnivm/LICENSE "$docdir/libjnivm-MIT.txt"
install -Dm644 third_party/mocktail-webview/LICENSE "$docdir/mocktail-webview-Apache-2.0.txt"
# dynarmic and the externals of it compiled in, for the VR translator. Only an
# x86-64 build compiles them; they are installed on both, as one list.
install -Dm644 third_party/dynarmic/LICENSE.txt "$docdir/dynarmic-0BSD.txt"
install -Dm644 third_party/dynarmic/externals/fmt/LICENSE "$docdir/fmt-MIT.txt"
install -Dm644 third_party/dynarmic/externals/mcl/LICENSE "$docdir/mcl-MIT.txt"
install -Dm644 third_party/dynarmic/externals/robin-map/LICENSE "$docdir/robin-map-MIT.txt"
install -Dm644 third_party/dynarmic/externals/xbyak/COPYRIGHT "$docdir/xbyak-BSD-3-Clause.txt"
install -Dm644 third_party/dynarmic/externals/zydis/LICENSE "$docdir/zydis-MIT.txt"
install -Dm644 third_party/dynarmic/externals/zycore/LICENSE "$docdir/zycore-MIT.txt"
install -Dm644 packaging/deb/copyright "$docdir/copyright"

mkdir -p "$root/DEBIAN"
# `dpkg --print-architecture` gives Debian's own spelling ("arm64", not "aarch64") for the build
# host.
debarch=$(dpkg --print-architecture)
echo "==> debian architecture: $debarch"

# A Debian control file has no comment syntax: dpkg-deb reads a leading `#` as a malformed field
# ("parsing file ... near line 0"). Strip control.in's comment lines.
sed -e "s/@VERSION@/${debversion}/" -e "s/@ARCH@/${debarch}/" -e "/^#/d" packaging/deb/control.in \
  | sed -e "/./,$ !d" > "$root/DEBIAN/control"
# A control file that begins with anything but a field is not worth handing to
# dpkg-deb, whose error would again name the wrong line.
head -1 "$root/DEBIAN/control" | grep -q "^Package:" || {
  echo "error: generated DEBIAN/control does not start with Package:" >&2
  head -3 "$root/DEBIAN/control" >&2
  exit 1
}
# **No substitution variables may survive into the finished control.** `${misc:Depends}` and
# `${shlibs:Depends}` are debhelper's, nothing here expands them, and dpkg-deb rejects them with
# "invalid package name". Caught here rather than after another full build.
if grep -n '\${' "$root/DEBIAN/control" >&2; then
  echo "error: unexpanded substitution variable in DEBIAN/control (see above)." >&2
  echo "       debhelper expands those and this package is built without it;" >&2
  echo "       list the dependency literally or drop it." >&2
  exit 1
fi
install -m755 packaging/deb/postinst packaging/deb/postrm "$root/DEBIAN/"

# Lets WebKitGTK's sandbox start on Ubuntu 24.04 (ADR-108). A conffile, as dpkg would not
# otherwise keep an administrator's changes.
install -Dm644 packaging/deb/apparmor "$root/etc/apparmor.d/cordial"
echo /etc/apparmor.d/cordial > "$root/DEBIAN/conffiles"

mkdir -p "$outdir"
out="$outdir/cordial_${debversion}_${debarch}.deb"
dpkg-deb --build --root-owner-group "$root" "$out"
packaging/symbols.sh "$out.symbols.txt.gz" "$root"/usr/bin/cordial-{shell,run,rosemary,session}

echo
dpkg-deb --info "$out"
echo "built: $out"

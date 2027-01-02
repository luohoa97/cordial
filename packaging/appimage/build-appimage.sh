#!/usr/bin/env bash
# Build a distro-agnostic AppImage for Cordial.
#
# linuxdeploy's ELF walk finds GTK4, libadwaita and WebKitGTK, but not WebKitGTK's helper
# processes, injected bundle, bwrap and xdg-dbus-proxy (reached by absolute paths compiled into
# libwebkitgtk-6.0.so), nor GSettings schemas (found by path). Those are bundled by hand below, and
# AppRun makes the compiled-in paths resolve with a mount namespace, since WebKitGTK offers no
# environment variable for the helpers.
#
# Built inside ubuntu:24.04 so bundled libraries stay at or below the glibc 2.39 floor (ADR-032).
#
# Usage:
#     packaging/appimage/build-appimage.sh [--outdir DIR]
#
# Needs: cargo, clang/clang++, cmake, pkg-config, the GTK4/libadwaita/WebKitGTK development headers,
# rsvg-convert (for the AppDir's PNG icon), patchelf (the host's, see NO_STRIP below), and network
# access to fetch linuxdeploy and appimagetool on first use.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
outdir="$repo/dist/appimage"
while [ $# -gt 0 ]; do
    case "$1" in
        --outdir) outdir=$2; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

cd "$repo"
eval "$(packaging/version.sh)"
echo "==> building cordial ${CORDIAL_DESCRIBE}"

need() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "error: $1 is not installed" >&2
        exit 1
    }
}
for tool in cargo clang rsvg-convert readelf glib-compile-schemas patchelf; do
    need "$tool"
done

# Where cargo actually puts the binaries. Do not spell `target/` below: an exported
# CARGO_TARGET_DIR moves them.
target_dir="${CARGO_TARGET_DIR:-$repo/target}"

tools_dir="${CORDIAL_APPIMAGE_TOOLS_DIR:-$target_dir/appimage-tools}"
mkdir -p "$tools_dir"

# The build container's architecture; nothing is cross-packaged. `uname -m` already gives the names
# (`x86_64`, `aarch64`) that linuxdeploy and appimagetool use for their release assets.
appimage_arch=$(uname -m)
case "$appimage_arch" in
    x86_64)
        linuxdeploy_sha256=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
        appimagetool_sha256=46fdd785094c7f6e545b61afcfb0f3d98d8eab243f644b4b17698c01d06083d1
        runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
        ;;
    aarch64)
        # Hashed by hand from the release assets named by the versions above. Bump with the x86_64
        # sums.
        linuxdeploy_sha256=620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff
        appimagetool_sha256=04f45ea45b5aa07bb2b071aed9dbf7a5185d3953b11b47358c1311f11ea94a96
        runtime_sha256=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
        ;;
    *)
        echo "error: no pinned linuxdeploy/appimagetool build for architecture '$appimage_arch'" >&2
        exit 1
        ;;
esac

fetch_pinned() {
    # A fixed release and a sha256 computed by hand, since neither project publishes checksums. Bump
    # the version and the sum together.
    local url=$1 sha256=$2 dest=$3
    if [ -f "$dest" ] && echo "${sha256}  ${dest}" | sha256sum --check --status; then
        return 0
    fi
    curl --fail --location --retry 3 --output "$dest" "$url"
    echo "${sha256}  ${dest}" | sha256sum --check --status || {
        echo "error: $dest does not match the pinned checksum" >&2
        exit 1
    }
    chmod +x "$dest"
}

fetch_pinned \
    "https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-${appimage_arch}.AppImage" \
    "$linuxdeploy_sha256" \
    "$tools_dir/linuxdeploy-${appimage_arch}.AppImage"
fetch_pinned \
    "https://github.com/AppImage/appimagetool/releases/download/1.9.0/appimagetool-${appimage_arch}.AppImage" \
    "$appimagetool_sha256" \
    "$tools_dir/appimagetool-${appimage_arch}.AppImage"
# The runtime is the code that starts every AppImage. Left alone, appimagetool downloads it from a
# `continuous` release with no checksum of ours, and a failed download fails the build.
fetch_pinned \
    "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-${appimage_arch}" \
    "$runtime_sha256" \
    "$tools_dir/runtime-${appimage_arch}"

# Ubuntu 24.04's bwrap is 0.9.0, which has no --overlay-src, so AppRun could not
# make its namespace on a host with no bwrap of its own (ADR-032).
bwrap_version=0.13.1
fetch_pinned \
    "https://github.com/containers/bubblewrap/releases/download/v${bwrap_version}/bubblewrap-${bwrap_version}.tar.xz" \
    0e85c8702248b8dd64144f594147553650cdd0e4c951690345faace79c217c4d \
    "$tools_dir/bubblewrap-${bwrap_version}.tar.xz"

# Both tools are AppImages, which need FUSE to mount. A container has none, so extract and run.
export APPIMAGE_EXTRACT_AND_RUN=1

# linuxdeploy's bundled strip (2.35) and patchelf (0.15) predate the `.relr.dyn` section newer
# distributions put in system libraries. strip then fails the build, and patchelf succeeds but moves
# .init without updating DT_INIT, so the AppImage segfaults in the loader before main with nothing
# printed. Hence NO_STRIP and the host's patchelf. NO_STRIP also leaves Cordial's binaries with full
# DWARF, so they are stripped above, before linuxdeploy runs.
export NO_STRIP=1
export PATCHELF="${PATCHELF:-$(command -v patchelf)}"

export CC=clang CXX=clang++
# `Cargo.toml` is the version and a packager may not override it. The build may run outside a git
# checkout, so the commit is passed in.
export CORDIAL_GIT_SHA

# Both crates' `webview` features: with only one, the linker drops webview::open and the build
# succeeds with no WebKitGTK. `cordial-runtime/vr` is Play in VR (ADR-053), and why the build needs
# Boost's headers.
bwrap_src="$tools_dir/bubblewrap-${bwrap_version}"
rm -rf "$bwrap_src"
tar -xf "$bwrap_src.tar.xz" -C "$tools_dir"
meson setup "$bwrap_src/build" "$bwrap_src" --buildtype=release \
    -Dselinux=disabled -Dman=disabled -Dtests=false \
    -Dbash_completion=disabled -Dzsh_completion=disabled
meson compile -C "$bwrap_src/build"
bwrap_bin="$bwrap_src/build/bwrap"
"$bwrap_bin" --help | grep -- --overlay-src >/dev/null || {
    echo "error: the bwrap just built has no --overlay-src, which AppRun needs" >&2
    exit 1
}

cargo build --release --locked \
    --features cordial-shell/webview,cordial-runtime/webview,cordial-runtime/vr

readelf -d "$target_dir/release/cordial-run" | grep -qi webkit || {
    echo "cordial-run linked no WebKitGTK; the webview features did not take" >&2
    exit 1
}

appdir="$target_dir/appimage/AppDir"
rm -rf "$appdir"
mkdir -p "$appdir"

install -Dm755 "$target_dir/release/cordial-shell" "$appdir/usr/bin/cordial-shell"
# **`cordial` is the command; `cordial-shell` is the file.** A symlink, so anything that already
# invokes `cordial-shell` keeps working. `cordial-run` gets no alias: it is not run by hand.
ln -sf cordial-shell "$appdir/usr/bin/cordial"
# First-party plugins, read-only beside the binary; without them Settings lists no built-in plugins.
for plugin in plugins/*/; do
    id=$(basename "$plugin")
    [ -f "$plugin/plugin.json" ] || continue
    install -Dm644 -t "$appdir/usr/share/cordial/plugins/$id" "$plugin"*
done

install -Dm755 "$target_dir/release/cordial-run"   "$appdir/usr/bin/cordial-run"
install -Dm755 "$target_dir/release/cordial-rosemary" "$appdir/usr/bin/cordial-rosemary"
install -Dm755 "$target_dir/release/cordial-session" "$appdir/usr/bin/cordial-session"

# **Strip our own binaries, which are almost entirely debug info** (`cordial-run` is 207 MB
# unstripped, 16 MB stripped). `[profile.release]` sets `debug = true` for debugging on a
# developer's machine. Done here with the host's strip, because linuxdeploy's own is turned off
# below.
strip --strip-debug "$appdir/usr/bin/cordial-shell" "$appdir/usr/bin/cordial-run" "$appdir/usr/bin/cordial-rosemary" "$appdir/usr/bin/cordial-session"

install -Dm644 packaging/io.github.luohoa97.Cordial.desktop \
    "$appdir/usr/share/applications/io.github.luohoa97.Cordial.desktop"
install -Dm644 packaging/io.github.luohoa97.Cordial.metainfo.xml \
    "$appdir/usr/share/metainfo/io.github.luohoa97.Cordial.metainfo.xml"
install -Dm644 packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg \
    "$appdir/usr/share/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg"
install -Dm644 packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg \
    "$appdir/usr/share/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.Frostbite.svg"

packaging/install-translations.sh "$appdir/usr"

licdir="$appdir/usr/share/licenses/cordial"
install -Dm644 LICENSE "$licdir/LICENSE"
install -Dm644 NOTICE "$licdir/NOTICE"
install -Dm644 THIRD-PARTY-NOTICES.md "$licdir/THIRD-PARTY-NOTICES.md"
install -Dm644 third_party/libbadcpu/LICENSE.upstream "$licdir/libbadcpu-MIT.txt"
install -Dm644 third_party/mcpelauncher-linker/LICENSE "$licdir/mcpelauncher-linker-MIT.txt"
install -Dm644 third_party/mcpelauncher-linker/core/NOTICE "$licdir/aosp-NOTICE.txt"
install -Dm644 third_party/libjnivm/LICENSE "$licdir/libjnivm-MIT.txt"
install -Dm644 third_party/mocktail-webview/LICENSE "$licdir/mocktail-webview-Apache-2.0.txt"
# dynarmic and its compiled-in externals, the VR mode's translator (x86-64).
install -Dm644 third_party/dynarmic/LICENSE.txt "$licdir/dynarmic-0BSD.txt"
install -Dm644 third_party/dynarmic/externals/fmt/LICENSE "$licdir/fmt-MIT.txt"
install -Dm644 third_party/dynarmic/externals/mcl/LICENSE "$licdir/mcl-MIT.txt"
install -Dm644 third_party/dynarmic/externals/robin-map/LICENSE "$licdir/robin-map-MIT.txt"
install -Dm644 third_party/dynarmic/externals/xbyak/COPYRIGHT "$licdir/xbyak-BSD-3-Clause.txt"
install -Dm644 third_party/dynarmic/externals/zydis/LICENSE "$licdir/zydis-MIT.txt"
install -Dm644 third_party/dynarmic/externals/zycore/LICENSE "$licdir/zycore-MIT.txt"
# bwrap and xdg-dbus-proxy are whole LGPL programs this AppImage redistributes, so their licences
# travel with them.
for pkg in bubblewrap:bwrap-LGPL.txt xdg-dbus-proxy:xdg-dbus-proxy-LGPL.txt; do
    src=/usr/share/licenses/${pkg%%:*}/COPYING
    [ -f "$src" ] && install -Dm644 "$src" "$licdir/${pkg##*:}" || true
done

install -Dm755 packaging/appimage/AppRun "$appdir/AppRun"

# appimagetool wants a desktop file and an icon at the AppDir root. A copy, not a symlink, because
# it refuses to package a symlink pointing outside the tree.
cp "$appdir/usr/share/applications/io.github.luohoa97.Cordial.desktop" \
    "$appdir/io.github.luohoa97.Cordial.desktop"
# AppImage integration tools and thumbnailers commonly assume a PNG at the root even where the
# desktop's Icon= resolves to an SVG.
rsvg-convert --width 256 --height 256 \
    packaging/icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg \
    -o "$appdir/io.github.luohoa97.Cordial.png"

echo "==> bundling shared libraries with linuxdeploy"
# No GTK plugin: linuxdeploy-plugin-gtk targets GTK3's layout and risks bundling GTK3 pieces beside
# GTK4. linuxdeploy's own ELF walk is toolkit-agnostic, and what it cannot see (schemas, WebKitGTK
# helpers) is handled by hand below.
# Asks whichever package manager is present, since the base has no rpm (ADR-032). On Ubuntu
# `libwebkitgtk-6.0-4` keeps the injected bundle nested inside the helpers' directory; the greps
# below separate them so the `find -maxdepth 1` calls do not install the bundle as a helper.
webkit_pkg_files() {
    if command -v rpm >/dev/null 2>&1 && rpm -q webkitgtk6.0 >/dev/null 2>&1; then
        rpm -ql webkitgtk6.0
    elif command -v dpkg-query >/dev/null 2>&1 && dpkg-query -L libwebkitgtk-6.0-4 >/dev/null 2>&1; then
        dpkg-query -L libwebkitgtk-6.0-4
    fi
}
# `[a-z0-9_]+-linux-gnu` is Debian's multiarch triplet, which names the build host's architecture.
webkit_libexec=$(webkit_pkg_files | grep -E '/(libexec|lib64|lib/[a-z0-9_]+-linux-gnu)/webkitgtk-6.0$' | head -1)
webkit_bundle=$(webkit_pkg_files | grep -m1 '/webkitgtk-6.0/injected-bundle$' || true)
deploy_args=(--executable "$appdir/usr/bin/cordial-shell" --executable "$appdir/usr/bin/cordial-run")
if [ -n "$webkit_libexec" ] && [ -d "$webkit_libexec" ]; then
    # Each helper is its own --executable so linuxdeploy bundles its DT_NEEDED libraries too.
    while IFS= read -r -d '' helper; do
        deploy_args+=(--executable "$helper")
    done < <(find "$webkit_libexec" -maxdepth 1 -type f -executable -print0)
else
    # Fail loudly rather than ship an AppImage whose web view has no process to run in.
    echo "error: could not find webkitgtk-6.0's libexec directory (WebKitWebProcess, WebKitNetworkProcess)" >&2
    echo "  the AppImage's web view would have no process to run in" >&2
    exit 1
fi

# The injected bundle: a .so the WebProcess dlopens, from a path baked into
# libwebkitgtk-6.0.so (inside the libexec directory on Debian).
# --library rather than --executable because it is dlopened, not exec'd, and
# linuxdeploy's walk still needs to see it or its own dependencies go
# unbundled.
if [ -n "$webkit_bundle" ] && [ -d "$webkit_bundle" ]; then
    while IFS= read -r -d '' so; do
        deploy_args+=(--library "$so")
    done < <(find "$webkit_bundle" -maxdepth 1 -name '*.so' -print0)
else
    echo "error: could not find webkitgtk-6.0's injected-bundle directory" >&2
    echo "  the AppImage's web processes would have no bundle to load" >&2
    exit 1
fi

# bwrap and xdg-dbus-proxy. WebKitGTK 6.0 cannot turn its sandbox off and execs both by absolute
# path, and a user's machine that never installed WebKitGTK may have neither. Passed as
# --executable so their own libraries (libcap, libselinux) are bundled.
# bwrap is the one built above, because AppRun runs it too.
proxy_bin=$(command -v xdg-dbus-proxy 2>/dev/null || true)
if [ -z "$proxy_bin" ]; then
    echo "error: xdg-dbus-proxy is not installed" >&2
    echo "  WebKitGTK execs it by absolute path for its own sandbox, and the" >&2
    echo "  AppImage would carry no copy to plant on a host that lacks one" >&2
    exit 1
fi
deploy_args+=(--executable "$bwrap_bin" --executable "$proxy_bin")

"$tools_dir/linuxdeploy-${appimage_arch}.AppImage" \
    --appdir "$appdir" \
    "${deploy_args[@]}" \
    --desktop-file "$appdir/io.github.luohoa97.Cordial.desktop" \
    --icon-file "$appdir/io.github.luohoa97.Cordial.png"

echo "==> laying out what WebKitGTK reaches by absolute path"
# linuxdeploy puts the helpers next to usr/bin, not where WebKitGTK looks. AppRun binds
# usr/libexec/webkitgtk-6.0 over the compiled-in path, so the injected bundle goes inside it: a
# mounted AppImage is read-only and bwrap cannot create a mount point for it there.
install -d "$appdir/usr/libexec/webkitgtk-6.0"
find "$webkit_libexec" -maxdepth 1 -type f -executable -exec \
    install -m755 {} "$appdir/usr/libexec/webkitgtk-6.0/" \;
install -d "$appdir/usr/libexec/webkitgtk-6.0/injected-bundle"
find "$webkit_bundle" -maxdepth 1 -name '*.so' -exec \
    install -m755 {} "$appdir/usr/libexec/webkitgtk-6.0/injected-bundle/" \;
# AppRun tests for these two paths by name and silently skips planting them if they are absent, so
# do not rely on linuxdeploy having put them in usr/bin.
for tool in "$bwrap_bin" "$proxy_bin"; do
    [ -x "$appdir/usr/bin/${tool##*/}" ] || install -m755 "$tool" "$appdir/usr/bin/"
done
# linuxdeploy copies licences for distribution packages only.
install -Dm644 "$bwrap_src/COPYING" "$appdir/usr/share/doc/bubblewrap/copyright"
# Some layouts keep WebKitGTK's sandbox profile beside libexec. Best-effort: losing it is a narrower
# loss than a missing helper.
webkit_share=$(webkit_pkg_files | grep -m1 '/share/webkitgtk-6.0$' || true)
if [ -n "$webkit_share" ] && [ -d "$webkit_share" ]; then
    install -d "$appdir/usr/share/webkitgtk-6.0"
    cp -a "$webkit_share/." "$appdir/usr/share/webkitgtk-6.0/"
fi

# glib-networking's TLS backend, without which every HTTPS load in the web view
# fails with "TLS support is not available". GIO dlopens it from a directory,
# so linuxdeploy never sees it; the closure pass below picks up what it needs.
# AppRun points GIO_EXTRA_MODULES here. It verifies against the build base's
# trust path, /etc/ssl/certs/ca-certificates.crt, on the user's machine too.
tls_module="$(pkg-config --variable=giomoduledir gio-2.0)/libgiognutls.so"
if [ ! -f "$tls_module" ]; then
    echo "error: $tls_module is missing; install glib-networking" >&2
    echo "  the AppImage's web view would have no HTTPS" >&2
    exit 1
fi
install -Dm755 "$tls_module" "$appdir/usr/lib/gio/modules/libgiognutls.so"
patchelf --set-rpath '$ORIGIN/../..' "$appdir/usr/lib/gio/modules/libgiognutls.so"
# What GIO starts a browser with where there is no portal to ask, by a path only the build base has.
install -Dm755 "$(pkg-config --variable=libdir gio-2.0)/glib-2.0/gio-launch-desktop" \
    "$appdir/usr/libexec/gio-launch-desktop"

echo "==> completing the dependency closure linuxdeploy's excludelist dropped"
# linuxdeploy skips libraries on its `excludelist`, assuming every host has them, and a minimal
# host without one (libharfbuzz) then cannot start the AppImage. So the closure is computed here:
# each bundled ELF's `DT_NEEDED` entries, copied from the container, repeated to a fixed point.
#
# Two families stay with the host. glibc's libraries, `ld-linux`, libstdc++ and libgcc_s must not
# be bundled: the binaries' `RUNPATH $ORIGIN/../lib` would load a foreign libc against the host's
# ld.so, which `PT_INTERP` fixes. The graphics stack must not be either, as that ties the image to
# the build container's GPU stack. libwayland-client belongs to it because Mesa's drivers link it,
# and an older copy leaves the game window blank (#153); the other libwayland-* stay bundled.
#
# The loader's soname differs by architecture, so it is read from a binary just built.
ld_linux=$(readelf -p .interp "$appdir/usr/bin/cordial-shell" 2>/dev/null \
    | grep -oE 'ld-linux[a-zA-Z0-9._-]*\.so\.[0-9]+' | head -1)
if [ -z "$ld_linux" ]; then
    echo "error: could not read the ELF interpreter out of cordial-shell's .interp section" >&2
    exit 1
fi
never_bundle_libs="libwayland-client.so.0 libEGL.so.1 libGLX.so.0 libGL.so.1 libOpenGL.so.0 libGLdispatch.so.0 libgbm.so.1 libdrm.so.2 libGLESv2.so.2 libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 librt.so.1 libresolv.so.2 libutil.so.1 libnsl.so.1 libanl.so.1 libcrypt.so.1 $ld_linux libstdc++.so.6 libgcc_s.so.1"
is_never_bundled() {
    local name="$1" g
    for g in $never_bundle_libs; do
        [ "$name" = "$g" ] && return 0
    done
    return 1
}

pass=0
added=1
while [ "$added" -gt 0 ]; do
    pass=$((pass + 1))
    added=0
    while IFS= read -r -d '' elf; do
        while IFS= read -r needed; do
            [ -z "$needed" ] && continue
            is_never_bundled "$needed" && continue
            [ -e "$appdir/usr/lib/$needed" ] && continue
            src=$(ldconfig -p 2>/dev/null | awk -v n="$needed" '$1 == n { print $NF; exit }')
            if [ -z "$src" ] || [ ! -e "$src" ]; then
                echo "error: $elf needs $needed, which is neither bundled nor on this build host" >&2
                echo "  linuxdeploy's excludelist dropped it, assuming a host has it -- this one" >&2
                echo "  does not, so the AppImage would fail the same way on a real one" >&2
                exit 1
            fi
            cp -L "$src" "$appdir/usr/lib/$needed"
            chmod 644 "$appdir/usr/lib/$needed"
            patchelf --set-rpath '$ORIGIN' "$appdir/usr/lib/$needed"
            echo "  completed closure: $needed (needed by ${elf#"$appdir"/}, dropped by linuxdeploy's excludelist)"
            added=$((added + 1))
        done < <(patchelf --print-needed "$elf" 2>/dev/null || true)
    done < <(find "$appdir/usr/bin" "$appdir/usr/lib" "$appdir/usr/libexec" \
        -type f \( -executable -o -name '*.so*' \) -print0 2>/dev/null)
    echo "  pass $pass: completed $added"
done
# The loop above only declines to add these; linuxdeploy could still have.
for lib in $never_bundle_libs; do
    if [ -e "$appdir/usr/lib/$lib" ]; then
        echo "error: $lib is in the AppDir and would shadow the host's own copy" >&2
        exit 1
    fi
done

echo "==> compiling GSettings schemas into the AppDir"
# GIO looks schemas up through GSETTINGS_SCHEMA_DIR (see AppRun), so linuxdeploy never sees them.
# Best-effort: GTK falls back to defaults without them.
schemas_src=/usr/share/glib-2.0/schemas
if [ -d "$schemas_src" ]; then
    install -d "$appdir/usr/share/glib-2.0/schemas"
    cp "$schemas_src"/*.xml "$appdir/usr/share/glib-2.0/schemas/" 2>/dev/null || true
    glib-compile-schemas "$appdir/usr/share/glib-2.0/schemas"
else
    echo "warning: $schemas_src not found; the AppImage ships no compiled GSettings schemas" >&2
fi

echo "==> checking every bundled ELF against the glibc floor"
# **Check the glibc floor over every ELF file in the AppDir, not just Cordial's two binaries.** A
# bundled library built against a newer glibc than the host's stops the AppImage before `main` with
# "version `GLIBC_2.43' not found", and the AppImage carries no libc to satisfy it. Here as well as
# in CI, because this script is also run by hand.
mapfile -t appdir_elves < <(
    find "$appdir" -type f \( -name '*.so' -o -name '*.so.*' -o -perm -u+x \) -print0 \
        | xargs -0 -r file --mime-type -- \
        | awk -F': ' '$2 ~ /application\/x-(sharedlib|executable|pie-executable)/ {print $1}'
)
if [ "${#appdir_elves[@]}" -eq 0 ]; then
    echo "check-glibc-floor: found no ELF files in $appdir, which cannot be right" >&2
    exit 2
fi
echo "    ${#appdir_elves[@]} ELF files to check"
if ! "$repo/packaging/check-glibc-floor.sh" "${appdir_elves[@]}"; then
    cat >&2 <<'FLOOREOF'

The AppImage was not written.

One or more bundled libraries need a newer glibc than the floor, which means
this image would fail to start on every host older than the container it was
built in -- the failure mode v0.13.2 shipped with. The libraries named above
came out of this build container, so the fix is not in Cordial's own code:
either build the image on a base whose glibc is at or below the floor, or
bundle the loader and libc alongside them and exec through it. Do not raise
CORDIAL_GLIBC_FLOOR to make this pass; that silently drops distributions.
FLOOREOF
    exit 1
fi

echo "==> appimagetool"
# A release is named by its version alone, so a script can work out the download
# URL from the tag. Any other build keeps the commit in its name.
name=$CORDIAL_DESCRIBE
[ -n "$CORDIAL_GIT_SHA" ] || name=$CORDIAL_VERSION
outfile="$outdir/Cordial-${name}-${appimage_arch}.AppImage"
mkdir -p "$outdir"
# Tells AppImage updaters where newer releases are. Tags only: any other build
# would offer to "update" itself to the latest release, which may be older.
update_args=()
if [[ ${GITHUB_REF:-} == refs/tags/v* ]]; then
    update_args=(-u "gh-releases-zsync|${GITHUB_REPOSITORY/\//|}|latest|Cordial-*-${appimage_arch}.AppImage.zsync")
fi
# 9% smaller than the default level and 128 KB blocks, for about 70 ms more on each
# program start. Not xz, which is smaller still: the runtime's own
# --appimage-extract cannot read it.
ARCH="$appimage_arch" "$tools_dir/appimagetool-${appimage_arch}.AppImage" \
    --comp zstd --mksquashfs-opt -Xcompression-level --mksquashfs-opt 22 \
    --mksquashfs-opt -b --mksquashfs-opt 1M \
    --runtime-file "$tools_dir/runtime-${appimage_arch}" "${update_args[@]}" "$appdir" "$outfile"
if [ "${#update_args[@]}" -gt 0 ]; then
    # appimagetool writes this to the current directory, not beside the image,
    # and only warns when zsyncmake is missing. This fails instead.
    mv "${outfile##*/}.zsync" "$outdir/"
fi

packaging/symbols.sh "$outfile.symbols.txt.gz" "$appdir"/usr/bin/cordial-{shell,run,rosemary,session}

chmod +x "$outfile"
ls -lh "$outfile"
echo "built: $outfile"
echo
echo "The web view needs a host that allows unprivileged user namespaces; see"
echo "ADR-032 for what has been measured."

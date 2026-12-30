#!/usr/bin/env bash
# Build Cordial as a Flatpak, the primary distribution target (spec §11). It is also the check that
# the runtime's dependencies are declared rather than merely present on the building machine.
#
# Usage:
#     packaging/build-flatpak.sh [--install]

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
manifest="$here/io.github.luohoa97.Cordial.yml"
builddir="$root/target/flatpak"
repo="$root/target/flatpak-repo"

need() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "error: $1 is not installed" >&2
        exit 1
    }
}
need flatpak
need flatpak-builder

# Installed here rather than letting flatpak-builder fail halfway, which keeps the error legible.
# Two versions: the GNOME runtime is numbered 50, the freedesktop SDK extensions by the base
# runtime, 25.08.
runtime_version=$(sed -n "s/^runtime-version: *'\\(.*\\)'/\\1/p" "$manifest")
ext_version=$(sed -n "s/^# sdk-extension-version: *'\\(.*\\)'/\\1/p" "$manifest")
if [[ -z "$runtime_version" || -z "$ext_version" ]]; then
    echo "error: could not read runtime-version / sdk-extension-version from $manifest" >&2
    exit 1
fi
required=(
    "org.gnome.Platform//${runtime_version}"
    "org.gnome.Sdk//${runtime_version}"
    "org.freedesktop.Sdk.Extension.rust-stable//${ext_version}"
    "org.freedesktop.Sdk.Extension.llvm20//${ext_version}"
)
missing=()
for ref in "${required[@]}"; do
    flatpak info "$ref" >/dev/null 2>&1 || missing+=("$ref")
done

if (( ${#missing[@]} )); then
    echo "installing ${#missing[@]} missing runtime(s): ${missing[*]}"
    flatpak install --user --noninteractive --or-update flathub "${missing[@]}"
fi

#
# The manifest pins third_party/mcpelauncher-linker, libjnivm and dynarmic as `git` sources and
# skips them out of the `dir` source, so a local edit to a submodule does not appear in the Flatpak
# (#3).

echo "building $(basename "$manifest") ..."
flatpak-builder \
    --force-clean \
    --user \
    --repo="$repo" \
    "$builddir" \
    "$manifest"

# Without this the repository has objects and no summary, and installing from it
# fails with "No remote refs found for '<path>'" — which reads like the path is
# wrong, and it is not. It also builds the appstream branch that lets a software
# centre list the app.
flatpak build-update-repo "$repo"

echo
echo "built into $repo"

# A single-file bundle, which is what you hand someone who wants to try it.
flatpak build-bundle "$repo" "$root/target/cordial.flatpak" io.github.luohoa97.Cordial
echo "bundle: $root/target/cordial.flatpak"

if [[ "${1:-}" == "--install" ]]; then
    flatpak install --user --noninteractive --or-update --reinstall "$repo" io.github.luohoa97.Cordial
    echo "installed. run with: flatpak run io.github.luohoa97.Cordial"
else
    echo "install with: packaging/build-flatpak.sh --install"
fi

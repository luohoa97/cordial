#!/usr/bin/env bash
# Build a signed APT repository from already-built .deb files (packaging/deb/build-deb.sh builds
# them). Cordial's own repository, not an upload to Debian; docs/design/apt-repository.md has the
# design and the key procedure.
#
# Usage:
#     packaging/apt/build-repo.sh [--outdir DIR] [--allow-unsigned] DEB [DEB...]
#
# Signing uses APT_GPG_KEY_ID, a secret key already in the calling GNUPGHOME; importing it is CI's
# job or a maintainer's. Without it the script refuses, because an unsigned repository looks
# finished but only installs with `[trusted=yes]`. --allow-unsigned overrides that, for testing the
# tree shape.
#
# Needs: ar, tar, gzip, sha256sum/md5sum, and gpg when signing. apt-ftparchive (apt-utils) is used
# when present, as in CI, with a hand-rolled fallback otherwise. Both branches scan the whole pool/,
# not just the .debs passed to this run.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)

# SUITE and COMPONENT are fixed: there is one of each. The architecture is read from each .deb.
SUITE=stable
COMPONENT=main

outdir="$repo/dist/apt-repo"
allow_unsigned=0
debs=()
while [ $# -gt 0 ]; do
    case "$1" in
        --outdir) outdir=$2; shift 2 ;;
        --allow-unsigned) allow_unsigned=1; shift ;;
        --) shift; break ;;
        -*) echo "unknown argument: $1" >&2; exit 2 ;;
        *) debs+=("$1"); shift ;;
    esac
done
debs+=("$@")

if [ "${#debs[@]}" -eq 0 ]; then
    echo "usage: $(basename "$0") [--outdir DIR] [--allow-unsigned] DEB [DEB...]" >&2
    exit 2
fi
for deb in "${debs[@]}"; do
    [ -f "$deb" ] || { echo "error: $deb does not exist" >&2; exit 2; }
done

# The refusal this script exists to make. A secret set to the empty string is not a key either.
if [ -z "${APT_GPG_KEY_ID:-}" ] && [ "$allow_unsigned" -ne 1 ]; then
    cat >&2 <<'EOF'
error: APT_GPG_KEY_ID is not set.

This script refuses to build an apt repository with no signature, because an
unsigned one still produces every file `apt` needs to install from it -- the
only difference is that a user has to write [trusted=yes] into their
sources.list to use it, and this script is not going to be the thing that
makes that look like the normal path.

Import a signing key into this GNUPGHOME first (see
docs/design/apt-repository.md for the full procedure -- it mirrors
docs/design/flatpak-remote-signing.md) and set APT_GPG_KEY_ID to its
fingerprint, or pass --allow-unsigned to build the tree anyway, for
checking the layout on a machine with no key. A tree built with
--allow-unsigned is for your own inspection; publishing it is the one thing
--allow-unsigned does not make acceptable.
EOF
    exit 1
fi
if [ "$allow_unsigned" -eq 1 ] && [ -n "${APT_GPG_KEY_ID:-}" ]; then
    echo "APT_GPG_KEY_ID is set; ignoring --allow-unsigned and signing anyway" >&2
    allow_unsigned=0
fi
if [ "$allow_unsigned" -eq 1 ]; then
    echo "::warning::--allow-unsigned: building an UNSIGNED apt repository. Do not publish this tree." >&2
fi

# Absolute from here on: the apt-ftparchive branch `cd`s into $outdir, after which a relative
# --outdir no longer points where it did and the Packages redirection fails.
mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)

distdir="$outdir/dists/$SUITE"
pooldir="$outdir/pool/$COMPONENT"
rm -rf "$distdir" # dists/ is regenerated wholesale each run; pool/ is not,
                   # so that re-running this against a superset of .debs
                   # (an old release's package alongside a new one, say)
                   # does not require every prior .deb to be passed again.
mkdir -p "$pooldir"

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT

# Prints a .deb's control stanza, from the control.tar member of the `ar` archive. Its compression
# varies with the dpkg that built it (gzip, xz, zstd), so the member name is read, not assumed.
read_control() {
    local deb="$1"
    local member
    member=$(ar t "$deb" | grep -m1 '^control\.tar')
    if [ -z "$member" ]; then
        echo "error: $deb has no control.tar member -- is it really a .deb?" >&2
        return 1
    fi
    local raw="$workdir/control.tar"
    case "$member" in
        *.tar.gz)  ar p "$deb" "$member" | gzip -dc  > "$raw" ;;
        *.tar.xz)  ar p "$deb" "$member" | xz -dc    > "$raw" ;;
        *.tar.zst) ar p "$deb" "$member" | zstd -dc  > "$raw" ;;
        *.tar)     ar p "$deb" "$member"              > "$raw" ;;
        *) echo "error: $deb control member '$member' has an unrecognised compression" >&2; return 1 ;;
    esac
    tar -xO -f "$raw" ./control 2>/dev/null || tar -xO -f "$raw" control
}

# Pull one field's value out of a control stanza already on stdin's first
# argument. Single-line fields only (Package, Version, Architecture) --
# Description is multi-line and is never looked up this way; it travels
# with the rest of the stanza verbatim instead.
control_field() {
    local name="$1" text="$2"
    awk -v f="$name:" 'index($0, f) == 1 { sub("^" f " *", ""); print; exit }' <<<"$text"
}

echo "==> reading control stanzas from ${#debs[@]} package(s)"
for deb in "${debs[@]}"; do
    control=$(read_control "$deb")
    pkg=$(control_field Package "$control")
    ver=$(control_field Version "$control")
    arch=$(control_field Architecture "$control")
    if [ -z "$pkg" ] || [ -z "$ver" ]; then
        echo "error: $deb: could not read Package/Version from its control stanza" >&2
        exit 1
    fi
    if [ -z "$arch" ]; then
        echo "error: $deb: could not read Architecture from its control stanza" >&2
        exit 1
    fi

    # Standard Debian pool layout, pool/<component>/<prefix>/<package>/<file>.deb: the prefix is the
    # first letter, or four characters for a lib package.
    case "$pkg" in
        lib?*) prefix="${pkg:0:4}" ;;
        *)     prefix="${pkg:0:1}" ;;
    esac
    pkgpooldir="$pooldir/$prefix/$pkg"
    mkdir -p "$pkgpooldir"
    poolfile="$pkgpooldir/$(basename "$deb")"
    install -m644 "$deb" "$poolfile"
    relpath="pool/$COMPONENT/$prefix/$pkg/$(basename "$deb")"

    echo "    $pkg $ver ($arch) -> $relpath"
done

have_apt_ftparchive=0
if command -v apt-ftparchive >/dev/null 2>&1; then
    have_apt_ftparchive=1
fi

# Packages must describe every .deb in pool/, not only this run's: pool/ persists while dists/ is
# rebuilt, so an older release's .deb would otherwise drop out of the index. apt-ftparchive walks
# pool/ itself; this gives the hand-rolled fallback the same walk.
echo "==> reading control stanzas from the pool"
packages_body=""
declare -A archs_seen=()
while IFS= read -r poolfile; do
    control=$(read_control "$poolfile")
    pkg=$(control_field Package "$control")
    ver=$(control_field Version "$control")
    arch=$(control_field Architecture "$control")
    if [ -z "$pkg" ] || [ -z "$ver" ]; then
        echo "error: $poolfile: could not read Package/Version from its control stanza" >&2
        exit 1
    fi
    if [ -z "$arch" ]; then
        echo "error: $poolfile: could not read Architecture from its control stanza" >&2
        exit 1
    fi
    archs_seen["$arch"]=1
    relpath=${poolfile#"$outdir/"}

    size=$(stat -c%s "$poolfile")
    md5=$(md5sum "$poolfile" | cut -d' ' -f1)
    sha256=$(sha256sum "$poolfile" | cut -d' ' -f1)

    # Strip trailing blank lines before appending the archive fields: one there would split the
    # stanza in two for a Packages parser.
    stanza=$(printf '%s\n' "$control" | sed -e '$ { /^$/d }')
    stanza="${stanza}
Filename: $relpath
Size: $size
MD5sum: $md5
SHA256: $sha256"
    packages_body="${packages_body}${stanza}

"
done < <(find "$pooldir" -type f -name '*.deb' | sort)

if [ "${#archs_seen[@]}" -eq 0 ]; then
    echo "error: no .deb found under $pooldir after copying the arguments in" >&2
    exit 1
fi
# Sorted so the arch list in Release is deterministic; associative-array key order is not.
mapfile -t archs < <(printf '%s\n' "${!archs_seen[@]}" | sort)
echo "==> architectures present in the pool: ${archs[*]}"

# One binary-$ARCH directory and Packages file per architecture, the standard multi-arch layout.
raw_packages="$workdir/all-packages"
if [ "$have_apt_ftparchive" -eq 1 ]; then
    echo "==> apt-ftparchive found; using it for Packages"
    ( cd "$outdir" && apt-ftparchive packages "pool/$COMPONENT" ) > "$raw_packages"
else
    echo "==> apt-ftparchive not found; writing Packages by hand (see this script's header)"
    printf '%s' "$packages_body" > "$raw_packages"
fi

for arch in "${archs[@]}"; do
    binarydir="$distdir/$COMPONENT/binary-$arch"
    mkdir -p "$binarydir"
    # RS="" reads Packages as blank-line-separated records. Matching "Architecture: $arch" as a
    # whole line keeps arm64 from also matching a name that contains it.
    awk -v want="$arch" 'BEGIN { RS=""; ORS="\n\n" }
        $0 ~ ("(^|\n)Architecture: " want "(\n|$)") { print }' \
        "$raw_packages" > "$binarydir/Packages"
    gzip -9 -kf "$binarydir/Packages"
done

echo "==> writing $distdir/Release"
release_date=$(date -u '+%a, %d %b %Y %H:%M:%S UTC')
{
    echo "Origin: Cordial"
    echo "Label: Cordial"
    echo "Suite: $SUITE"
    echo "Codename: $SUITE"
    echo "Components: $COMPONENT"
    echo "Architectures: ${archs[*]}"
    echo "Date: $release_date"
    echo "Description: Cordial's own APT repository -- see docs/design/apt-repository.md"
    # MD5Sum and SHA256 only, not SHA1: apt has treated SHA1 as untrusted
    # for repository metadata since 1.6 (2018) and the only thing MD5Sum is
    # still carried for here is the small number of very old apt versions
    # that look at nothing else. SHA256 is what every apt from the last
    # decade actually checks against.
    echo "MD5Sum:"
    for arch in "${archs[@]}"; do
        for f in "Packages" "Packages.gz"; do
            p="$distdir/$COMPONENT/binary-$arch/$f"
            printf ' %s %16d %s\n' "$(md5sum "$p" | cut -d' ' -f1)" "$(stat -c%s "$p")" "$COMPONENT/binary-$arch/$f"
        done
    done
    echo "SHA256:"
    for arch in "${archs[@]}"; do
        for f in "Packages" "Packages.gz"; do
            p="$distdir/$COMPONENT/binary-$arch/$f"
            printf ' %s %16d %s\n' "$(sha256sum "$p" | cut -d' ' -f1)" "$(stat -c%s "$p")" "$COMPONENT/binary-$arch/$f"
        done
    done
} > "$distdir/Release"

if [ "$allow_unsigned" -eq 1 ]; then
    echo "==> --allow-unsigned: not writing Release.gpg or InRelease"
else
    echo "==> signing with $APT_GPG_KEY_ID"
    # Detached signature for old apt (Release + Release.gpg) and an
    # inline-clearsigned InRelease for apt >= 1.1, which prefers InRelease
    # and only falls back to the Release/Release.gpg pair when it is
    # missing. Both are generated from the same $distdir/Release bytes so
    # they can never disagree with each other.
    gpg --batch --yes --local-user "$APT_GPG_KEY_ID" \
        --detach-sign --armor -o "$distdir/Release.gpg" "$distdir/Release"
    gpg --batch --yes --local-user "$APT_GPG_KEY_ID" \
        --clearsign -o "$distdir/InRelease" "$distdir/Release"

    # The public half, for a user's sources.list -- signing the repository
    # is pointless if there is nothing to check it against. `gpg --export`
    # with no --armor writes the binary OpenPGP form directly, which is what
    # apt's `signed-by=` wants; unlike the deprecated `apt-key add`, nothing
    # here touches a system-wide trusted.gpg.d. Named after the Debian
    # convention (debian-archive-keyring) rather than something generic like
    # pubkey.gpg, so it is recognisable for what it is if it ever ends up
    # somewhere out of context.
    gpg --batch --yes --export "$APT_GPG_KEY_ID" > "$outdir/cordial-archive-keyring.gpg"
fi

echo "==> built: $outdir"
find "$outdir" -type f | sort

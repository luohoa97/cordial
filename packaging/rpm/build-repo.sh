#!/usr/bin/env bash
# Build a signed dnf/yum repository from already-built .rpm files (packaging/rpm/build-rpm.sh builds
# them). Cordial's own repository, not a submission to Fedora; docs/design/rpm-repository.md has the
# design and the key procedure.
#
# Usage:
#     packaging/rpm/build-repo.sh [--outdir DIR] [--allow-unsigned] RPM [RPM...]
#
# Signing uses RPM_GPG_KEY_ID, a secret key already in the calling GNUPGHOME; importing it is the
# caller's job. Without it the script refuses, because a .repo file with `gpgcheck=0` still installs
# and asks the user for no admission, unlike apt's `[trusted=yes]`. --allow-unsigned is for
# inspecting the tree locally, never for publishing.
#
# Needs: createrepo_c (Debian/Ubuntu's createrepo-c) and gpg.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)

outdir="$repo/dist/rpm-repo"
allow_unsigned=0
rpms=()
while [ $# -gt 0 ]; do
    case "$1" in
        --outdir) outdir=$2; shift 2 ;;
        --allow-unsigned) allow_unsigned=1; shift ;;
        --) shift; break ;;
        -*) echo "unknown argument: $1" >&2; exit 2 ;;
        *) rpms+=("$1"); shift ;;
    esac
done
rpms+=("$@")

if [ "${#rpms[@]}" -eq 0 ]; then
    echo "usage: $(basename "$0") [--outdir DIR] [--allow-unsigned] RPM [RPM...]" >&2
    exit 2
fi
for rpm in "${rpms[@]}"; do
    [ -f "$rpm" ] || { echo "error: $rpm does not exist" >&2; exit 2; }
done

# The refusal this script exists to make. A secret set to the empty string is not a key either.
if [ -z "${RPM_GPG_KEY_ID:-}" ] && [ "$allow_unsigned" -ne 1 ]; then
    cat >&2 <<'EOF'
error: RPM_GPG_KEY_ID is not set.

This script refuses to build a dnf/yum repository with no signature. Unlike
apt, which needs a user to add `[trusted=yes]` to opt into an unsigned
repository, a dnf .repo file can carry `gpgcheck=0` baked in with nothing for
the person adding it to notice -- so an unsigned tree here is not a weaker
version of the real thing, it is a silent one, and this script is not going
to be the thing that produces it by default.

Import a signing key into this GNUPGHOME first (see
docs/design/rpm-repository.md for the full procedure -- it mirrors
docs/design/apt-repository.md's) and set RPM_GPG_KEY_ID to its fingerprint,
or pass --allow-unsigned to build the tree anyway, for checking the layout
on a machine with no key. A tree built with --allow-unsigned is for your own
inspection; publishing it is the one thing --allow-unsigned does not make
acceptable.
EOF
    exit 1
fi
if [ "$allow_unsigned" -eq 1 ] && [ -n "${RPM_GPG_KEY_ID:-}" ]; then
    echo "RPM_GPG_KEY_ID is set; ignoring --allow-unsigned and signing anyway" >&2
    allow_unsigned=0
fi
if [ "$allow_unsigned" -eq 1 ]; then
    echo "::warning::--allow-unsigned: building an UNSIGNED dnf repository. Do not publish this tree." >&2
fi

command -v createrepo_c >/dev/null 2>&1 || { echo "error: createrepo_c is not installed" >&2; exit 1; }

mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)

# One directory per Fedora release, for `baseurl=.../rpm/$releasever/$basearch`: a release with no
# build gets a 404 rather than another release's binary (docs/design/rpm-repository.md). The release
# is read from each filename's %dist tag, e.g. cordial-0.12.1-1.fc44.x86_64.rpm.
echo "==> sorting ${#rpms[@]} package(s) by Fedora release"
declare -A dirs_seen=()
for rpm in "${rpms[@]}"; do
    base=$(basename "$rpm")
    if [[ ! "$base" =~ \.fc([0-9]+)\. ]]; then
        echo "error: $base has no .fcNN. release tag in its filename -- refusing to guess which /rpm/<releasever>/ directory it belongs in" >&2
        exit 1
    fi
    releasever="${BASH_REMATCH[1]}"
    arch="${base%.rpm}"
    arch="${arch##*.}"

    destdir="$outdir/$releasever/$arch"
    mkdir -p "$destdir"
    install -m644 "$rpm" "$destdir/$base"
    dirs_seen["$destdir"]=1
    echo "    $base -> rpm/$releasever/$arch/"
done

echo "==> running createrepo_c over $(( ${#dirs_seen[@]} )) release/arch director$([ "${#dirs_seen[@]}" -eq 1 ] && echo y || echo ies)"
for d in "${!dirs_seen[@]}"; do
    # A plain (re)generation rather than --update: this run is handed every .rpm for a release.
    createrepo_c "$d"
done

if [ "$allow_unsigned" -eq 1 ]; then
    echo "==> --allow-unsigned: not signing any repomd.xml, and not exporting a public key"
else
    echo "==> signing with $RPM_GPG_KEY_ID"
    # One signature per release/arch repomd.xml, which carries the checksums down to every .rpm.
    # **The .rpm are never re-signed** (no `rpm --addsign`): it rewrites the package, which would no
    # longer be the file release.yml built and cosign signed. So gpgcheck stays 0 in
    # packaging/cordial.repo permanently.
    for d in "${!dirs_seen[@]}"; do
        gpg --batch --yes --local-user "$RPM_GPG_KEY_ID" \
            --detach-sign --armor -o "$d/repodata/repomd.xml.asc" "$d/repodata/repomd.xml"
    done

    # The public key, once for the whole tree. Armoured, the form `rpm --import` reads.
    gpg --batch --yes --armor --export "$RPM_GPG_KEY_ID" > "$outdir/RPM-GPG-KEY-cordial"
fi

echo "==> built: $outdir"
find "$outdir" -type f | sort

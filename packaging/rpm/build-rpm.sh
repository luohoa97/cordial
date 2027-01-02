#!/usr/bin/env bash
# Build a binary RPM for Cordial: the SRPM from make-srpm.sh, then rpmbuild against it.
#
# Usage:
#     packaging/rpm/build-rpm.sh [--outdir DIR] [--quick]
#
# --quick is for a package nobody will install: it skips the test suite (and nothing else in
# %check) and compresses at level 3 instead of 19. It is what a pull request builds.
#
# Needs what make-srpm.sh needs (git, cargo, rpmbuild, zstd) plus the spec's BuildRequires, which
# `dnf builddep` reads from the SRPM; without it, install those by hand first. release.yml runs this
# in Fedora containers.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
outdir=""
# Fedora's own level, 19, on every core instead of one: the debuginfo package
# alone took four minutes to compress.
args=(--define '_binary_payload w19T0.zstdio')
while [ $# -gt 0 ]; do
    case "$1" in
        --outdir) outdir=$2; shift 2 ;;
        --quick) args=(--without tests --define '_binary_payload w3.zstdio'); shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

need() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "error: $1 is not installed" >&2
        exit 1
    }
}
need rpmbuild

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
srcdir="$work/srpm"

echo "==> building the SRPM"
"$here/make-srpm.sh" --outdir "$srcdir"
srpm=$(find "$srcdir" -maxdepth 1 -name '*.src.rpm' -print -quit)
[ -n "$srpm" ] || { echo "error: make-srpm.sh produced no .src.rpm" >&2; exit 1; }
echo "    $srpm"

if command -v dnf >/dev/null 2>&1; then
    echo "==> installing the spec's own BuildRequires (dnf builddep)"
    # Root is assumed here, which holds inside the Fedora container this
    # normally runs in. Run this step by hand first, as root, if you are
    # calling this script on a host machine instead.
    dnf builddep -y "$srpm"
else
    echo "warning: dnf not found; assuming packaging/rpm/cordial.spec's" >&2
    echo "  BuildRequires are already satisfied on this system" >&2
fi

rpmdir=${outdir:-$repo/dist/rpm}
mkdir -p "$rpmdir"

echo "==> rpmbuild --rebuild"
# --rebuild runs %prep, %build, %install and %check straight from the SRPM's
# own embedded spec and sources -- no network needed at this stage, because
# make-srpm.sh already vendored the crate graph into Source1. %check is the
# same cargo test run the spec documents, with the same three skips, for the
# same reason: two of them talk to whatever org.freedesktop.secrets is on the
# session bus, and a plain container build has none to talk to.
rpmbuild --rebuild "$srpm" --define "_rpmdir $rpmdir" "${args[@]}"

# The installed programs are stripped, so the names come from the debuginfo
# package, which is not published.
for rpm in "$rpmdir"/*/cordial-[0-9]*.rpm; do
    mkdir "$work/debuginfo"
    rpm2cpio "${rpm/\/cordial-//cordial-debuginfo-}" | (cd "$work/debuginfo" && cpio -idm --quiet)
    "$here/../symbols.sh" "$rpm.symbols.txt.gz" "$work/debuginfo"/usr/lib/debug/usr/bin/cordial-*.debug
    rm -rf "$work/debuginfo"
done

echo
find "$rpmdir" -name '*.rpm' -exec rpm -qip {} \;
echo "built into $rpmdir"

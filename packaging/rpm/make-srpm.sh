#!/usr/bin/env bash
# Build a source RPM for Cordial from a git checkout.
#
# Two tarballs, because a Copr build may run with networking off:
#
#   <archive>.tar.zst         HEAD, submodules included (`git archive` per repository)
#   <archive>-vendor.tar.zst  `cargo vendor`, the crates Cargo.lock already pins
#
# Run it from anywhere; it locates the repository from its own path.
#
#     packaging/rpm/make-srpm.sh              # SRPM into ~/rpmbuild/SRPMS
#     packaging/rpm/make-srpm.sh --outdir /tmp/out
#
# Needs `git`, `cargo`, `rpmbuild` and `zstd`. On an atomic host, run this inside a toolbox.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
outdir=""
while [ $# -gt 0 ]; do
    case "$1" in
        --outdir) outdir=$2; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

cd "$repo"

# The package version comes from `git describe --tags`, so that two builds between tags still order
# (see packaging/version.sh).
describe=$(git describe --tags --long --abbrev=7)   # v0.6.0-108-g9d9c980
case "$describe" in
    v*) ;;
    *) echo "expected a v-prefixed tag, got '$describe'" >&2; exit 1 ;;
esac
version=${describe#v}; version=${version%%-*}       # 0.6.0
rest=${describe#v${version}-}                       # 108-g9d9c980
commits=${rest%%-*}                                 # 108
shorthash=${rest#*-g}                               # 9d9c980
commit=$(git rev-parse HEAD)
date=$(git show -s --format=%cd --date=format:%Y%m%d HEAD)

if [ -n "$(git status --porcelain)" ]; then
    # Not fatal, because the tarball is built from HEAD and is therefore
    # unaffected -- see the staging step, and read the warning there before
    # changing it back.
    echo "note: the working tree is dirty; the tarball is built from HEAD ($describe) and ignores it" >&2
fi

if [ "$commits" = "0" ]; then
    snapinfo=""
    release='1%{?dist}'
    archive="cordial-${version}"
else
    snapinfo="${commits}.${date}git${shorthash}"
    release="1.${snapinfo}%{?dist}"
    archive="cordial-${version}-${snapinfo}"
fi

# /var/tmp rather than /tmp, which may be a small tmpfs: the vendored crates and two tarballs come
# to a few hundred megabytes. Override with TMPDIR.
work=$(mktemp -d -p "${TMPDIR:-/var/tmp}")
trap 'rm -rf "$work"' EXIT
stage="$work/cordial-${version}"

echo "==> staging HEAD (submodules included)"
# **`git archive HEAD`, never the working tree**: a source tarball must be a function of a commit,
# or an edit in progress gets packaged and %check fails as if the package were broken.
#
# One `git archive` per repository, because it does not descend into submodules, and without
# third_party/mcpelauncher-linker the *-sys build script panics with "is not checked out". `git
# submodule status --recursive` prints paths relative to the top, so the loop is flat. An
# uninitialised submodule (status `-`) is skipped: `git archive` in its empty directory would
# archive the superproject.
git archive --format=tar --prefix="cordial-${version}/" HEAD | tar -xf - -C "$work"
while read -r path; do
    [ -n "$path" ] || continue
    ( cd "$path" && git archive --format=tar --prefix="cordial-${version}/${path}/" HEAD ) \
        | tar -xf - -C "$work"
done < <(git submodule status --recursive | awk '$1 !~ /^-/ {print $2}')

echo "==> vendoring crates"
( cd "$stage" && cargo vendor --locked "$work/vendor" >/dev/null )

echo "==> writing tarballs"
srcdir=${outdir:-$(rpm --eval %{_sourcedir})}
mkdir -p "$srcdir"
tar --zstd -cf "$srcdir/${archive}.tar.zst" -C "$work" "cordial-${version}"
tar --zstd -cf "$srcdir/${archive}-vendor.tar.zst" -C "$work" vendor

echo "==> writing the spec"
spec="$work/cordial.spec"
# On an exact tag `snapinfo` is empty, and an empty `%global snapinfo` is a parse error in rpm
# ("Macro %snapinfo has empty body"). `archivename` drops the trailing component too.
if [ -z "$snapinfo" ]; then
    snap_edit=(-e "/^%global snapinfo /d"
               -e "s|^%global archivename .*|%global archivename %{name}-%{version}|")
else
    snap_edit=(-e "s|^%global snapinfo .*|%global snapinfo ${snapinfo}|")
fi
sed "${snap_edit[@]}" \
    -e "s|^%global commit   .*|%global commit   ${commit}|" \
    -e "s|^%global describe .*|%global describe ${describe#v}|" \
    -e "s|^Version: *.*|Version:        ${version}|" \
    -e "s|^Release: *.*|Release:        ${release}|" \
    "$here/cordial.spec" > "$spec"

echo "==> rpmbuild -bs"
# **rpm expands macros inside comments**, so an unescaped %macro in one lands in the generated
# script and fails with "fg: no job control". Checked here because CI finds it only after a full
# build.
if grep -n '^#' "$spec" | grep -E '[^%]%[a-zA-Z_]+' >&2; then
  echo "error: unescaped rpm macro in a spec comment (see above)." >&2
  echo "       rpm expands macros in comments; double the percent: %%macro." >&2
  exit 1
fi

rpmbuild -bs "$spec" \
    --define "_sourcedir $srcdir" \
    ${outdir:+--define "_srcrpmdir $outdir"}

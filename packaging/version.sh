#!/usr/bin/env bash
# Derive a *package* version from `git describe` and print it as shell assignments, for
# `eval "$(packaging/version.sh)"`. Printed rather than sourced, so a failure is loud and the
# caller's shell options are left alone.
#
# The window title's version is `Cargo.toml`'s, not this. A package version must also order two
# builds between the same tags, since dpkg, rpm and pacman compare versions to decide what is an
# upgrade, hence the distance from the tag. The title takes only `CORDIAL_GIT_SHA` from here.
#
# packaging/rpm/make-srpm.sh has its own copy of this derivation; change both together.
#
# Sets:
#   CORDIAL_DESCRIBE   `git describe --tags --long` without the leading v, e.g. 0.7.0-37-gcbd53e5;
#                      names a non-release AppImage
#   CORDIAL_VERSION    the tag alone, e.g. 0.7.0
#   CORDIAL_COMMITS    commits since that tag; 0 at an exact tag
#   CORDIAL_SHORTHASH  the abbreviated commit, e.g. cbd53e5
#   CORDIAL_GIT_SHA    the same, and empty at a clean exact tag: a release shows no commit, and the
#                      launcher calls a build with one Nightly. An edited tree adds -dirty, as
#                      build.rs does
set -euo pipefail

describe=$(git describe --tags --long --abbrev=7)
case "$describe" in
    v*) ;;
    *)
        echo "expected a v-prefixed tag reachable from HEAD, got '$describe' -- fetch tags (git fetch --tags) or check out a release" >&2
        exit 1
        ;;
esac

version=${describe#v}; version=${version%%-*}
rest=${describe#v${version}-}
commits=${rest%%-*}
shorthash=${rest#*-g}

printf 'CORDIAL_DESCRIBE=%s\n' "${describe#v}"
printf 'CORDIAL_VERSION=%s\n' "$version"
printf 'CORDIAL_COMMITS=%s\n' "$commits"
printf 'CORDIAL_SHORTHASH=%s\n' "$shorthash"
sha=$shorthash
if [ -n "$(git status --porcelain --untracked-files=no --ignore-submodules=dirty)" ]; then
    sha=$sha-dirty
elif [ "$commits" = 0 ]; then
    sha=
fi
printf 'CORDIAL_GIT_SHA=%s\n' "$sha"

#!/usr/bin/env bash
# push.sh against three repositories in a temporary directory. No network, no key.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export AUR_READ=$work/aur AUR_WRITE=$work/aur
export GIT_CONFIG_GLOBAL=/dev/null GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t

mkdir "$work/ours"
cp -r "$here/push.sh" "$here/cordial" "$here/cordial-bin" "$here/cordial-git" "$work/ours/"
# A release commit leaves SKIP here, and this has to pass on one.
sed -i "s/^sha256sums=('SKIP'/sha256sums=('0'/" "$work/ours/"cordial{,-bin}/PKGBUILD

# The AUR as it is when it matches this directory, with the LICENSE only it has.
for package in cordial cordial-bin cordial-git; do
    git init -q -b master "$work/seed/$package"
    cp "$work/ours/$package/"{PKGBUILD,.SRCINFO,"$package.install"} "$work/seed/$package/"
    echo 0BSD >"$work/seed/$package/LICENSE"
    git -C "$work/seed/$package" add -A
    git -C "$work/seed/$package" commit -qm seed
    git clone -q --bare "$work/seed/$package" "$work/aur/$package.git"
done

run() { status=0; out=$("$work/ours/push.sh" "$@" 2>&1) || status=$?; }
expect() { # $1: exit status. $2: a line the output has to have.
    if [ "$status" != "$1" ] || ! grep -q "$2" <<<"$out"; then
        printf 'FAILED at line %s: wanted exit %s and "%s", got exit %s:\n%s\n' "${BASH_LINENO[0]}" "$1" "$2" "$status" "$out"
        exit 1
    fi
}
commits() { git -C "$work/aur/$1.git" rev-list --count master; }
set_version() { # $1: package. $2: pkgver, in both files.
    sed -i "s/^pkgver=.*/pkgver=$2/" "$work/ours/$1/PKGBUILD"
    sed -i "s/^\tpkgver = .*/\tpkgver = $2/" "$work/ours/$1/.SRCINFO"
}

run --push; expect 0 '^cordial-git: up to date'

set_version cordial-bin 999.0.0
run; expect 0 'cordial-bin: .* on the AUR, 999.0.0-1 here'
[ "$(commits cordial-bin)" = 1 ] || { echo "FAILED: it pushed without --push"; exit 1; }

run --push; expect 0 '^cordial-bin: pushed'
[ "$(commits cordial-bin)" = 2 ] || { echo "FAILED: nothing was pushed"; exit 1; }
git -C "$work/aur/cordial-bin.git" cat-file -e master:LICENSE
run --push; expect 0 '^cordial-bin: up to date at 999.0.0-1'

set_version cordial-bin 998.0.0
run --push; expect 1 '^cordial-bin: REFUSED, the AUR has 999.0.0-1'

set_version cordial 999.0.0
sed -i "s/^sha256sums=('[^']*'/sha256sums=('SKIP'/" "$work/ours/cordial/PKGBUILD"
run --push; expect 1 '^cordial: waiting, 999.0.0-1 has no checksum'
[ "$(commits cordial)" = 1 ] || { echo "FAILED: it pushed a recipe with no checksum"; exit 1; }

sed -i 's/^pkgver=.*/pkgver=1000.0.0/' "$work/ours/cordial-git/PKGBUILD"
run --push; expect 1 '^cordial-git: REFUSED, .SRCINFO says'
echo "push.sh: ok"

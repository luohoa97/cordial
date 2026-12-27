#!/usr/bin/env bash
# Bring the AUR up to date with the recipes in this directory.
#
#     packaging/aur/push.sh           # say what would change, push nothing
#     packaging/aur/push.sh --push    # and push it, with whatever key ssh finds
#
# aur-push.yml runs this on main; PUBLISHING.md says what key it uses. Run by
# hand it does the same, so there is one way to publish and not two.
#
# AUR_READ and AUR_WRITE are the two ends, for push-test.sh.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
read_from=${AUR_READ:-https://aur.archlinux.org}
write_to=${AUR_WRITE:-ssh://aur@aur.archlinux.org}
push=
case "${1:-}" in
    --push) push=1 ;;
    '') ;;
    *) echo "usage: $0 [--push]" >&2; exit 2 ;;
esac

# pkgver-pkgrel, from a .SRCINFO.
version() { sed -nE 's/^\tpkg(ver|rel) = //p' "$1" | paste -sd-; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failed=0
for package in cordial cordial-bin cordial-git; do
    ours=$here/$package theirs=$work/$package
    git clone -q "$read_from/$package.git" "$theirs"
    new=$(version "$ours/.SRCINFO") old=$(version "$theirs/.SRCINFO")

    # The release commit carries SKIP until its checksum is known. cordial-git
    # follows main and keeps it.
    if [ "$package" != cordial-git ] && grep -q "^sha256sums=('SKIP'" "$ours/PKGBUILD"; then
        echo "$package: waiting, $new has no checksum yet"
        continue
    fi
    # The AUR shows .SRCINFO and builds PKGBUILD, and does not compare them.
    if [ "$new" != "$(sed -nE 's/^pkg(ver|rel)=//p' "$ours/PKGBUILD" | paste -sd-)" ]; then
        echo "$package: REFUSED, .SRCINFO says $new and PKGBUILD does not" >&2
        failed=1
        continue
    fi
    # Somebody pushed a newer one by hand; undoing that would be a downgrade.
    if [ "$new" != "$old" ] && [ "$(printf '%s\n' "$new" "$old" | sort -V | tail -1)" = "$old" ]; then
        echo "$package: REFUSED, the AUR has $old, which is newer than $new" >&2
        failed=1
        continue
    fi

    # Only what is kept here. The AUR's LICENSE is not, and stays.
    cp "$ours/PKGBUILD" "$ours/.SRCINFO" "$ours/$package.install" "$theirs/"
    git -C "$theirs" add -A
    if git -C "$theirs" diff --cached --quiet; then
        echo "$package: up to date at $new"
        continue
    fi
    echo "$package: $old on the AUR, $new here"
    git -C "$theirs" --no-pager diff --cached --stat
    if [ -n "$push" ]; then
        git -C "$theirs" commit -qm "Update to $new"
        git -C "$theirs" push -q "$write_to/$package.git" HEAD:master
        echo "$package: pushed"
    fi
done
exit "$failed"

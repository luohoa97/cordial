# Publishing to the AUR

This directory is the source for three AUR packages. The AUR copies are meant
to mirror it: change a file here first, then copy it over.

| Package | What it builds |
|---|---|
| `cordial` | The tagged release. `release.yml` runs `makepkg` on this same file for every tag and attaches the package to the GitHub release. |
| `cordial-git` | The tip of `main`. |
| `cordial-bin` | Nothing: it repackages the `.pkg.tar.zst` attached to the GitHub release. |

`cordial-git` and `cordial-bin` provide `cordial` and conflict with it, so only
one of the three can be installed.

`taxin-404` maintains the AUR packages and `LimesKey` co-maintains them. On
2026-12-18 they were still at 0.34.2. No workflow pushes to the AUR: one of the
two does it by hand, with their own SSH key.

## At each release

`cordial` goes in the release commit, because its `source=` pins
`#tag=v$pkgver`:

```bash
cd packaging/aur/cordial
sed -i 's/^pkgver=.*/pkgver=0.36.0/; s/^pkgrel=.*/pkgrel=1/' PKGBUILD
makepkg --printsrcinfo > .SRCINFO
```

`cordial-bin` goes in its own commit once the release page has the package,
because its checksum does not exist before that:

```bash
cd packaging/aur/cordial-bin
sed -i 's/^pkgver=.*/pkgver=0.36.0/; s/^pkgrel=.*/pkgrel=1/' PKGBUILD
updpkgsums                          # from pacman-contrib
makepkg --printsrcinfo > .SRCINFO
```

Releases up to 0.35.3 have `.r0.g<commit>` in that file's name. Delete it from
the URL at the first bump past 0.35.3.

`cordial-git` needs no bump for a release. `pkgver()` works the version out
when it is built. Touch it only when the recipe changes.

If the recipe changes and the version does not, raise `pkgrel`.

`publish-arch-packaging.yml` refuses a tag when `cordial`'s `pkgver` disagrees
with it, or when any `.SRCINFO` does not match its `PKGBUILD`. The AUR reads
metadata from `.SRCINFO` and builds from `PKGBUILD`, so a mismatch breaks
without an error. Without Arch, run the `makepkg` line in an
`archlinux:base-devel` container as a normal user.

## Check it, on Arch

```bash
makepkg --printsrcinfo | diff -u .SRCINFO -   # must print nothing
extra-x86_64-build                            # clean chroot, from devtools
namcap PKGBUILD *.pkg.tar.zst
```

Use the clean chroot rather than `makepkg -si` on your own system, which has
packages installed that the `PKGBUILD` may have forgotten to name. A missing
audio header does not fail the build: it leaves that backend out.

## Push it

The AUR wants the package files at the root of a repository, so this is a
separate checkout:

```bash
git clone ssh://aur@aur.archlinux.org/cordial.git
cp packaging/aur/cordial/{PKGBUILD,.SRCINFO,cordial.install} cordial/
cd cordial
git add PKGBUILD .SRCINFO cordial.install
git commit -m "Update to 0.36.0" && git push
```

The same goes for `cordial-git` and `cordial-bin`, with their own `.install`
names.

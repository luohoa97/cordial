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
2026-12-18 all three were updated to match this directory at 0.35.3. No workflow
pushes to the AUR: one of the two does it by hand, with their own SSH key.

## At each release

`cordial` goes in the release commit, because its `source=` pins
`#tag=v$pkgver`:

```bash
cd packaging/aur/cordial
sed -i "s/^pkgver=.*/pkgver=0.36.0/; s/^pkgrel=.*/pkgrel=1/; s/^sha256sums=('[^']*'/sha256sums=('SKIP'/" PKGBUILD
makepkg --printsrcinfo > .SRCINFO
```

`aur-checksums.yml` opens a pull request that does the second commit for you
after "Native packages" succeeds on a tag. It first did so for v0.36.2 (#312).
The commands below are what it does, for when it fails.

The `SKIP` is temporary: the checksum covers the tagged commit, and this file
is in it. Once the release page has the Arch package, a second commit fills in
both checksums, and **only that one goes to the AUR**:

```bash
cd packaging/aur/cordial-bin
sed -i 's/^pkgver=.*/pkgver=0.36.0/; s/^pkgrel=.*/pkgrel=1/' PKGBUILD
for p in cordial cordial-bin; do
  (cd ../$p && updpkgsums && makepkg --printsrcinfo > .SRCINFO)   # pacman-contrib
done
```

`makepkg` then refuses a tag that was moved, which happened to `v0.14.0` and
`v0.34.2`. Never move a tag or replace a release file after this commit: every
install fails until the checksum is updated. Release a new version instead.

`cordial-git` needs no bump for a release. `pkgver()` works the version out
when it is built. Touch it only when the recipe changes.

It leaves out `check()` and debug info, and fetches its submodules in
`prepare()`, so that it installs faster. Do not copy the first two to `cordial`:
CI builds the release package from that recipe, and its debug package holds the
only symbols for the binaries `cordial-bin` ships.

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
cd cordial                          # leave its LICENSE alone
grep "^sha256sums=('SKIP'" PKGBUILD # must print nothing
git add PKGBUILD .SRCINFO cordial.install
git commit -m "Update to 0.36.0" && git push
```

The same goes for `cordial-git` and `cordial-bin`, with their own `.install`
names. Skip the `grep` for `cordial-git`: it follows `main`, so `SKIP` is right
there.

The AUR asks for a `LICENSE` in each repository, covering the packaging files
and not Cordial. It is 0BSD and is not kept here. All three have had one since
2026-12-18.

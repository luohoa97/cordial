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
2026-12-18 all three were updated to match this directory at 0.35.3.

`aur-push.yml` pushes a changed recipe once it is on `main`. **Until it has a key
it only previews**, and one of the two pushes by hand: see [Push it](#push-it).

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

```bash
packaging/aur/push.sh          # what would change; needs no key
packaging/aur/push.sh --push   # push it, with your own AUR key
```

It copies each package's `PKGBUILD`, `.SRCINFO` and `.install` file and leaves the
AUR's `LICENSE` alone. It waits while a checksum is still `SKIP`, and refuses a
version older than the AUR's or a `.SRCINFO` whose version differs from its
`PKGBUILD`. `push-test.sh` tests all of that without a network.

## Let CI push it

`aur-push.yml` runs the same script. To give it a key that belongs to no person:

1. Register an AUR account used for nothing else, with a new key:
   `ssh-keygen -t ed25519 -N '' -C cordial-aur -f cordial-aur`. Its public half
   goes in the account's settings.
2. The maintainer adds that account as a co-maintainer of all three packages.
3. A repository admin creates the environment `aur` (Settings → Environments),
   limits it to the `main` branch, and adds the private half there as the secret
   `AUR_SSH_KEY`. A required reviewer there makes every push wait for a click.
4. Delete the private half from the computer that made it. If it ever leaks,
   remove the public half from the account and start again.
5. Run "AUR push" by hand once: it should say all three are up to date.

Use an environment secret and not a repository secret: any workflow can read the
second, from any branch of this repository.

That the push itself works from CI is `INFERRED` until step 5 has been done and
a release has gone through it.

The AUR asks for a `LICENSE` in each repository, covering the packaging files
and not Cordial. It is 0BSD and is not kept here. All three have had one since
2026-12-18.

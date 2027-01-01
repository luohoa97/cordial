# Handover

For whoever maintains Cordial: how releases reach people, the keys and secrets,
and two decisions about distribution. Start with [AGENTS.md](../AGENTS.md); what
is open is in [NEXT.md](NEXT.md), and how the tree is laid out is in
[architecture.md](architecture.md).

## Releases, and how they reach people

[releases/README.md](releases/README.md) is the procedure.

| Route | What | Follows |
|---|---|---|
| Flatpak remote (`cordial`, on GitHub Pages) | Signed, x86_64 and aarch64, branches `stable` (the default) and `master` | `stable` is the newest tagged commit; `master` moves on every push to `main` that is not only documentation |
| apt, dnf (Fedora 44 and 45), pacman repositories | Signed, on the same Pages site under `/apt/`, `/rpm/` and `/arch/` | Tags only |
| GitHub release assets | AppImage (with a `.zsync`), `.deb`, `.rpm`, `.pkg.tar.zst` and the Flatpak bundle, with one `SHA256SUMS` and its keyless Sigstore `.cosign.bundle` | Tags only |
| Container image (`ghcr.io/luohoa97/cordial`) | [container.md](container.md) | Tags only |
| AUR | `cordial`, `cordial-bin`, `cordial-git`: [PUBLISHING.md](../packaging/aur/PUBLISHING.md) | Whatever was last pushed, by hand until `aur-push.yml` has a key |

`stable` is published by the run for `main`, not the tag run, so push `main` and
the tag together. Why the Flatpak remote works this way, and what a dropped run
costs: [ADR-104](adr/ADR-104-how-the-flatpak-remote-is-published.md).

### The signing keys

Four separate GPG keys sign the four repositories, so one leaked secret does not
compromise all of them. Each private half is a repository secret
(`FLATPAK_GPG_PRIVATE_KEY`, `APT_GPG_PRIVATE_KEY`, `RPM_GPG_PRIVATE_KEY`,
`ARCH_GPG_PRIVATE_KEY`, each with a `*_GPG_KEY_ID` beside it). Read from the
published keys on 2026-09-30, all four were created on 2026-08-30 and **all four
expire on 2028-08-29**:

| Key | Fingerprint |
|---|---|
| Flatpak | 8364 5E9B 8F6C 4B29 227D 4629 4310 E617 967A BDD8 |
| apt | E6BE 3043 5BD6 3471 FD1A B331 DC05 1D16 7161 8AA6 |
| rpm | E5FA CC1B D170 8EC9 4FFF 5817 FDD1 0A8B 6D7F 10B9 |
| pacman | C82B BD7D 8274 4F80 4A68 DA8B 3A69 D324 1BA6 288F |

**GitHub secrets are write-only.** They can be replaced and never read back, so
if the private halves exist only as secrets, nobody can recover them, and a new
maintainer cannot rotate anything gracefully. Where the offline copies are is
not recorded anywhere in this repository, and this page does not guess: **ask
the maintainer**, and write the answer here. What happens to users when a key
expires is `INFERRED` (signature checks start failing until they fetch a new
key); nobody has run it. Generating and rotating them:
[Flatpak](design/flatpak-remote-signing.md), [apt](design/apt-repository.md),
[rpm](design/rpm-repository.md), [pacman](design/pacman-repository.md).

### Secrets and repository settings

Anyone with write access can read every Actions secret, the Cloudflare deploy
token and the Discord webhook included, by editing a workflow. Keep write access
to people you trust.

`publish-arch-packaging.yml` passes without updating anything while
`PACKAGING_REPO_TOKEN` is not set, and on 2026-12-29 it was not. Until then
`luohoa97/cordial-pkgbuild` keeps the release it last held.

GitHub Actions are pinned to commit SHAs and nothing updates them: Dependabot is
not configured.

### The Rosemary fork

Cordial downloads Rosemary from `luohoa97/rosemary`, branch `cordial`, a patch
series on `microlift/rosemary`. `cordial-release.yml` there builds the AppImages.
`cordial-upstream-sync.yml` rebases it weekly, opening a pull request when the
rebase is clean and an issue naming the patch when it is not. Both repositories
are in the original author's account, and the download is only as trustworthy as
who can publish releases there
([Sigstore review](analysis/rosemary-sigstore-review.md)).

## The application ID

It is `io.github.luohoa97.Cordial`. It was `org.cordial.Cordial` until
2026-08-05, a claim on a domain this project does not own: `cordial.org` was
registered in 1999 and is somebody else's, so registering it is not an option.
Flathub also rejects an ID over a domain you do not control. The rename was done
before the remote had users; after that it costs them their data.

If it ever changes again:

- `git grep io.github.luohoa97` finds the uses: the manifest, desktop, metainfo
  and icon file names (all of which must match the ID), `APP_ID` in
  `.github/workflows/flatpak.yml`, the `Icon=` URL in
  `packaging/cordial.flatpakrepo` and `.flatpakref`, the constants in the crates (one is what makes
  the launcher single-instance), tests that `include_str!` those files, and the
  README's commands and paths.
- **User data is the part that bites.** A Flatpak's data lives at
  `~/.var/app/<app-id>/`, so a rename orphans every profile, sign-in and Roblox
  build. Migrate it, or say plainly in the release note what is left behind. A
  migration must cope with a running instance, which holds its profile's lock
  ([ADR-012](adr/ADR-012-profiles-and-instances.md)).
- **Do not `sed` the whole tree.** Prose about the old ID becomes false. Read the
  diff.

## Flathub, and why it is not the plan

Flathub's requirements, under "Generative AI policy", say *"Applications
containing AI-generated or AI-assisted code, documentation, or any other content
are not allowed"*, and it covers the submission too: the pull request, manifest,
patches and review comments. Cordial is squarely inside that. Large parts of the
tree, this page included, were written with an LLM, and the history says so in
`Co-Authored-By` trailers.

So **the GitHub Pages remote is Cordial's distribution channel**, not a waiting
room. Correct anything that reads as "until we get on Flathub".

The policy allows that *"exceptions may be granted for mature, well-maintained
projects"*, with no published criteria. The only route is to say plainly what is
in the tree, in a pull request a human wrote. Rewriting history to remove the
trailers would deceive the reviewers the policy exists to serve. An application
would also need screenshots: the metainfo has none, and Flathub's linter requires
one.

Being a third-party Roblox client is not the obstacle. Sober ships on Flathub,
and its manifest (read on 2026-08-27) has no `extra-data` source for Roblox: it
downloads the client after install, as `crates/cordial-update` does. The policy
text was read from `docs.flathub.org` the same day.

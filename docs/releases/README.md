# Cutting a release

One file per release in this directory, addressed to somebody who has just
installed that version — what they can now do, and what will still bite them.
See any recent one for the shape; `AGENTS.md` has the rules that govern the
prose, including the one that matters most: **release notes say what is
broken**, about a third of the way down.

Wrap the notes like any other file here. GitHub shows every newline in a release
body as a line break, so `attach-to-release.yml` joins the lines with
`.github/scripts/unwrap_notes.py` when it creates the page. If you create or edit
a release page by hand, run the notes through that script first. The workflow also adds the
"Which file do I want?" block from `attach_to_release.sh` under the notes, so do
not write one.

This page is the other half — the mechanical part, which until v0.15.1 was
written down nowhere.

## The version lives in six files, and CI only catches two of them

**v0.15.1 was tagged with four of the six updated, and the tag went red.**
`Publish Arch packaging` refused it: `packaging/aur/cordial/PKGBUILD` still said
`pkgver=0.15.0`, and its `source=` pins `#tag=v$pkgver`, so the packaging
repository would have carried the *previous* release under the new version's
name. That check earned its keep; nothing else would have noticed.

| File | Why it matters |
|---|---|
| `Cargo.toml` (`[workspace.package] version`) | The one true version. `crates/cordial-host-core/src/version.rs` reads it, the window title shows it, `cordial-update` sends it in the User-Agent. A CI gate refuses a tag that disagrees with it. |
| `Cargo.lock` | Holds every workspace crate's version. `cargo update --workspace` rewrites them; `cargo metadata` alone does **not**. |
| `docs/releases/vX.Y.Z.md` | The notes. |
| `packaging/aur/cordial/PKGBUILD` (`pkgver`, and the first checksum back to `SKIP`) | Its `source=` pins `#tag=v$pkgver`, so a stale value publishes the wrong release. |
| `packaging/aur/cordial/.SRCINFO` (`pkgver` **and** the `source =` line) | Two lines, not one. Generate it with `makepkg --printsrcinfo`; see [PUBLISHING.md](../../packaging/aur/PUBLISHING.md). |
| `packaging/io.github.luohoa97.Cordial.metainfo.xml` | AppStream shows the newest `<release>` as "what's new", so the top entry is the one that is read. |

`CHANGELOG.md` is **not** in this list. It stops at 0.6.0 by design; everything
from 0.8.0 onward lives here instead, and 0.7.0's notes are only on its release page.

## Two traps worth knowing before you tag

**If a tag has no `Native packages` run, start one by hand.** GitHub does not
apply a workflow's `paths` filter to tag pushes, so every tag should get one.
v0.11.0 was tagged twice with no build and no release page, and why is not known.
`release.yml` keeps `workflow_dispatch` for that: run it on the tag. The apt,
dnf, pacman and AUR checksum workflows do not follow a run started by hand, so
start the first three with that run's `run_id` and the last with the tag.

**Publishing is tag-only.** apt, dnf and pacman publish only when the triggering
run's `head_branch` starts with `v`. A push to `main` builds and is then
deliberately *skipped* by all three publishers — that is the gate working, not a
failure. The Flatpak remote is the exception and still follows `main`, because
its Pages environment carries a deployment branch policy naming `main`; moving
it needs a `v*` policy added there first.

## The order that works

1. Bump the six files; write the notes.
2. Commit, then **check the commit touches what you expect and nothing from a
   submodule**.
3. Tag and push the commit and the tag.

   `packaging/aur/cordial-bin/` is bumped *after* the release exists, in its own
   commit (`Bump cordial-bin to 0.20.1` was one), because its PKGBUILD pins the
   release asset's sha256, which does not exist until CI has built the
   package. That commit also fills in `cordial`'s checksum of the tag.
4. Watch `Native packages`, `Flatpak` and `Publish Arch packaging` on the tag.
   The three publishers should run for the tag and skip for `main`. The Flatpak
   remote follows the push to `main` instead: a run whose commit carries a `v*`
   tag points `stable` at that build, and any other run carries the published
   `stable` forward unchanged.

   The AUR is pushed by `aur-push.yml` if it has a key, and by hand if not. See
   [PUBLISHING.md](../../packaging/aur/PUBLISHING.md).
5. Avoid pushing again to `main` while those are in flight: `release.yml` cancels
   its previous run for the same branch, and a runs list full of `cancelled`
   reads exactly like breakage.

If `Publish Arch packaging` does refuse a tag after the fact, fix `pkgver` on
`main` and re-run it with `workflow_dispatch` and the tag as its input: it
checks out the ref it is dispatched on, so a corrected `main` satisfies it
without moving the tag. Moving a published tag is not the answer — workflows are
usually still building against it, and the AUR's checksums stop matching.

## The docs site lists releases by itself

`tools/docs-site/build.py` publishes every `vX.Y.Z.md` in this directory, newest
first, so a new release note needs no edit to `docs/docs.json`. The list there
once stopped at v0.23.2 while v0.24.0 to v0.27.0 shipped, and the site's newest
release note was four versions old.

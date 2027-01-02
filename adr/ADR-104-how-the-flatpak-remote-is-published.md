---
title: "ADR-104: The Flatpak remote is built per architecture and published by one locked job"
---
**Status:** accepted
**Date:** 2026-12-30
**Related:** [ADR-069](/adr/ADR-069-ci-spends-its-runners-on-commits-that-still-matter), [signing the Flatpak remote](https://github.com/luohoa97/cordial/blob/main/docs/design/flatpak-remote-signing.md)

## Context

`flatpak.yml` publishes an OSTree remote on GitHub Pages, beside the web page:
`/` is `site/`, `/cordial.flatpakrepo` the remote definition,
`/cordial.flatpakref` the same remote with the app and its runtime's, `/repo/` the
repository, and `/apt/`, `/rpm/` and `/arch/` the native package repositories.
The OSTree repository is under `/repo/` because a browser at the root has to get
a web page.

Two things about GitHub shape the rest. Pages has no incremental publish: every
deployment replaces the whole site, and whichever finishes last is the site. A
concurrency group keeps one *pending* run and cancels any other, whatever
`cancel-in-progress` says.

The remote has two branches. `master` is every push to main that is not only
documentation. `stable` is only a commit carrying a `v*` tag, and is the default
branch once it exists. It was added because an installed release kept following
main. An install that names `master` stays on it, and
[the install page](/install) says how to move.

## Decision

### `stable` is decided in `merge`, under one lock

`build` starts from an empty repository and exports only `master`, so `stable`
survives a deployment only by being copied out of the live site.

That copy, and the question whether the commit is tagged, used to happen in
`build` at the start of a run. On 2026-10-15, releasing 0.28.0, the run for the
release commit asked about the tag before it existed and published no stable. A
rerun fixed that and deployed 0.28.0 at 06:23:12. The run for the next commit,
started at 06:08, had read the then live stable (0.27.0) when it began, and
deployed it at 06:23:41. Stable went back a release with every job green.

Now `merge` runs after both builds, asks the remote about the tag, reads the live
channel at that moment through `packaging/flatpak-stable.sh`, and holds the
`flatpak-pages` group from that read until `deploy-pages` returns. The script
will not move stable to a lower version. The read and the deploy have to be steps
of one job: as two jobs with the group on the deploy, one run could read the
channel while another's deploy was still pending, because a group serialises
jobs and not the gap between them.

### The lock is on `merge`, not on the workflow

A group around the whole workflow protected the deployment and dropped builds.
Only the tag run attaches to the release, so a dropped tag run loses the asset
while every job reports success. v0.12.0 was published with no assets, and
v0.12.1's tag run 33289851652 was cancelled while pending when a push to main
made a newer one.

Builds need no lock: each exports into a fresh directory in its own workspace and
reads nothing published. On main a newer push stops one that is still going
(2026-12-30): in four days 68 of 122 main runs were replaced while they built,
1,116 of 2,296 runner minutes, and each deployed only to be deployed over. That
group is on `build`, so it never reaches a deployment, and a re-run has one of its
own, so the re-run that publishes a release is not stopped by a later push. While
pushes keep coming less than a build apart, `master` waits for the last of them.
Both tag workflows that attach to a release write one
`SHA256SUMS`, which `attach-to-release.yml` serialises. The group now at workflow
level only cancels a superseded pull request run (ADR-069).

### Main deploys, tags attach

The `github-pages` environment admits `main` and nothing else, so a tag run
cannot deploy. When the deploy condition named tags, v0.6.0 built and then failed
there, for a reason the workflow did not show. A `v*` policy on the environment
has to exist before the condition names tags.

A tag is usually pushed after the main run has deployed, and that run carried the
previous stable forward (v0.36.1 stayed on 0.36.0). So
`flatpak-tag-redeploy.yml` re-runs the main run for the tagged commit.

### Two runners, one repository

flatpak-builder builds for the machine it runs on, so each architecture exports
its own repository and `merge` copies both into a third with
`ostree pull-local`. The architecture is part of the ref
(`app/ID/ARCH/BRANCH`), so the two do not collide.

### Unsigned without a key, and never an empty `GPGKey=`

Without the signing secret the repository is published unsigned, and
`cordial.flatpakrepo` and `cordial.flatpakref` get no `GPGKey` line. The first used
to get `GPGKey=` with an empty value, on the belief that this is how the file says "unsigned". flatpak
1.18.0 refuses that with `error: Invalid gpg key`, and accepts the omitted line
with `gpg-verify=false`. It was found only after a green run produced the file
and somebody added it. A key without `FLATPAK_GPG_KEY_ID` fails the job.

### The package repositories come from other runs

There is one Pages deployment and this job owns it, so `apt.yml`, `yum.yml` and
`pacman.yml` stop at an artifact. `merge` takes each one's latest successful run.
A failed download does not fail the job, because such a run is green with nothing
uploaded when its signing secret is absent. A pacman repository with a file over
Pages' 100 MB limit is left out: failing on one stopped every Flatpak update from
2026-09-28.

### A runtime Flathub cannot serve fails the build

`rust-stable` was pinned to an older commit on x86_64 from 2026-08-22, while the
published one returned 404 for one of its own objects. Both architectures install
it normally again and the pin is gone. If Flathub breaks again, the install
fails.

## The catalogue lists `stable` only

`build-update-repo` puts every app ref in the AppStream catalogue, so it held
`master` and `stable` under one component ID. libappstream 1.2.4 loads only the
first, `master`. Discover 6.8.4, opening `cordial.flatpakref`, looks for
`stable`, finds nothing and builds the page from the ref file's keys: no
developer, licence or full description. Browsing the added remote offered
`master` (INFERRED). The merge job now generates the catalogue with `master`
hidden. `master` stays installable and in the summary.

## What this gives up

- A tagged main run still queued when two more pushes arrive is dropped, and the
  next run carries the old stable forward. The script warns when a newer tag
  below the commit is ahead of the stable it publishes. The remedy is
  `gh run rerun` on the dropped run.
- A release's apt, dnf and pacman packages go live with the first deployment from
  main after their workflows have finished, which can be later than the Flatpak.
  Removing that means merging the three workflows into this one.

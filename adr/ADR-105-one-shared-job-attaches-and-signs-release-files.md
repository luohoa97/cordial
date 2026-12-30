---
title: "ADR-105: One shared job attaches and signs release files"
---
**Status:** accepted. Recorded 2026-12-30 from the comments in the workflows,
for decisions taken earlier.
**Related:** [ADR-069](/adr/ADR-069-ci-spends-its-runners-on-commits-that-still-matter),
`.github/workflows/attach-to-release.yml`, `release.yml`, `flatpak.yml`

## Context

Cordial had seven releases with no downloadable file: the one way to install it
was `flatpak remote-add` against an unsigned remote. The native packages and the
Flatpak bundle now come from two workflows, and each had its own copy of "attach
this to the release". The copies drifted. `release.yml`'s created a missing
release and signed what it uploaded. `flatpak.yml`'s was a bare
`gh release upload`, so a tag where the Flatpak finished first failed, and the
bundle was never signed.

## Decision

- **One reusable workflow, `attach-to-release.yml`, called by both.** Its path is
  part of the certificate identity that `docs/install.md` tells people to verify,
  so it is not renamed.
- **It runs on the bare runner.** The package jobs build inside distribution
  images, and none of the stock images has `gh`. Attaching from inside one shipped
  v0.8.0, v0.9.0 and v0.10.0 with a Flatpak bundle and no native packages while
  every build job was green.
- **A release needs written notes.** They say what is still broken; a generated
  list of commit subjects does not.
- **The number of files is checked before anything is uploaded.** A release with
  three packages out of four is worse than a failed job, because nobody notices.
- **One signed `SHA256SUMS`** covers every file. A signature beside each made half
  of every release page signatures. The callers take turns, and each adds only to
  a list this workflow signed at this tag.
- **Signing is keyless Sigstore.** The job's OIDC token is exchanged for a
  certificate naming the workflow, repository and ref, so there is no key to
  store, rotate or leak. The alternative was a GPG private key in a repository
  secret that nobody could rotate without breaking every installed keyring.
- **A published file is never replaced by a different one.** The AUR's
  `cordial-bin` pins the Arch package's sha256, and builds are not reproducible.
- **The job that creates the release asks for the announcement.** GitHub starts no
  workflow from an event its own `GITHUB_TOKEN` created, so `release: published`
  never fired for v0.13.0. A `workflow_dispatch` does start one.

## What has gone wrong around it

`publish` needs every package job, so one that fails late leaves the others' files
attached to nothing. v0.14.0's AppImage built, then its version check died on
`set: Illegal option -o pipefail`, because a container's default shell was dash,
and the .deb, .rpm and Arch package were never attached.

v0.11.0 was tagged twice with no native build and no release page. The comments
blamed `release.yml`'s `paths` filter, which GitHub does not apply to tag pushes.
The real cause is not known. `release.yml` keeps `workflow_dispatch`, so a build
can be started by hand on a tag.

## What this gives up

The job that creates the release is whichever finishes first, in practice the
Flatpak. The announcement therefore goes out with the Flatpaks attached and the
native packages still to come.

Repeating a whole tag build is refused once its files are published, because the
new ones differ. Re-running only the attach job works.

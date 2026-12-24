---
title: "ADR-068: Cordial downloads Rosemary from its own fork, and says what that proves"
---
**Status:** accepted; implemented against fixtures, not against a published release (none exists yet).
**Date:** 2026-12-18
**Related:** [ADR-050](/adr/ADR-050-other-runtimes-are-launched-not-built), [ADR-066](/adr/ADR-066-cordial-rosemary-runtime), [ADR-015](/adr/ADR-015-fetching-the-roblox-build), [ADR-007](/adr/ADR-007-host-resources-are-brokered)

## Context

ADR-066 decided Cordial installs nothing for Rosemary and expects `rosemary` on
`PATH`, so Cordial (rosemary) was unusable for anyone who had not built
Rosemary. It also needs changes upstream does not carry: the fork
(`luohoa97/rosemary`, GPL-3.0-only) adds a window Cordial can host, a Metal
present call and SDL3 properties (`docs/cordial-fork.md` there). Its CI
publishes, on a `v*` tag, one AppImage per architecture, a `SOURCES.yaml`, a
GitHub build-provenance bundle per AppImage, and a merged `SHA256SUMS`.

## Decision

1. **Cordial downloads Rosemary** from the release API of a repository pinned in
   code (`luohoa97/rosemary`, `CORDIAL_ROSEMARY_REPO` overrides it), and keeps it
   in `<data>/cordial/rosemary/<version>/Rosemary.AppImage` behind a `current`
   file holding the version, with one `previous`. Data, not cache, for ADR-054's
   reason. This amends ADR-066 decision 5. Rosemary itself stays a separate
   program that is launched, never linked.
2. **A fork's own repository, not upstream's releases, because upstream
   publishes nothing Cordial can run**: the fork's patches are what make the
   embedded window possible, and the AppImage is the form that carries GTK 4 and
   libadwaita with it. The cost is that Cordial trusts one more publisher, and
   this ADR is where that is written down.
3. **Lookup order** is `CORDIAL_ROSEMARY`, the managed copy, then `PATH`. The
   explicit variable is final: a wrong path is not quietly replaced. Nothing is
   fetched when any of the three supplies one, so a user who built their own is
   never overridden.
4. **The checks, in order, all before the file is made executable:** the
   download is the size the release lists; its SHA-256 equals its line in the
   release's `SHA256SUMS` (a name with a path in it makes the whole file
   untrusted); it is an ELF for the host's machine; the provenance bundle holds
   a SLSA in-toto statement whose subject is this file name with this digest.
   Then the directory is renamed into place and the pointer is written by
   rename. Asset names are built from a validated `X.Y.Z[-pre]` version and
   compared for equality, never copied from the answer into a path or URL.
   Prereleases and drafts are ignored; an older release than the installed one
   is refused unless forced. Only "nothing answered" falls back to a kept copy;
   a refusal is reported even when one is kept.
5. **Network access is a trait**, because the real client is https-only with a
   host allow-list (`api.github.com`, `github.com`, `githubusercontent.com`) and
   every redirect is re-checked, which also means no loopback test server can be
   reached. Tests run the whole path against fixtures.

## What this proves, and what it does not

- The checksum is **integrity, not authenticity.** `SHA256SUMS` and the AppImage
  are served by the same release, so anyone who can edit the release edits both.
  It catches a damaged, truncated or half-published download.
- The bundle-subject check is **also served by the same release** and is
  equally replaceable. It catches an asset swapped without its bundle, and a
  bundle for a different file.
- **Not done: the Sigstore chain.** The bundle's certificate, its Fulcio chain,
  the signature over the statement and the transparency-log entry are not
  verified, so Cordial cannot show the file came from the repository's workflow.
  Doing so needs a Sigstore client and its trust root (INFERRED to be the next
  step, not scoped). Until then the trust is in TLS to GitHub and the
  repository owner's account. Nothing in the code or the interface says
  "attested" or "signed".
- The `release.intoto.jsonl` for `SHA256SUMS` is not fetched.
- The bundle is required: a release without it is refused, because the contract
  says it is published and a missing one is more likely a bad release than a
  choice.
- A file the user already runs from `PATH` or `CORDIAL_ROSEMARY` is not checked
  at all; it is theirs.

## AppImage and FUSE

An AppImage mounts itself with FUSE. `appimage_environment` sets
`APPIMAGE_EXTRACT_AND_RUN=1` when `/dev/fuse` or `libfuse.so.2` is missing in
the usual library directories, or `/.flatpak-info` exists, unless the user set
it. The probe is deliberately conservative: a wrong "extract" costs seconds on
each start, and a wrong "mount" is an AppImage that dies with a FUSE message.
Extraction uses `$TMPDIR`, which is often memory.

## aarch64 hosts (2026-12-19)

The fork's releases carry x86_64 AppImages only, so `rosemary::PUBLISHED` lists
x86_64 alone. On an ARM host Cordial neither offers nor downloads Rosemary: the
Settings runtime picker shows a greyed "Cordial (rosemary, experimental)" row
saying why, a stored rosemary choice means Cordial (android) for Play without
being rewritten, and `ensure` refuses before any request. A Rosemary the user
already has (`PATH` or `CORDIAL_ROSEMARY`) is still used. Adding
`Arch::Aarch64` to `PUBLISHED` once a release ships one is the whole change.

## Not built, not measured

- Nothing here has run against a real release, or launched the AppImage under
  Cordial. The fixtures are the contract as read from the fork's workflow.
- The shell wiring (the download job, the picker, Play's first-run screen, the
  doctor line) was edited without being compiled in the worktree it was written
  in; see the commit.
- No file lock between two Cordials fetching at once. Staging is per process and
  the version directory is renamed in, so the worst case is a wasted download.
- Resuming an interrupted download, and a progress message for the checksum
  pass on the multi-hundred-megabyte file, beyond `Verifying`.

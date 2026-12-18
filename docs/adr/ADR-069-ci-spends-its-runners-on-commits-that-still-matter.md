# ADR-069: CI spends its runners on commits that still matter

**Status:** accepted
**Date:** 2026-12-17

## Context

The repository gets 20 GitHub-hosted jobs at once. On 2026-12-18 at 03:14 UTC
all 20 were busy and 101 more were queued. 53 of those 121 belonged to commits a
later push had already replaced, every one of them in `test` or `Flatpak`, the
two workflows that did not cancel. Jobs waited up to 22 minutes to start.

A push to a pull request that touched only source started seven packaging jobs,
and the .rpm and Arch ones compiled and ran the test suite again.

## Decision

- **A push to a pull request cancels the run it replaces**, in every workflow.
  Runs for main and for tags get a concurrency group of their own, named after
  the run. They must not share one: GitHub drops a *pending* run when a newer
  one joins its group, which is how v0.12.0 shipped without a Flatpak.
- **A pull request builds the packages it could break.** Source alone gets the
  x86-64 .deb, which proves the release build links, has its web view and
  respects the glibc floor. Touching `packaging/`, `third_party/`, `cmake/`,
  `Cargo.lock`, a `Cargo.toml`, a `build.rs` or a `CMakeLists.txt` gets all
  seven. Of the last 50 pull requests that started packaging, 15 would have.
- **The test suite runs in `test.yml`.** The .rpm and Arch jobs repeat it only
  on main and tags. Their other checks run everywhere, which is why the .rpm
  uses a `%bcond` around the one line and not `rpmbuild --nocheck`.
- **`test.yml` keeps a compiler cache, written only from main.** A pull request
  reads main's and cannot write to it, so one pull request cannot hand compiled
  code to another or to main. No package is built from a cache.
- **A test that does not run is reported.** The plugin tests return early
  without Deno and count as passed; they had never run in CI. Deno is now
  installed, and the run lists every test that skipped itself. The launcher's
  display tests, `#[ignore]`d, run through `tools/display-tests.sh`.

## What this gives up

Until it reaches main, a source-only change is not built as an AppImage, .rpm or
Arch package, nor as an aarch64 .deb, and its tests run unoptimised only. A
failure peculiar to one of those is found after the merge.

## Measurements

MEASUREMENTS

## Alternatives

**A prebuilt toolchain image.** It would save the 30 to 80 seconds of `dnf
install`, and somebody would have to rebuild and publish it. The one long stall
there (17.5 minutes) was a mirror at 38 KiB/s, so `dnf` is told to drop a mirror
below 100 KiB/s. `INFERRED` to help: the stall has not been reproduced.

**Splitting jobs to run more in parallel.** Makes the queue longer while the
20-job limit is what everything waits for.

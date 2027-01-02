---
title: "ADR-069: CI spends its runners on commits that still matter"
---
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
  In `test` and Flatpak, runs for main and for tags get a concurrency group of
  their own, named after the run. They must not share one: GitHub drops a
  *pending* run when a newer one joins its group, which is how v0.12.0 shipped
  without a Flatpak. Packaging groups by ref, as it did before, so a newer push
  to main replaces an older packaging run.
- **A pull request builds packages only if it edits the packaging, a Cargo file or
  `release.yml`** (2027-01-01). Source alone builds none: `test` covers it, and the
  glibc floor and the release link are first checked on main. Touching
  `packaging/` or `release.yml` gets all nine. A `Cargo.lock` or `Cargo.toml`
  change gets one of each kind, on x86-64: `test` builds the same commit on
  aarch64 and on the older Fedora, and main builds all nine. A pull request that
  changes only `third_party/`, `cmake/`, a `build.rs` or a `CMakeLists.txt`
  builds none.
- **Main builds all nine twice a day, and not for every push of source**
  (2026-12-30). A push that only edits source gets the .deb;
  one that touches the packaging or a build input still gets all nine, and so does
  every tag. In the four days before, 78 of main's 106 packaging runs were source
  only. They took 3,818 runner minutes, 338 of them for that .deb, and 56 of the 78
  were cancelled by the next push. Three .rpm jobs failed on main in that time: a
  mirror was down, a timing test was slow, and one passed when run again.
- **A pull request that only edits the AUR recipes builds the Arch package**
  (2026-12-30), the one package made from them, and no Flatpak. The checksum
  pull request after each release is one: #638 cost 131 runner minutes.
- **A change to documentation alone builds nothing** (2026-12-22). `test` and
  Flatpak's runs for main skip a commit that touches only Markdown and `docs/`.
  The files there that a build or a test reads still count:
  `docs/analysis/undefined-symbols.tsv`, `docs/traces/`, anything in `crates/`.
  Tags always build, because GitHub does not apply `paths` to them. A tag put on
  a documentation-only commit has no main run to move Flatpak's stable channel,
  so tag the version bump.
- **A pull request without code does not build or lint it** (2026-12-30). The
  Rust jobs of `test.yml` are skipped when every changed file is in a folder that
  no build and no Rust test reads: `.github/`, the Discord bridge, the package
  recipes. The folders are listed by name in the `scope` job. main tests always.
- **CodeQL reads the languages a pull request changes** (2026-12-30), and main
  all five. Of 139 pull requests with code in five days, 105 changed Rust, 18 C or
  C++, 20 a workflow, 13 Python and 4 TypeScript, and each was scanned for all
  five. For the others the job hands in main's last result, because without one
  GitHub's check stops failing on new alerts. A newer push to main also replaces an unfinished security run there: it
  scans everything the older commit had, and publishes nothing.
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
- **Every job a pull request starts has a time limit** (2026-12-25). A test in
  #528 left a process running that held `test` open for 95 minutes, and then for
  66 on main, because it was merged with that job still going. The limits are
  at least twice the longest good run seen. They end a hang; they do not stop
  the merge. That needs `test` to be a required check, which is a repository
  setting and is off.
- **The display tests run four at a time** (2026-12-25), each with a compositor,
  a session bus and a home of its own. In one compositor they would take the
  focus from each other.

## What this gives up

Until it reaches main, a source-only change is not built as an AppImage, .rpm or
Arch package, nor as an aarch64 .deb, and its tests run unoptimised only. A
change to a manifest or a submodule is not built as any aarch64 package, nor as
the older Fedora's .rpm. A failure peculiar to one of those is found after the
merge, by the next scheduled build, which GitHub has started hours late. A push of
source also cancels main's unfinished build of all nine, and then the scheduled one
is the first to finish.

## Measurements

Before, on GitHub's x86-64 runners, 2026-12-18, one run on main:

| job | total | its own test run |
|---|---|---|
| .rpm | 22.9 min | 7.7 min |
| Arch package | 15.7 min | 7.3 min |
| `test` | 7.1 min | two passes, 4.3 min of it compiling |

The second `cargo test` pass ran every test of the first, by name, and 93 more,
so the first is now a plain `cargo build`. One test,
`m1_snprintf_matches_native`, was 62 s of `test` and about 130 s of the .rpm and
Arch jobs, padding to a random 32-bit width; bounded, it took 0.03 s on a
desktop. Writing the .rpm's debuginfo took 3 minutes at zstd level 19.

After, on a fork's runners the same night, one or two runs each:

| job | before | after |
|---|---|---|
| .rpm, x86-64 | 22.9 min | 10.3 and 16.0 min |
| Arch package | 15.7 min | 5.6 and 6.9 min |
| Flatpak, x86-64 | 12.3 min | 10.0 and 10.4 min |
| `test`, x86-64, empty cache | 7.1 min | 10.4 and 10.7 min |
| `test`, x86-64, full cache | 7.1 min | 5.8 min |
| `test`, aarch64, empty cache | 4.7 min | 7.9 and 7.3 min |
| `test`, aarch64, full cache | 4.7 min | 4.2 and 4.0 min |

`test` now also runs the display tests, 30 to 75 s of it. **With an empty cache
it is slower than before**, so the cache has to be kept to be worth having. The
full-cache runs had no source changes and hit 99.5%; a pull request that changes
a crate lands between the two, and where is not measured. Debuginfo at level 3
takes seconds. The 16-minute .rpm spent 9 of them downloading dependencies from
a slow mirror, against 1.5 in the other run.

### 2026-12-21: work done twice, or for nobody

| what | before | after |
|---|---|---|
| `test`, recompiling before the display tests, x86-64 / aarch64 | 60 s / 42 s | under 0.4 s |
| Flatpak, from compiled to exported, x86-64 | 89 to 121 s, 3 runs | 5 and 7 s |
| Flatpak, from compiled to exported, aarch64 | 86 to 95 s, 3 runs | 8 and 8 s |
| packaging jobs, checkout with submodules | 23 to 35 s | 15 to 23 s |
| .rpm payload at level 19, 312 MB binary, desktop | 151 and 159 s | 53 and 109 s |

The recompile was `cordial-shell/build.rs`: it watched `.git/packed-refs`, which
a fresh shallow checkout lacks, and its own `git status` rewrote the index it
also watches. Fixing one without the other still recompiled. Whole jobs vary by
minutes between runs, so the job totals prove little.

The Flatpak is stripped directly instead of having its symbols extracted into an
extension nobody is given. `cordial-rosemary` and `cordial-session` came out
with the same code, data and build ID as main's. The .rpm compresses on every
core, for a file 0.01% larger; a pull request builds it at level 3, so level 19
on a runner is not measured yet.

## Alternatives

**Packages without debug information.** They are stripped anyway, but rustc then
generates different code: the .deb's `cordial-rosemary` grew 0.2%, where three
commits on main gave identical bytes. On pull requests alone it saved nothing
that showed over the noise.

**Linking the tests with lld.** Compiling them took as long, and the
default-feature build went from 16 to 24 s to 41 to 49 s.

**A prebuilt toolchain image.** It would save the 30 to 80 seconds of `dnf
install`, and somebody would have to rebuild and publish it. The one long stall
there (17.5 minutes) was a mirror at 38 KiB/s. `test.yml` gives the download
four minutes, twice, keeping what has arrived; cut short at 16 s on purpose, the
second try fetched only the rest. Worth revisiting if mirrors keep stalling.

**Telling `dnf` to drop a mirror below 100 KiB/s.** Tried and removed. One of
the first few runs with it failed on a corrupt metadata download, an error none
of the repository's last 197 failed `test` and packaging runs shows. That the
setting caused it is `INFERRED`; it did not stop installs of 106 and 139 s.

**Splitting jobs to run more in parallel.** Makes the queue longer while the
20-job limit is what everything waits for.

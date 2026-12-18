---
title: "ADR-067: Compiler caches are launchers, not a build requirement"
---
**Status:** accepted
**Date:** 2026-11-09

## Context

Cargo compiles the Rust workspace, and two `build.rs` files run CMake for the
bionic linker shim and, behind the `vr` feature, dynarmic. Cargo's incremental
`target/` keeps the edit loop cheap, but `cargo clean`, a fresh checkout and
every extra target directory start from nothing. `ccache` (C and C++) and
`sccache` (those and rustc) both cover that case.

## Decision

Neither cache is ever **required**. A checkout with neither installed compiles
exactly what it compiled before.

- **Rust is opt-in.** The repository sets no `rustc-wrapper`. A developer who
  wants one sets `RUSTC_WRAPPER=sccache` or `build.rustc-wrapper` in
  `~/.cargo/config.toml`: per machine, not per project.
- **Native is discovered.** `cmake/CompilerCache.cmake` sets CMake's compiler
  launchers to `ccache` when found, else `sccache`, else nothing. It sets them
  on every configure, so a stale `CMakeCache.txt` cannot name a tool that has
  been removed. An installed but broken cache does not fail the build: `ccache`
  has to compile a one-line file before it is used, and `sccache` compiles
  uncached when its server is unreachable.
- **The user's choice wins.** `CMAKE_C_COMPILER_LAUNCHER` and
  `CMAKE_CXX_COMPILER_LAUNCHER` in the environment override discovery, and
  `CORDIAL_COMPILER_CACHE=off` disables it.
- **Packaging is unchanged.** `test.yml` does use a cache, kept in GitHub's own
  store and written only from main:
  [ADR-069](/adr/ADR-069-ci-spends-its-runners-on-commits-that-still-matter).

## Measurements

Cold `cargo build --release` on 12 cores, 2026-11-09, `rm -rf target` before
each run, repeatable to about ±10 %:

| arm | wall clock |
|---|---|
| no cache | 120 s |
| cache filling | 135–149 s (3 runs) |
| cache warm | 34–36 s (2 runs) |

Warm, 180 of 184 rustc invocations and all 106 native objects hit. These runs
used the project-level Rust wrapper rejected below, which ran the same
`sccache` as `RUSTC_WRAPPER=sccache`. Native discovery alone was not measured.

The edit loop does not get faster: Cargo reuses its own artifacts first, and
`sccache` does not cache incremental compilations.

## Alternatives

**Set the Rust wrapper in the project's `.cargo/config.toml`.** This was the
first version of this ADR, reversed in review. Cargo ranks a project's config
above `~/.cargo/config.toml` and has no "only if the user set none" form, so it
silently replaced any wrapper a developer already had. Native discovery stays
because it can yield to the user's launcher.

**Require the tools.** Rejected: it fails the build on every host without them,
the Flatpak SDK and the Nix sandbox included.

**Only wire it into `just build`.** Rejected: `cargo build --release` is the
command CONTRIBUTING documents, and it would miss the cache.

**Prefer `sccache` for the native tree too.** It is the fallback. `ccache` goes
first because it should be faster for C and C++ on a local disk (`INFERRED`,
not measured here).

**A remote cache shared with developers.** Deferred. It needs storage, credentials and a threat model,
because compiler output from a shared host is executable code.

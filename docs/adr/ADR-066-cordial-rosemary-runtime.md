# ADR-066: Cordial (rosemary) is a second runtime, and it shares the protocol server

**Status:** proposed. The shared server and a runtime skeleton exist; fetching the macOS client, the launcher's runtime picker and listing the runtime are not built.
**Date:** 2026-12-18
**Related:** [ADR-001](ADR-001-in-process-hooking.md), [ADR-050](ADR-050-other-runtimes-are-launched-not-built.md), [ADR-052](ADR-052-the-runtime-spec.md), [ADR-055](ADR-055-the-launcher-and-the-runtime-are-two-programs.md), [ADR-054](ADR-054-cordial-owns-its-roblox-builds.md)

## Context

[Rosemary](https://github.com/microlift/rosemary) (GPL-3.0-only) loads macOS
Mach-O programs on Linux and reimplements Darwin's frameworks around them.
[Stud](https://github.com/CatPieLeaf/Stud) (AGPL-3.0 with a linking exception)
is a launcher that downloads Roblox's macOS client and runs it on Rosemary.
Both were read for this record, from a shallow clone each, and nothing was run.

ADR-050 decided Cordial builds no macOS runtime, because nothing of the Android
layers carries over, and parked launching an externally owned one. ADR-052
published the protocol and listed only the built-in runtime. Rosemary changes
the premise ADR-052's spike rested on: it is not Darling plus an injected shim.
Its README describes a reimplementation of the Darwin interfaces, and the
Stud README says the client is never patched. **Both are the projects' own
claims, not measured here (INFERRED).**

## Decision

1. **Cordial (rosemary) is a runtime in this repository, named in Settings as
   "Cordial (rosemary)", and the current one is "Cordial (android)".** It is
   the crate `cordial-rosemary`, a separate program speaking `cordial.runtime/1`
   like `cordial-run`. It launches Rosemary as a child process and never links
   or copies it. The launcher half (profiles, flags, plugins, presence) is
   unchanged.
2. **The protocol server is shared.** `cordial-runtime-core` holds the socket,
   handshake, event queue and pump that used to be `cordial-runtime/src/control.rs`;
   an engine sits behind its `Backend` trait. It links no engine and no GTK. The
   Android runtime keeps its settings table and publishers and uses the crate;
   Rosemary supplies a backend that declares every setting `unsupported`.
3. **The picker is one global row in Settings,** a `runtime` key applied at the
   next Play, as ADR-050 sketched. It is not in the Play menu: nobody changes
   runtime per game. Features a runtime does not offer show as unsupported with
   its name (ADR-052 decision 5). **Not built.**
4. **It does not pretend.** The skeleton refuses to start without an `.app` to
   run and without a Rosemary on `PATH` or in `CORDIAL_ROSEMARY`, publishes no
   events, and declares no settings, because nothing observes the client yet.
5. **Cordial installs nothing for it** (ADR-050): not Rosemary, not its prefix,
   not Roblox. Problems in Rosemary go to Rosemary.

## Licences and what was read

- Rosemary is GPL-3.0-only, and Cordial is GPL-3.0-or-later. A separate
  program launched by command line needs no licence reconciliation, which is
  why the integration is a process boundary and not a crate dependency.
- Stud is AGPL-3.0. **Nothing was copied from it.** Only the launch contract was
  read, because it is a fact about Rosemary: `rosemary prefix create <dir>`
  with `ROSEMARY_PREFIX_SETUP=download`, `rosemary run <bundle> [args]`, and
  `ROSEMARY_PREFIX` for the prefix. Stud's many `ROSEMARY_*` window, render and
  presentation variables belong partly to Stud's own fork of Rosemary and are
  not assumed.
- Rosemary's `AI_TOOL_POLICY.md` requires a human to review and take
  responsibility for any contribution, and bans autonomous agents posting in
  its spaces. This applies to patches *to Rosemary*, which this change makes
  none of.
- Mac O' Blox (MIT) and Darling (GPL-3.0) were already covered in
  [`docs/analysis/macos-runtime.md`](../analysis/macos-runtime.md); that spike
  found injection, X11 and x86-64 only. None of those apply to this design.

## What is not decided, and not built

- **Listing.** ADR-052 lists only runtimes the maintainer has read, and not one
  that injects. This ADR does not list anything: `runtime.json` is shipped under
  `packaging/runtimes/rosemary/` for whoever packages it, and the maintainer
  decides. Whether Rosemary injects is the question that decides it.
- **Getting the client.** Roblox's macOS client comes from Roblox's own CDN,
  and Stud checks its code signature before running it. Cordial must do the
  equivalent before it fetches anything; until then the runtime takes an `.app`
  the user supplies. Manifest `builds` is `runtime`, so no Version row shows.
- **The picker, discovery from manifests and spawning a manifest-launched
  runtime from the launcher** (`cordial-shell` has no code to load one, per the
  spec's status note).
- **Account risk.** Roblox's integrity position on the macOS client under a
  compatibility layer is unmeasured, as in ADR-050. Test accounts only.
- **Capabilities.** `cordial-runtime-core` offers `events.core` and
  `events.presence` in every handshake although Rosemary publishes neither. A
  runtime should be able to narrow that; the manifest already does.
- **Unmeasured.** The skeleton was run against a stand-in `rosemary` script and
  the conformance harness, never against Rosemary or Roblox.

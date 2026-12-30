---
title: "ADR-066: Cordial (rosemary) is a second runtime, and it shares the protocol server"
---
**Status:** proposed. The shared server and a runtime skeleton exist; the launcher's picker, the macOS Version section and the Play branch exist (commit 50d63ef); the runtime itself still does not fetch the client, and the shell hardcodes it rather than discovering it from a manifest.
**Date:** 2026-12-18
**Related:** [ADR-001](/adr/ADR-001-in-process-hooking), [ADR-050](/adr/ADR-050-other-runtimes-are-launched-not-built), [ADR-052](/adr/ADR-052-the-runtime-spec), [ADR-055](/adr/ADR-055-the-launcher-and-the-runtime-are-two-programs), [ADR-054](/adr/ADR-054-cordial-owns-its-roblox-builds)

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
   "Rosemary (experimental)", and the current one is "Android".** (Until
   2026-12-28 they were "Cordial (rosemary)" and "Cordial (android)".) It is
   the crate `cordial-rosemary`, a separate program speaking `cordial.runtime/1`
   like `cordial-run`. It launches Rosemary as a child process and never links
   or copies it. The launcher half (profiles, flags, plugins, presence) is
   unchanged.
2. **The protocol server is shared.** `cordial-protocol-runtime` holds the socket,
   handshake, event queue and pump that used to be `cordial-runtime/src/control.rs`;
   an engine sits behind its `Backend` trait. It links no engine and no GTK. The
   Android runtime keeps its settings table and publishers and uses the crate;
   Rosemary supplies a backend that declares every setting `unsupported`.
3. **The picker is one global row in Settings,** a `runtime` key applied at the
   next Play, as ADR-050 sketched. It is not in the Play menu: nobody changes
   runtime per game. Features a runtime does not offer show as unsupported with
   its name (ADR-052 decision 5). **Built (settings/version.rs, "Game runtime").**
4. **It does not pretend.** The skeleton refuses to start without an `.app` to
   run and without a Rosemary on `PATH` or in `CORDIAL_ROSEMARY`, publishes no
   events, and declares no settings, because nothing observes the client yet.
5. **Cordial installs nothing for it** (ADR-050; **superseded for Rosemary itself by [ADR-068](/adr/ADR-068-cordial-downloads-rosemary)**, which downloads and checks it): not Rosemary, not Roblox.
   Problems in Rosemary go to Rosemary. **Amended 2026-12-18:** the Darwin base
   is the exception. A prefix without one made Rosemary open its own download
   dialog on first Play, so `cordial-rosemary` sets
   `ROSEMARY_PREFIX_SETUP=download` (unless the user set it) and Rosemary
   fetches the base once, silently. Cordial showing its own progress and
   checking the hash is still to do.

**Amended 2026-12-23: the profile's sign-in is handed over, first run
included.** The launcher writes the profile's `.ROBLOSECURITY` into the
prefix's cookie file before starting the runtime. On a profile's first run there
is no prefix yet, so it makes `root/Users/<passwd name>/Library/Cookies` itself.
Measured with Rosemary 0.5.31: `rosemary run` sets a prefix up around that,
installs the Darwin base, leaves the file and its 0600 mode alone, and
`prefix verify` answers OK. The name must be the passwd one, which Rosemary
uses even when `$USER` differs; any other leaves two homes. A client seeded this
way into an existing prefix, on a real account, reached Home signed in and
joined two games.

**Amended 2026-12-29: the saved sign-in is handed over only when the prefix is
first made.** Rosemary keeps its own login and does not write it back to
Cordial's secret store. On Flatpak 0.37.6 an expired Android session was written
over a newer sign-in made in Rosemary on every launch. Roblox answered `401
Unauthorized`.

Once `rosemary/prefix` exists the launcher leaves it alone, even when its cookie
file is empty or missing ([ADR-089](/adr/ADR-089-sign-in-with-your-browser)). How
the macOS client records a sign-out is **INFERRED**.

A later Android sign-in is not carried over, including when the keyring was
locked on the first launch. Sign in inside Rosemary instead. Clearing stored
data removes the prefix, so the next launch can hand over a saved sign-in again.
Nothing is handed over when `rosemary` or `rosemary/prefix` is a symlink.

**Amended 2026-12-24: Cordial updates the macOS client, and Roblox's own updater
is taken out.** The bundle carries `RobloxPlayerInstaller.app`. An old client uses it
to download the new build into the prefix while you play, and the next start hands
over to it and exits 0. The installer then puts `Roblox.app` beside the kept build
and starts that as a new process. `cordial-rosemary` took the exit for the end of
the game and `sweep` killed the installer half way, so the update stayed pending and
every later start quit within two seconds, with a newer build as well.

- Not sweeping is no fix: the client left running is one Cordial has neither
  verified nor started, in the build store every profile shares.
- So the launcher removes the updater from the kept bundle, and the client logs
  "Updater not found. Skipping update". `cordial-rosemary` clears an update already
  waiting in the prefix, which alone still makes the client quit.
- Nothing else would then fetch a new build, so the launcher checks at launch under
  the Roblox updates settings. Builds it downloaded are pruned as Android's are (newest,
  pinned, running and one spare stay). One downloaded by hand never is, since Roblox
  no longer serves it.
- **INFERRED:** what the client does without its updater when Roblox forces an
  update (`forceInstall`). None was being forced when this was measured.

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
  [`docs/analysis/macos-runtime.md`](https://github.com/luohoa97/cordial/blob/main/docs/analysis/macos-runtime.md); that spike
  found injection, X11 and x86-64 only. None of those apply to this design.

## What is not decided, and not built

- **Listing.** ADR-052 lists only runtimes the maintainer has read, and not one
  that injects. This ADR does not list anything: `runtime.json` is shipped under
  `packaging/runtimes/rosemary/` for whoever packages it, and the maintainer
  decides. Whether Rosemary injects is the question that decides it.
- **Getting the client.** Roblox's macOS client comes from Roblox's own CDN.
  What `cordial_update::mac` does, measured on 2026-12-18 against the live
  endpoints (nothing was downloaded before a host allowlist was added for it):
  `GET clientsettingscdn.roblox.com/v2/client-version/MacPlayer` answers the
  version and a `version-<hex>` upload key; the archive is
  `setup.rbxcdn.com/mac/<key>-RobloxPlayer.zip` (S3, about 166 MB, byte-range
  requests work, so a download resumes). The `-aws` and `-ak` hosts are tried as
  fallbacks per Stud's launcher, unprobed. A `-rbxManifest.txt` answers 403, and
  a channel path answers 403 for a channel the caller cannot see, so there is no
  file list to verify against and test channels are not supported.
  `DeployHistory.txt` is public but since March 2026 names most past builds
  `version-hidden`, so **an older macOS build cannot be fetched, only the
  current one**; rolling back means keeping what was downloaded. (Lines before
  March 2026 still name the key, and the 0.711 and 0.712 archives answered 206
  on 2026-12-18, so those could be fetched by key. Nothing in Cordial reads the
  file.)
  The bundle's executable is a thin x86-64 Mach-O, so an aarch64 host depends on
  Rosemary emulating it, which is unmeasured.
- **Verifying the client.** `cordial_update::mac::codesign::verify_slice`
  checks every 4 KiB page against the code directory, then the CMS signature:
  the directory digest in the signed attributes, the leaf's signature over
  them, each certificate's signature by the next, a chain ending at the Apple
  Root CA pinned by the SHA-256 of its certificate, a Developer ID Application
  leaf under a Developer ID CA, and the team `2CFABCH843`. On the real Player
  it verifies, and a wrong team, wrong root or changed directory is refused.
  Not checked: revocation (nobody asks Apple), the signing time (the signer's
  own claim; the Player also carries a timestamp token this code ignores),
  and every file in the bundle but the main executable, so nested apps and
  libraries are unverified. The Apple root fingerprint was recalled and
  agrees with the certificate inside the real signature; it was not re-fetched
  from Apple, whose site is unreachable from the build host. INFERRED.
- **Discovery from manifests and spawning a manifest-launched
  runtime from the launcher** (`cordial-shell` has no code to load one, per the
  spec's status note).
- **Account risk.** Roblox's integrity position on the macOS client under a
  compatibility layer is unmeasured, as in ADR-050. Test accounts only.
- **Capabilities.** `cordial-protocol-runtime` offers `events.core` and
  `events.presence` in every handshake although Rosemary publishes neither. A
  runtime should be able to narrow that; the manifest already does.
- **Unmeasured.** The skeleton was run against a stand-in `rosemary` script and
  the conformance harness, never against Rosemary or Roblox.
- **Packaging.** Every package format installs `cordial-rosemary` beside
  `cordial-run`, because the shell finds it as a sibling of its own executable.
  None bundles Rosemary itself; since ADR-068 Cordial downloads it, so the picker
  shows whenever a Rosemary is present or one can be fetched. Built here with
  `cargo build --release -p cordial-rosemary`; the package scripts were
  syntax-checked, not run.

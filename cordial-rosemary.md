---
title: "Cordial (rosemary)"
description: "Play Roblox's macOS client through Rosemary, which Cordial downloads and checks for you."
icon: "apple"
---
Cordial (rosemary) runs Roblox's macOS client on Rosemary, a program that loads
macOS programs on Linux. It is the second backend next to Cordial (android),
and it is off unless you choose it under **Settings → Version → Game runtime**;
the choice applies the next time you press Play. It runs on x86-64 only: on an
ARM machine the choice is greyed out and says so. It is early: Settings greys out each
setting Cordial (rosemary) cannot use yet and says why. Shaders, plugins and
quit when you leave a game apply to it; none of that has been watched working yet. Why: [ADR-071](/adr/ADR-071-settings-apply-to-the-runtime-through-one-path).

## Where Rosemary comes from

<Steps>
<Step title="Press Play">


With Cordial (rosemary) chosen and no Rosemary present, Play opens the first-run
screen. Its download fetches Rosemary, then Roblox's macOS client, with a
progress bar and a cancel button.


</Step>
<Step title="What Cordial uses">


In this order: the file `CORDIAL_ROSEMARY` names, the copy Cordial downloaded,
then `rosemary` on `PATH`. If you set `CORDIAL_ROSEMARY` or already have Rosemary
on `PATH`, Cordial downloads nothing for it.


</Step>
</Steps>

Cordial's copy is an AppImage from the
[luohoa97/rosemary](https://github.com/luohoa97/rosemary/releases) releases,
kept under `~/.local/share/cordial/rosemary/<version>/`. The newest stable release
for your CPU is fetched (only x86_64 builds are published today); the previous one is kept. It will not
replace a newer copy with an older release. `CORDIAL_ROSEMARY_REPO=owner/name`
points Cordial at a different repository.

## Signing in

The first time you press Play on a profile, Cordial hands its saved sign-in to the
macOS client. After that the client keeps its own, so signing in or out on Cordial
(android) does not change it: sign in inside Cordial (rosemary) instead. Do the same
if the first start opens signed out, for example because the keyring was locked.

**Settings → Roblox → Clear Roblox's stored data** deletes the macOS client's sign-in,
and the next Play hands over the saved one again. Why:
[ADR-066](/adr/ADR-066-cordial-rosemary-runtime).

## Roblox builds

Cordial keeps the macOS builds it downloads. On the Version page, pick a kept
build to pin Play to it; **Latest** follows the newest kept build again. Removing
a pinned build clears the pin.

<Warning>

Roblox serves only its current macOS build, so a build that is gone cannot be
downloaded again. Cordial removes builds an automatic update downloaded once two
newer ones are kept. Pin one to keep it. A build you downloaded yourself always
stays.

</Warning>

Roblox's test channels refuse anonymous requests (HTTP 401, measured on
2026-12-18), so Cordial cannot offer them.

### Shaders

When a build is downloaded, Cordial runs `rosemary shaders` on it, which translates the
client's Metal shader libraries into Rosemary's shader cache so the first game does not
translate them while drawing. It needs a Rosemary that has the command, and 0.5.32, the
one Cordial downloads today, does not: the step is skipped, the log says why, and the
shaders are translated at use.
Set `CORDIAL_SHADER_PRETRANSLATE=0` to skip it. It reads the downloaded app and writes
only the shader cache.

## Performance

Measured on one machine, an Intel Raptor Lake-P UHD iGPU on Mesa ANV, and
nowhere else:

| | Cordial (rosemary) | Cordial (android) |
|---|---|---|
| Frame rate at the same settings | steady 60 fps, 16.7 ms frame time in MangoHUD | 60 fps |
| Pipeline compiling at join | 483 ms before, 27 ms with the prebuild; no compiles mid-game | not measured |

On that machine the two runtimes are on par. Other GPUs and drivers are
unmeasured, and so is anything past 60 fps. Cordial (rosemary) was about 30 fps
at the same settings in [0.35.0](/releases/v0.35.0); what changed is in the
Rosemary fork (pipeline states kept from earlier games and compiled ahead of
the join, shaders translated ahead of the first launch, slower presents while
the window is in the background), not in Cordial.

<Note>

The prebuild is on the fork's `cordial` branch. The newest published
Rosemary release, 0.5.32, has only the earlier compute-variant step, so
Cordial's managed copy does not get the prebuild until a release is cut.

</Note>

## Updates

Cordial's own copy of Rosemary, and the macOS Roblox build, follow the same
**Roblox updates** and **Download on metered connection** settings as Android
Roblox builds.
At launch Cordial asks whether a newer one of either exists:

- **Only when I check**: it asks nothing. The Check button on the Rosemary section of the
  Version page still works.
- **Ask first**: a dialog offers the update. Nothing is installed until you press Update.
- **Download automatically**: it installs the update, with the same checks as the
  first download, unless the connection is metered and the switch is off. Then it
  waits like Ask first, without the dialog.

A pending update shows on the Version page under Rosemary, next to the installed
version, with an Update button. The previous version is kept. With no network, or
if the new release fails a check, nothing changes and the installed copy keeps
running. Downloading a macOS build never updates Rosemary.
Set `CORDIAL_ROSEMARY_UPDATE=0` to turn the check off. A Rosemary named by
`CORDIAL_ROSEMARY` or found on `PATH` is never updated.

The macOS build is only checked while Cordial (rosemary) is the runtime you play
with and no build is pinned. A new one is about 160 MB, and the next Play uses it.
With **Only when I check**, use **Download a build…** on the Version page.

Roblox's own updater is switched off, because it made Roblox close a few seconds
after every Play once it had downloaded an update. Why:
[ADR-066](/adr/ADR-066-cordial-rosemary-runtime).

## What is checked

- The download's SHA-256 matches the release's `SHA256SUMS`. The checksum comes
  from the same release as the file, so this catches a damaged download and not
  somebody who can edit the release.
- The file is an ELF for your CPU, and the release's provenance bundle names this
  file with this digest.
- The file is made executable only after those pass.

<Warning>

The Sigstore signature chain in the provenance bundle is **not** verified, so
Cordial cannot yet show that GitHub Actions built the file from the
repository. Until it can, you are trusting the repository's owner and GitHub.
Why: [ADR-068](/adr/ADR-068-cordial-downloads-rosemary).

</Warning>

## If it does not start

- **"no Rosemary release published yet"**: the repository has no stable release.
  Install Rosemary yourself and put it on `PATH`, or set `CORDIAL_ROSEMARY`.
- **No network**: a copy Cordial already downloaded is used. With none, the
  download fails and names the address it could not reach.
- **"vkEnumeratePhysicalDevices failed" or "Could not get EGL display" in the
  Flatpak**: 0.36.2 and earlier did not show Rosemary the sandbox's graphics
  drivers. Later versions add their directories to `LD_LIBRARY_PATH`, after any
  you set.
- **FUSE**: the AppImage mounts itself and needs `/dev/fuse` and `libfuse.so.2`.
  Without them, or inside a Flatpak, Cordial sets `APPIMAGE_EXTRACT_AND_RUN=1`
  (unless you set it), so the AppImage unpacks into `$TMPDIR` on each start. That
  takes a few seconds and the unpacked size in temporary space; `/tmp` is
  usually in memory.

`cordial --doctor` lists which Rosemary was found.
`cordial --diagnostics` names the runtime and the macOS build, and **Report a
Problem → Save logs…** includes the client's own logs from the profile's prefix.

Rosemary is our fork of [microlift/rosemary](https://github.com/microlift/rosemary);
signed releases while GitHub Actions is off are tracked in
[rosemary#22](https://github.com/luohoa97/rosemary/issues/22) ([roadmap](https://github.com/luohoa97/cordial/blob/main/docs/ROADMAP.md)).

## Development control

With `CORDIAL_DEV_CONTROL=1` (which `just dev` sets) Cordial (rosemary) opens a
`devctl.sock` in its session directory. It answers `info`, which gives the
process id, so the MCP's `cordial_backtrace` and `cordial_debugger` can attach to
it. Screenshots, clicks and typing are refused by name: this runtime has no
Cordial frame or input path to read or drive. Pass `--socket <path>` to
`tools/cordial-mcp.py` to pick it, since it looks under `~/.local/share/cordial`
by default. Not tried against a running Rosemary yet.

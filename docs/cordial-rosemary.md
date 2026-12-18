# Cordial (rosemary)

<!-- description: Play Roblox's macOS client through Rosemary, which Cordial downloads and checks for you. -->
<!-- icon: apple -->

Cordial (rosemary) runs Roblox's macOS client on Rosemary, a program that loads
macOS programs on Linux. Choose it under **Settings, Runtime, Game runtime**; it
applies the next time you press Play. It is early: Settings greys out each
setting Cordial (rosemary) cannot use yet and says why. MangoHUD, shaders,
plugins and quit when you leave a game apply to it; none of that has been
watched working yet. Why: [ADR-071](adr/ADR-071-settings-apply-to-the-runtime-through-one-path.md).

## Where Rosemary comes from

<!-- steps -->

### Press Play

With Cordial (rosemary) chosen and no Rosemary present, Play opens the first-run
screen. Its download fetches Rosemary, then Roblox's macOS client, with a
progress bar and a cancel button.

### What Cordial uses

In this order: the file `CORDIAL_ROSEMARY` names, the copy Cordial downloaded,
then `rosemary` on `PATH`. If you set `CORDIAL_ROSEMARY` or already have Rosemary
on `PATH`, Cordial downloads nothing for it.

<!-- /steps -->

Cordial's copy is an AppImage from the
[luohoa97/rosemary](https://github.com/luohoa97/rosemary/releases) releases,
kept under `~/.local/share/cordial/rosemary/<version>/`. The newest stable release
for your CPU (x86_64 or aarch64) is fetched; the previous one is kept. It will not
replace a newer copy with an older release. `CORDIAL_ROSEMARY_REPO=owner/name`
points Cordial at a different repository.

## Updates

When Cordial's own copy is in use, Play checks the releases list at most once a
day, in the background, and installs a newer stable release with the same checks
as the first download. That Play still starts the copy you have; the next one
runs the update, and the previous version is kept. With no network, or if the
new release fails a check, nothing changes and the installed copy keeps
running. The Version page's download button makes the same check, with progress.
Set `CORDIAL_ROSEMARY_UPDATE=0` to turn it off. A Rosemary named by
`CORDIAL_ROSEMARY` or found on `PATH` is never updated.

Cordial has no screen that shows which Rosemary version is in use. The folder
name in the path `cordial --doctor` prints for Rosemary is the version.

## What is checked

- The download's SHA-256 matches the release's `SHA256SUMS`. The checksum comes
  from the same release as the file, so this catches a damaged download and not
  somebody who can edit the release.
- The file is an ELF for your CPU, and the release's provenance bundle names this
  file with this digest.
- The file is made executable only after those pass.

> [!WARNING]
> The Sigstore signature chain in the provenance bundle is **not** verified, so
> Cordial cannot yet show that GitHub Actions built the file from the
> repository. Until it can, you are trusting the repository's owner and GitHub.
> Why: [ADR-068](adr/ADR-068-cordial-downloads-rosemary.md).

## If it does not start

- **"no Rosemary release published yet"**: the repository has no stable release.
  Install Rosemary yourself and put it on `PATH`, or set `CORDIAL_ROSEMARY`.
- **No network**: a copy Cordial already downloaded is used. With none, the
  download fails and names the address it could not reach.
- **FUSE**: the AppImage mounts itself and needs `/dev/fuse` and `libfuse.so.2`.
  Without them, or inside a Flatpak, Cordial sets `APPIMAGE_EXTRACT_AND_RUN=1`
  (unless you set it), so the AppImage unpacks into `$TMPDIR` on each start. That
  takes a few seconds and the unpacked size in temporary space; `/tmp` is
  usually in memory.

`cordial --doctor` lists which Rosemary was found.

**Not measured:** none of this has run against a published release, because there
is none yet. It was exercised against fixtures only.

## FastFlags and frame rate limit

**Settings → FastFlags** and the frame rate limit apply to Cordial (rosemary).
At each launch Cordial writes your profile's `flags.json`, plus the frame rate
cap if you chose one, into the macOS client's `ClientAppSettings.json`. Cordial's
own Android tuning flags are not sent. A name the engine does not know is
ignored, as on Android. Two profiles started at once on the same build share
that file, so start one at a time if their flags differ.

## Asset overlays

The overlay directory (`~/.config/cordial/overlay`, or `CORDIAL_OVERLAY`) works
with Cordial (rosemary) as with Android: files under its `content/` and
`ExtraContent/` replace the same files in the client. Cordial starts the client
from a copy of its bundle built at each launch, so your downloaded build is
never changed and removing the overlay restores everything. Overlays added by
plugins are not applied under Rosemary yet.

## Development control

With `CORDIAL_DEV_CONTROL=1` (which `just dev` sets) Cordial (rosemary) opens a
`devctl.sock` in its session directory. It answers `info`, which gives the
process id, so the MCP's `cordial_backtrace` and `cordial_debugger` can attach to
it. Screenshots, clicks and typing are refused by name: this runtime has no
Cordial frame or input path to read or drive. Pass `--socket <path>` to
`tools/cordial-mcp.py` to pick it, since it looks under `~/.local/share/cordial`
by default. Not tried against a running Rosemary yet.

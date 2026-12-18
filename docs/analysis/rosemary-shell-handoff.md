# Rosemary: what the shell still needs

> **Stale as of 50d63ef.** Items 1 to 4 under "To build" (macOS Version section,
> `spawn_rosemary`, the Play branch, the Settings picker) are now built, and the
> Version section is a `PreferencesGroup` of rows, not an `AdwExpanderRow`. What
> is still missing is in `docs/analysis/rosemary-parity.md`.

For whoever builds `cordial-shell` and can run it. Written 2026-12-18 on a host
with no GTK dev packages, so none of the shell side below has been compiled
here. Everything under "Exists" is tested; the rest is a specification, not code.

## Exists (crates/cordial-update, crates/cordial-rosemary, PR #177)

- `cordial_update::mac::latest_player()` returns the current macOS build
  (`version`, `upload` key). `mac::install::install_player(root, &version,
  &cancel, &mut progress)` downloads, unpacks, verifies the main executable's
  signature chain and keeps `<root>/<upload>/RobloxPlayer.app`;
  `installed_app(root, upload)` and `kept(root)` read the store. Run live:
  166 MB, trusted, second call reuses it.
- Only the current build can be fetched; older ones are `version-hidden` in
  `DeployHistory.txt`. So the macOS Version list is "current, plus whatever is
  kept", and rolling back means keeping what was downloaded (ADR-066).
- `cordial-rosemary --app <RobloxPlayer.app> [--prefix D] --session-dir D
  --profile-dir D` serves `cordial.runtime/1` and supervises `rosemary run`.
  It declares every setting unsupported and publishes no events.

## To build, in this order

1. **A macOS section on the Version page** (`roblox_versions.rs`): an
   `AdwExpanderRow` per installed runtime, shown only when that runtime is
   detected (`rosemary` on `PATH` or `CORDIAL_ROSEMARY`). Rosemary's rows come
   from `mac::install::kept`, plus one "download the current build" row driven
   by `install_player` off the main thread with `download_progress`. Choose a
   store root under `$XDG_DATA_HOME/cordial/` (ADR-054), not the cache.
2. **`launch::spawn_rosemary`**: the same shape as `spawn` (piped output into
   `Tail`, `SessionDir::create`, `claim.hand_to`) running `cordial-rosemary`
   with the arguments above. Do not pass `--lib-dir`/`--apk`. The prefix
   defaults to `<profile>/rosemary/prefix`.
3. **The Play branch** in `window.rs` (`start_attempt` takes an Android
   `install::Build`; it needs a target that is either that or a kept `.app`).
   With no kept build, fail with a message pointing at the Version page, never a
   download inside the button.
4. **The picker**: a global `game_runtime` key in `ShellConfig` (not
   `vr_openxr_runtime`, which is OpenXR), an `AdwComboRow` in Settings, applied
   at the next Play. List only runtimes that are detected *and* launchable.
   Unknown values fall back to Android.

## Known problems to expect

- Roblox 0.751 crashes under Rosemary v0.5.0 on a missing Metal selector,
  `presentDrawable:afterMinimumDuration:`, reported from another session; a fix
  on Rosemary's side is in progress. Until it lands the runtime will start and
  the client will die.
- The Player executable is x86-64 only. An aarch64 host relies on Rosemary
  emulating it; unmeasured.
- Nothing has been run against a real account. Use a test account (AGENTS.md).

---
title: "ADR-071: Settings reach every runtime through one path, and say when they cannot"
---
**Status:** accepted, partly implemented, 2026-12-19. Launcher-level settings and
the greyed-out rows are built; the engine-level path (FastFlags, frame limit,
asset overlays) is not, and needs a macOS build to measure first.

## Context

Settings were ported to Cordial (rosemary) one at a time. By 0.35.1 almost none
had reached it: MangoHUD, vkBasalt, quit when you leave a game, GameMode and
plugin development were read only on the Android launch path, and the Settings
window said nothing about the rest, so a row could save a value and change
nothing. That is the stub that reports success.

## Decision

1. **Two kinds of setting, applied in two places.**
   - *Launcher-level*: what Cordial can do by setting the environment of the
     process it starts, or by reacting to events the runtime already publishes.
     Vulkan layers (MangoHUD, vkBasalt), quit when you leave a game, the
     plugin development folders. Applied by the shell (`apply_layers`,
     `apply_session_settings`, `apply_plugin_development` in `launch.rs`) for
     every runtime, and by `cordial-session` for anything it can do from events
     (quit on `game.left`). A new launcher-level setting is written once in that
     shared code and reaches Android and Cordial (rosemary) together.
   - *Engine-level*: what only the engine can act on (FastFlags, frame rate
     limit, present mode, controllers). Passed through `cordial.runtime/1`
     (`settings.set`, ADR-051), each runtime declaring per key whether it
     applies it live, at next launch, or not at all. Cordial (rosemary) declares
     all of them unsupported over the protocol; FastFlags, overlays and GameMode
     reach it by the launch-time route in the amendment below.
2. **A runtime that cannot honour a setting says so in Settings.** The rows are
   greyed out with a one-line reason, driven by the selected runtime
   (`rosemary_cannot` in `settings_table.rs`). Choosing the runtime on the Version
   page and in the Game runtime picker are the same switch, and the rest of
   Settings follows it. A setting is never silently ignored.
3. **Third-party runtimes** get the launcher-level settings without doing
   anything, provided they are started through `cordial-session`. For the
   engine-level ones they declare capabilities in the manifest and per-key
   `Applies` in the handshake, exactly as any runtime does; keys they do not
   declare are greyed out.
4. **Storage stays JSON.** `shell.json` and the per-profile files keep their
   format. TOML would allow comments, which nobody has asked for, and moving
   would need a one-way migration of every user's settings for no new
   capability. Revisit if hand-edited configuration becomes a use case.

## Consequences

- MangoHUD, vkBasalt, plugin development and quit-when-you-leave now apply to
  Cordial (rosemary). Not observed running; the layers are INFERRED to load in
  Rosemary's Vulkan instance, and quit-on-leave depends on the client's leave
  line reaching Rosemary's output (ADR-066 measurement 1).
- The grey-out reason is a field of the setting's entry in
  `cordial_shell::settings_table`, so a new setting cannot be added without
  answering it, and the row is found by its key (amendment 2026-12-22).
- Still not done: GameMode registration from the session, FastFlags and the
  frame limit (a staged `ClientAppSettings.json`), asset overlays (a staged
  bundle), and anything that needs Rosemary's window (controllers, text entry).
  Pointer acceleration and the background slowdown are passed as
  `CORDIAL_POINTER_ACCEL` and `CORDIAL_THROTTLE`, which the fork's host window
  reads; not yet watched working.

## Amendment 2026-12-19: FastFlags, asset overlays and GameMode

Rosemary ignored them because nothing on its path wrote them: the Android
runtime reads `flags.json` and the overlay in-process, and the launcher never
sent `flags.apply` or `assets.overlay.set` to a runtime that declared neither.
Now, at Play, `spawn_rosemary` lays them over a **per-profile hard-linked copy**
of the installed `.app` (`cordial_plugins::mac_stage`): the resolved flags
(plugin layers, then the user's) as `Contents/MacOS/ClientSettings/ClientAppSettings.json`,
and the user's overlay files under `content/` over `Contents/Resources/content`.
The shared build is never written, nothing Roblox shipped is patched, and
`CORDIAL_ROSEMARY_STAGE=0` turns it off. A failure plays the plain build and says so.

GameMode: `cordial-rosemary` registers its client with gamemoded over `gdbus`
and unregisters on exit. Controllers stay greyed: Rosemary passes every host
controller to Roblox, and the Android switch governs experimental support.

Observed on a laptop bundle (2026-12-19): the client **reads** the staged
`ClientAppSettings.json` (its log echoes the document) and reads assets from the
staged `content/` folder (`setAssetFolder` names it). It did **not** visibly act
on `FFlagDebugDisplayFPS` or `DFIntTaskSchedulerTargetFps`, most likely Roblox's
own flag allowlist, which Cordial does not and will not work around, so a flag
the client ignores is ignored on Android-parity terms. See the amendment of 2026-12-27
for the overlay and GameMode.

Not applied: any plugin overlay, whether a shipped
`overlay/` folder or one registered while a game runs, since staging takes only
the user's folder. `assets.override` answers with an error (2026-12-24; it used
to answer that it had registered). The frame rate limit
row was removed the same day (ADR-051).

## Amendment 2026-12-22: one entry per setting

The grey-out list matched rows by their visible title, so rewording a label
un-greyed its row in silence, and nothing tied it to ADR-044's classification or
to the variable names in `launch.rs`. All three are now one entry per
`shell.json` key in `cordial_shell::settings_table`: when it applies, the
variable it is passed in, and why Cordial (rosemary) cannot honour it. A
Settings row carries its key as its widget name.

Tests fail when a `ShellConfig` field has no entry, an entry marked unsupported
has no row (`tools/display-tests.sh`), a live entry is not a protocol key, two
entries share a variable, or the Android runtime's own next-launch list
disagrees. A setting that is not one variable is still written out in
`launch.rs`, and its entry says why.

The "Frame rate limit" reason went with the old list: that row was removed on
2026-12-19 (ADR-051), so it had matched nothing since.

## Amendment 2026-12-27: MangoHud is offered again

It does show on Cordial (rosemary): seen on Rosemary 0.5.32's sign-in page
([ADR-041](/adr/ADR-041-vkbasalt-post-processing)). The amendment below was wrong.

## Amendment 2026-12-24: MangoHud is greyed out (withdrawn)

MangoHud does not show on Cordial (rosemary), although the launcher sets its
variables there as for any runtime
([#274](https://github.com/luohoa97/cordial/issues/274)). Its row is greyed out
until it does, and "MangoHUD ... now apply" under Consequences is wrong for it.

## Amendment 2026-12-25: the Frame rate row is greyed out

The row came back on 2026-12-24 as a view of `DFIntTaskSchedulerTargetFps`, and
did not grey out for Cordial (rosemary), because it is not a `shell.json` key and
so is not in `settings_table`. Its reason sits in `settings/frame_rate.rs`.

Measured on macOS build 0.751.0.7511605 with Rosemary 0.5.32, signed out on the
landing page in a hidden KWin, one 32 s run each, counting `wl_surface.commit`:
60 a second with no flag, with 30 and with 15. The client's log echoed the flag
in both runs that had it. Not measured in a game, or for a value above 60.

## Reopen when

A measurement shows a layer is not loaded by Rosemary, the client's leave line
is only in a file, or a third-party runtime wants a launcher-level setting that
cannot be applied from the environment.

## Amendment 2026-12-27: overlays and GameMode on Rosemary, checked

Signed out on the landing page, macOS build version-946bb971ab374656, Rosemary 0.5.32,
in a hidden KWin:

- **Overlays work.** With another font at `content/fonts/BuilderSans-*.otf` in the
  user's overlay folder, the page's buttons and links are drawn in that font; without
  the files they are not. One start each, through the launcher.
- **GameMode works outside a Flatpak.** gamemoded 1.8.2 with `pin_cores=0-3` listed
  the client while it ran and not after, and the client and the processes it started
  were on CPUs 0 to 3.
- **In a sandbox only the portal is asked.** The fallback to gamemoded directly is
  gone. In a stand-in Flatpak (its own PID namespace and a `/.flatpak-info`) with a
  portal that refused, the fallback registered sandbox pid 25, and gamemoded limited an
  unrelated host process with that number while the log claimed success. With the
  portal working, xdg-desktop-portal 1.22.2 mapped the pid and the client itself was
  registered. The real Flatpak has not been tried.

No FastFlag with a visible effect on this runtime is known yet. `DFFlagDisableDPIScale`
was read and changed nothing on the landing page at 200% scale.

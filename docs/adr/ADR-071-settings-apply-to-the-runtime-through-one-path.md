# ADR-071: Settings reach every runtime through one path, and say when they cannot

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
     all of them unsupported today.
2. **A runtime that cannot honour a setting says so in Settings.** The rows are
   greyed out with a one-line reason, driven by the selected runtime
   (`ROSEMARY_UNSUPPORTED` in `settings.rs`). Choosing the runtime on the Version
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
- The grey-out list is a table of titles in `settings.rs`, which is easy to
  forget when a row is added. A row whose runtime support changes must be moved
  in or out of it in the same change.
- FastFlags and the frame rate row reach the macOS client through
  `Contents/MacOS/ClientSettings/ClientAppSettings.json` in the bundle, written
  at each launch (`rosemary_flags.rs`). Measured 2026-12-19 on 0.751.0: the
  engine logged `LoadClientSettingsFromLocal` with `{"FLogGraphics":"6"}` and
  the log carried 524 `FLog::Graphics` lines, against 33 without the file. Only
  the profile's `flags.json` and the frame row are staged; Cordial's built-in
  Android flag set is not. The bundle is shared between profiles on one build,
  so two profiles launched together can read each other's file (INFERRED).
- The user's asset overlay reaches the macOS client by starting it from a
  staged bundle (`rosemary_overlay.rs`): every file of the real bundle
  hard-linked, the overlay's `content/` and `ExtraContent/` written over it.
  The client logs the folder it reads (`setAssetFolder`), which is what is
  measured; that it uses the overlaid file is INFERRED. Plugin overlays are
  registered after the game starts and are not applied under Rosemary.
- Feral GameMode is registered by the launcher for the process it started
  (`register_gamemode` in `launch.rs`), since the macOS client cannot register
  itself. Whether the daemon accepts the pid under Flatpak is INFERRED; the
  launch prints the outcome.
- Still not done: audio device, and anything that needs Rosemary's window (pointer
  acceleration, background slowdown, controllers, text entry, recording).

## Reopen when

A measurement shows a layer is not loaded by Rosemary, the client's leave line
is only in a file, or a third-party runtime wants a launcher-level setting that
cannot be applied from the environment.

---
title: "ADR-073: Roblox's &quot;launch on login&quot; starts Cordial"
---
**Status:** accepted, 2026-12-19.
**Related:** [ADR-066](/adr/ADR-066-cordial-rosemary-runtime), [ADR-070](/adr/ADR-070-a-session-wrapper-owns-the-game-not-the-launcher-window), [ADR-071](/adr/ADR-071-settings-apply-to-the-runtime-through-one-path)

## What the client does

**Measured on the laptop, 2026-12-19 (supersedes the first paragraph below):**
Settings > Device Preferences > "Launch at login" drives
`com.roblox.RobloxPlayer`, the app itself through `+mainAppService`, and
"Show in menu bar" registers nothing. Both identifiers are acted on.

Observed in the strings of the macOS Player `0.751.0.7511587` (not
disassembled): its login item is the bundled menu bar helper,
`com.roblox.RobloxPlayer.MenuBar`, registered with
`+[SMAppService loginItemServiceWithIdentifier:]` and then
`registerAndReturnError:`, `unregisterAndReturnError:` and `status`. It is a
tray helper that opens `roblox://` links. It does not start the game.

## Decision

1. The Rosemary fork implements `SMAppService` login items (`crates/servicemanagement`).
   State is a marker file per identifier in the guest's home, so `status` reads
   back what `register` did. A change is also printed as
   `rosemary-login-item: <enabled|disabled> <id>`.
2. `cordial-rosemary` already reads the client's output for `game.joined`. It
   now also reads that line, for Roblox's own identifiers only, and calls
   `cordial-autostart`.
3. `cordial-autostart` is runtime-agnostic and starts **Cordial**, never a
   runtime, so settings, plugins and the session wrapper apply: an XDG autostart
   entry (`io.github.luohoa97.Cordial.desktop`) for a packaged install or an
   AppImage, the Background portal for a Flatpak.

## Consequences

- Turning the setting on opens Cordial's launcher at login. The macOS item opens
  a tray helper, and Cordial has no tray, so this is the nearest thing and not
  the same thing. It never joins a game.
- Nothing reconciles the entry if the user deletes it by hand: the game will
  still say "on". Turning it off and on again rewrites it.
- **INFERRED:** that the macOS client's settings page reaches these selectors on
  this build, and that the Background portal request does what it documents.
  Neither was run from the cloud container this was written in.

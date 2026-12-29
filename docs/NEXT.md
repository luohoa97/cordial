# Where to start

What is open, as of 2026-12-28. Bugs and requests are on the
[issue tracker](https://github.com/luohoa97/cordial/issues), which is the current list;
what works is in [status.md](status.md). Before theorising, read [AGENTS.md](../AGENTS.md):
grep `traces/` first and read the engine's own log.

## Open

- [Gamepad types](analysis/log-platform.md#open-the-gamepad-ordinal-probe-ran-the-pre-login-shell-is-not-a-readout-of-gamepadtype-2026-08-30): only `gamepadType` 1 (PlayStation) is known; the other values are not.
- [Canvas lags a resize](analysis/log-window-graphics.md#1b-the-canvas-lags-the-window-for-a-frame-after-a-resize): after a resize the engine's old frame is shown stretched until it draws at the new size.
- [Plain host build has no web view](analysis/log-platform.md#open-two-build-shape-traps-that-cost-a-session-each-2026-08-30): `just build` on the host leaves out the `webview` feature, so web windows open in the browser.

## Unconfirmed

Reading the code did not settle these: each needs a run, an account or hardware. Some may be fixed.

- [Black canvas on TextBox focus in an experience](analysis/log-text-entry.md#open-the-canvas-goes-black-when-a-textbox-focuses-in-an-experience): not rechecked in an experience since the grey screens of [#53](https://github.com/luohoa97/cordial/issues/53) were fixed ([ADR-047](adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame.md), [ADR-056](adr/ADR-056-the-host-window-keeps-one-pixel-the-engine-does-not-cover.md)).
- [Fullscreen position and size](analysis/log-window-graphics.md#1e-fullscreen-moves-the-canvas-through-two-wrong-position-size-pairings): since `9827d65d` Roblox is resized once per change, not rechecked for a wrong position; [#126](https://github.com/luohoa97/cordial/issues/126) did not reproduce and was closed for lack of a reply.
- [Wayland protocol error](analysis/log-window-graphics.md#1c-a-wayland-protocol-error-killed-a-signed-in-session-reproduced-logged-out-and-the-timer-turns-out-to-be-mesas): Mesa's commit timer on the engine's surface, seen signed in and out; cause unknown, and the next one logs a `[wayland]` line.
- [Editor font](analysis/log-text-entry.md#open-the-editor-draws-one-font-per-process-and-only-the-slot-is-left-2026-08-27): the slot is `INFERRED`; the slanted chat font of [#94](https://github.com/luohoa97/cordial/issues/94), closed for lack of a reply, needs the `editor font: id` line from a saved log.
- [Editor alignment](analysis/log-text-entry.md#fixed-x-axis-unverified-end-to-end-y-axis-2026-08-30): Right, centred, Top and Bottom boxes have never been checked on screen.
- ["Text box isn't centred"](analysis/log-text-entry.md#open-the-text-box-isnt-centred-does-not-reproduce-anywhere-this-session-could-reach-2026-08-30): did not reproduce signed out.
- [`CaptureFocus()` gives no editor](analysis/log-text-entry.md#open-programmatic-capturefocus-is-not-a-cordial-side-click-gate-the-specimen-game-does-not-use-textbox-2026-09-28): no click gate found on Cordial's side.
- [Window corners bleed through](analysis/log-window-graphics.md#open-the-corners-bleed-through-and-it-is-the-opaque-region-again-2026-08-28): the opaque region has left the corners out since `a1e87be6`; never checked on a screen.
- [Camera sensitivity saved negative](analysis/log-platform.md#open-a-camera-sensitivity-driven-negative-and-persisted-2026-08-30): recovery is known, the cause is not; the suspected wheel overshoot is fixed for KDE (`9430eec4`), not tried on the slider.
- [Held mouse buttons across pointer locks](analysis/log-platform.md#pending-in-game-verification-held-mouse-buttons-across-toplevel-locks-2026-10-07): fix not yet checked in a game.
- [Crash when relaunching right after a kill](analysis/log-startup.md#122-overlapping-home-tiles-are-a-decimal-comma-reaching-the-engine-2026-11-09): cause found and removed 2026-12-23, but only reproduced with the gap stretched.
- [`teardown` can hang](analysis/log-startup.md#0a-what-2026-08-23-settled-and-what-it-retracted): bounded at 10 s since `a091a963`, but [one 47-minute hang](analysis/nvidia-support.md#reports-from-nvidia-users-of-cordial-itself) had no watchdog thread.
- [AppImage web view](analysis/log-platform.md#open-the-appimages-base-moved-and-its-closure-is-now-computed-measured-2026-09-13): probably fails on Ubuntu 24.04 (`INFERRED`), and HTTPS can on a Fedora upgraded to 44; signing in from a built image is untried.

## The record

Everything this file used to hold, including what was ruled out. Grep it before
re-testing a theory.

| File | Holds |
|---|---|
| [Startup, freezes and loading](analysis/log-startup.md) | §0, §0a, §0b, #92 |
| [Text entry and the editor](analysis/log-text-entry.md) | §1 |
| [Window, graphics and frame rate](analysis/log-window-graphics.md) | §1a to §1e, §2a |
| [Platform: input, audio, plugins, packaging](analysis/log-platform.md) | §2 to §5 except §2a |
| [How to work on this, as first written](analysis/working-notes.md) | debugging facts, measuring, the capture's limits, Sober, branches |

The signed-in startup freeze ([#92](https://github.com/luohoa97/cordial/issues/92)) is
closed: since 0.34.0 the late settings call waits for the first render step
([ADR-065](adr/ADR-065-the-late-post-waits-for-the-first-render-step.md)). Measured on one
machine and one Roblox build.

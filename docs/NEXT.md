# Where to start

What is open, as of 2026-12-30. Bugs and requests are on the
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
- [AppImage web view](adr/ADR-032-appimage-build-base-moves-to-ubuntu-24-04.md): web windows do not open on a stock Ubuntu 24.04 or newer desktop, where the `.deb`'s can ([ADR-108](adr/ADR-108-an-apparmor-profile-in-the-deb.md)); HTTPS can fail on a Fedora upgraded to 44, and signing in from a built image is untried.
- Older threads that were never re-checked (fullscreen content offset, wrong textures and fonts, Shift+F5, the client-integrity warning): [analysis/handover.md](analysis/handover.md#open-threads-with-what-is-actually-known).

## Left from the mocktail audit

Recorded as open and not re-checked in a running client. The audit, with what was
done and ruled out, is in
[analysis/mocktail-backlog.md](analysis/mocktail-backlog.md).

- T2: `FStringGraphicsVulkanShaderMTDenyPattern` is not applied ([ADR-046](adr/ADR-046-nvidia-is-gated-on-the-vendor-id.md)).
- T4: ANGLE fallback, deferred until some hardware needs it.
- Camera: the engine's `CameraManager` calls are unanswered.
- U2: a new Roblox build is not validated before adoption. Older builds are kept and a profile can pin one ([ADR-054](adr/ADR-054-cordial-owns-its-roblox-builds.md)), but Cordial does not fall back by itself when the newest fails to launch.
- C1: a rejected login cookie may still fall back to guest silently.
- C2: the engine's requested thread stack size goes to glibc as it is, and glibc takes static TLS out of it (`INFERRED` from mocktail's fix, not reproduced).
- I2: camera sensitivity spikes through a full turn, then settles.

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

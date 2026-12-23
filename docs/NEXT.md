# Where to start

What is open, as of 2026-12-22. Bugs and requests are on the
[issue tracker](https://github.com/luohoa97/cordial/issues), which is the current list;
what works is in [status.md](status.md). Before theorising, read [AGENTS.md](../AGENTS.md):
grep `traces/` first and read the engine's own log.

## Open

- [Gamepad types](analysis/log-platform.md#open-the-gamepad-ordinal-probe-ran-the-pre-login-shell-is-not-a-readout-of-gamepadtype-2026-08-30): only `gamepadType` 1 (PlayStation) is known; the other values are not.
- [Two plugin hosts](analysis/log-platform.md#the-plugin-surface-has-two-hosts-and-the-tests-are-on-the-wrong-one-2026-08-28): tests exercise `Session` in `cordial-plugins/src/host.rs`, which the client does not use.
- [Canvas lags a resize](analysis/log-window-graphics.md#1b-the-canvas-lags-the-window-for-a-frame-after-a-resize): the canvas is behind the window for a frame ([#266](https://github.com/luohoa97/cordial/issues/266) may be this).

## Unconfirmed

Recorded as open and not checked since. Some may be fixed.

- [Black canvas on TextBox focus in an experience](analysis/log-text-entry.md#open-the-canvas-goes-black-when-a-textbox-focuses-in-an-experience): mitigated behind a switch, never checked against the live bug.
- [Fullscreen position and size](analysis/log-window-graphics.md#1e-fullscreen-moves-the-canvas-through-two-wrong-position-size-pairings): two wrong pairings on the way in and out ([#126](https://github.com/luohoa97/cordial/issues/126) may be this).
- [Wayland protocol error](analysis/log-window-graphics.md#1c-a-wayland-protocol-error-killed-a-signed-in-session-reproduced-logged-out-and-the-timer-turns-out-to-be-mesas): killed one signed-in session.
- [Editor font](analysis/log-text-entry.md#open-the-editor-draws-one-font-per-process-and-only-the-slot-is-left-2026-08-27): which constructor slot holds the font id needs one capture.
- [Editor vertical alignment](analysis/log-text-entry.md#fixed-x-axis-unverified-end-to-end-y-axis-2026-08-30): the Y axis fix is unverified end to end.
- ["Text box isn't centred"](analysis/log-text-entry.md#open-the-text-box-isnt-centred-does-not-reproduce-anywhere-this-session-could-reach-2026-08-30): did not reproduce.
- [`CaptureFocus()` gives no editor](analysis/log-text-entry.md#open-programmatic-capturefocus-is-not-a-cordial-side-click-gate-the-specimen-game-does-not-use-textbox-2026-09-28): no click gate found on Cordial's side.
- [Window corners bleed through](analysis/log-window-graphics.md#open-the-corners-bleed-through-and-it-is-the-opaque-region-again-2026-08-28): the opaque region again.
- [Camera sensitivity saved negative](analysis/log-platform.md#open-a-camera-sensitivity-driven-negative-and-persisted-2026-08-30): recovery is known, the cause is not.
- [Held mouse buttons across pointer locks](analysis/log-platform.md#pending-in-game-verification-held-mouse-buttons-across-toplevel-locks-2026-10-07): fix not yet checked in a game.
- [Fullscreen under nested weston](analysis/log-window-graphics.md#open-docsadradr-019s-nested-weston-fullscreen-claim-did-not-reproduce-headless-2026-09-28): ADR-019's claim did not reproduce headless.
- [Crash when relaunching right after a kill](analysis/log-startup.md#122-overlapping-home-tiles-are-a-decimal-comma-reaching-the-engine-2026-11-09): cause found and removed 2026-12-23, but only reproduced with the gap stretched.
- [`teardown` can hang](analysis/log-startup.md#0a-what-2026-08-23-settled-and-what-it-retracted): a client can sit in it indefinitely.
- [Join on private servers](analysis/log-platform.md#2d-issue-4034-join-in-the-servers-list-default-fix): never tested.
- [AppImage base and closure](analysis/log-platform.md#open-the-appimages-base-moved-and-its-closure-is-now-computed-measured-2026-09-13): measured 2026-09-13; what is left is not recorded.
- [Two build-shape traps](analysis/log-platform.md#open-two-build-shape-traps-that-cost-a-session-each-2026-08-30): built-in plugins missing under `just dev --in toolbox`; the plain host build has no web view.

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

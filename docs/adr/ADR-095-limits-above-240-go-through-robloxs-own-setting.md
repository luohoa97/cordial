# ADR-095: Frame rate limits above 240 go through Roblox's own setting

**Status:** accepted
**Date:** 2026-12-27
**Issue:** #101
**Related:** [ADR-001](ADR-001-in-process-hooking.md), [ADR-051](ADR-051-overrides-are-reapplied-after-the-engines-refresh.md)
**User page:** [`docs/fastflags.md`](../fastflags.md#raise-the-frame-rate)

## Context

Roblox treats `DFIntTaskSchedulerTargetFps`, the flag behind the Frame rate row, as at most 240. Sober passes 240 with the same engine by raising `FramerateCap` in Roblox's own preferences file, `GlobalBasicSettings_13.xml` ([#101](https://github.com/luohoa97/cordial/issues/101)). In Cordial that value did nothing, because the engine follows it only with `FFlagGameBasicSettingsFramerateCap5` on, and an override without the `5` is ignored without a word.

## Decision

1. **A limit above 240 is written to `FramerateCap` at launch**, before the engine reads the file. The switch goes on and the target flag is sent as 0, since any other target wins over the file.
2. **240 and below keep using the flag**, which a running game follows.
3. **Only that one value is edited.** A file in another shape is left alone, the limit stays at 240 and the log says so.
4. **When the limit is 240 or less again, a `FramerateCap` above 240 goes back to -1**, the value of a profile nobody has set it in. Lower values may be the player's own.
5. **At most 1000**, the highest tried. The Frame rate row offers it, and any other number through **Custom…**.
6. **Whoever sets the switch in their own flags is left to it**: Cordial then touches neither the file nor the target.

## Limits

- The engine reads both at startup. A client started with a limit above 240 follows a later one of 240 or less, but going higher takes a new launch. So does going back to Automatic on a display of 60 Hz or less, where Automatic sends no target. On a faster display it sends the display's rate, which the client should follow (`INFERRED`, not run).
- **Automatic still stops at 240 on a faster monitor**: the refresh rate is not known yet when the file has to be written.
- If Roblox raises the number in the switch's name, limits above 240 stop working until Cordial follows.
- **The avatar's fade breaks at very high rates**, see [below](#update-2026-12-29-zoom-input-holds-frames-to-480-a-second).

## Measured

Roblox 2.749.0.1427, signed out, in a small hidden window on an RX 6800 XT, Frame pacing on Immediate, with constant mouse movement. Frames presented a second:

| Limit | Before | After |
|---|---|---|
| 360 | 240 | 356 |
| 480 | - | 456 |
| 1000, set by hand | 240 | 767 to 809 |
| 240 | 240 | 240 |
| Automatic, on 60 Hz, right after 360 | - | 60 |

Not tried: a game, a signed-in client, or a monitor above 240 Hz.

## Update, 2026-12-28: Roblox's own setting is shown

**Maximum Frame Rate** is in Roblox's in-game settings under Sober and was not under Cordial. The same switch decides it (`INFERRED` that Sober turns it on: it follows `FramerateCap`, which needs it). The menu adds the row when the engine reports the feature `GameBasicSettingsFramerateCap` and VR is off; the platform, the refresh rate and the current limit are not looked at. Roblox's published settings turn `FFlagGameBasicSettingsFramerateCap5` on for Windows, macOS and iOS and leave it out for Android.

1. **The switch is one of Cordial's own flags**, for the phone build only. A user's or plugin's value beats it. In VR it is still sent with a limit above 240.
2. **On Automatic, a rate saved by Roblox's setting is left in charge**: the display-refresh target becomes 0, since any other target wins over the file. A saved rate above 240 is Cordial's own and does not count. With the switch off the engine ignores the file, so the display's rate is sent.
3. **A number in the Frame rate row, or from a plugin, still wins.**

`MEASURED` on 2.749.0.1427, signed out, hidden 60 Hz KWin, input at 60 a second. The engine's answer for the feature was 0 without the switch and 1 with it. Presents a second in the first six-second window, one run each:

| Switch | `FramerateCap` | Target | Presents |
|---|---|---|---|
| off | 120 | none | 60 |
| on | 120 | none | 120 |
| on | 120 | 60 | 60 |
| on | 60 | 240 | 240 |

`INFERRED`: that the row then appears in a game, and that a change made there holds in a running game past the two-minute settings refresh when Automatic had sent a target at launch.

## Update, 2026-12-29: zoom input holds frames to 480 a second

After zooming out of first person at a high rate, the avatar stayed see-through. `INFERRED`: Roblox's fade moves too little in so short a frame; its code was not read, and Cordial may not change it ([ADR-001](ADR-001-in-process-hooking.md)).

`MEASURED` on 2.749.0.1427, small hidden window, RX 6800 XT, judged by eye from screenshots:

| Presents a second | See-through after zooming out |
|---|---|
| 240 | 0 of 5 |
| 360 | 0 of 5 |
| 480 | 0 of 9 |
| 600 | 0 of 5 |
| 800 | 5 of 5, solid again about 8 s later |
| 1000 | 5 of 5 |

For 0.6 s after a vertical scroll, or while I or O is held and 0.6 s after, a present that comes early is held until 1/480 s after the last one. 480 and not 600, which may have passed only through jitter in the frame time (`INFERRED`). The limit is not looked up: frames at 480 or less are already that far apart, and Roblox's own setting can change it in a game unseen by Cordial.

`MEASURED` in the same window at about 1000 presents a second, with `CORDIAL_NO_ZOOM_PACING=1` as the control:

| | See-through after zooming out | Presents a second while zooming |
|---|---|---|
| Held, wheel | 0 of 5 | 457 to 481 |
| Held, I and O | 0 of 3 | 441 to 481 |
| Control, wheel | 5 of 5 | 979 to 1003 |

The full rate was back 0.70 to 0.85 s after the last input. Typing i and o in a TextBox held nothing. Not covered: a camera moved by the game or pushed in by a wall, pinch zoom, and a gamepad's zoom button. Not run: the OpenGL ES path.

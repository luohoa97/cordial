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

- The engine reads both at startup. A client started with a limit above 240 follows a later one of 240 or less, but going higher, or back to Automatic, takes a new launch.
- **Automatic still stops at 240 on a faster monitor**: the refresh rate is not known yet when the file has to be written.
- If Roblox raises the number in the switch's name, limits above 240 stop working until Cordial follows.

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

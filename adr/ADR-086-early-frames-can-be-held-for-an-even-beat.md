---
title: "ADR-086: Early frames can be held for an even beat, off by default"
---
**Status:** accepted, 2026-12-28. Measured in three games.
**Related:** [#334](https://github.com/luohoa97/cordial/issues/334), [ADR-044](/adr/ADR-044-settings-reach-a-running-game) (present mode, the other frame pacing control)

## Decision

`CORDIAL_FRAME_SPACING=<ms>` (0 to 8, unset is off) makes `vkQueuePresentKHR`
follow the beat of the engine's frames and hold one that is ready early until its
slot (`android/frame_spacing.rs`). A frame is never held longer than the value or
a quarter of a frame, whichever is less, and one that is late goes at once.

It is an environment variable and not a setting. It becomes a setting only if
somebody can see the difference in a game.

## Why

In the comparison in #334, Quadra's frames were far more even than Cordial's or
Sober's under the same 60 fps limit, and its Metal layer holds early frames. That
the hold is the reason is `INFERRED`.

## Measured

2.749.0.1427, RX 6800 XT, a 60 fps limit. "Change" is the mean difference between
one frame time and the next.

**In a game**, on a real KDE desktop at 180 Hz, with a test build that switched the
hold off and on every 20 seconds in one session, with somebody playing. Medians of
5 stretches off and 4 on, timed where Cordial presents:

| | Off | 4 ms |
|---|---|---|
| Change | 2.68 ms (2.51 to 3.47) | 0.55 ms (0.24 to 0.63) |
| Frame rate | 59.6 fps | 59.9 fps |
| 99th percentile frame time | 28.0 ms | 20.4 ms |
| Frames over 25 ms in 19 s | 19 (1 to 25) | 7 (0 to 11) |
| Mean delay added | 0 | 2.6 ms |

**In two more games** (2026-12-28), signed in, a hidden KWin at 60 Hz, 1184x624, the
same switching build, a script moving the mouse (and flying Phantom Forces' free
camera). Medians of the 20-second stretches, with the range where it matters:

| | Voxel Wars lobby, off (8) | 4 ms (9) | Phantom Forces, off (5) | 4 ms (6) |
|---|---|---|---|---|
| Change | 2.20 ms (1.59 to 2.94) | 0.22 ms (0.17 to 0.32) | 0.89 ms (0.60 to 1.37) | 0.21 ms (0.12 to 0.31) |
| Frame rate | 60.0 fps | 60.0 fps | 60.0 fps | 60.0 fps |
| 99th percentile frame time | 21.2 ms | 18.2 ms | 19.4 ms | 18.0 ms |
| Frames over 25 ms | 2.5 (0 to 5) | 1 (0 to 30) | 1 (0 to 2) | 2 (0 to 3) |
| Mean delay added | 0 | 2.5 ms | 0 | 2.3 ms |

The 30 are one stretch at 57.5 fps, the others had at most 1; why is not known.
Stretches during a build on the same PC are left out.

So the first three conditions of #334 hold: the change drops, the frame rate does
not, and there are no more late frames. Whether anybody can see it is still open,
which is why it stays an environment variable.

**Replay** of three recorded Phantom Forces runs, a calculation in which the engine
cannot react to being held: change 1.17 to 0.17 ms, 99th percentile 19.9 to 17.9 ms,
mean delay 2.2 ms, longest 4.0 ms. Freezes stay: frames over 25 ms went from 8.1 to
7.3 a minute.

- One session a game. The frames over 25 ms vary too much to rely on.
- **Not measured:** a variable refresh rate screen, a limit above 60 fps, and
  whether anybody can see it.
- The beat has to be measured again all the time. The first version kept its
  estimate while it was within 3%, and one 0.2% short made every frame look late,
  so almost none was held: 0.09 ms on average, against 1.96 ms once fixed.

## What was not done

- **A separate thread for the wait**, as #334 suggested and Rosemary has. Vulkan
  requires the queue and swapchain to be used by one thread at a time, so every
  submit, acquire and wait-idle would need a lock against that thread. The cost of
  waiting on the engine's own thread is that an engine with no time to spare is
  slowed, by at most half the hold a frame: 8 to 10% in a simulation.
- **"Previous frame plus one interval".** Small delays then add up and lower the
  frame rate, as #334 says of another client.
- **`VK_EXT_present_timing`**, which would let the driver do this. Mesa 26.3 has the
  extension, but KWin 6.8 does not offer the Wayland protocol
  (`wp_commit_timing_manager_v1`) for it. That it needs that protocol is `INFERRED`.

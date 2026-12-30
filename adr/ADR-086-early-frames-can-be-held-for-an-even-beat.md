---
title: "ADR-086: Early frames can be held for an even beat, off by default"
---
**Status:** accepted, 2026-12-28. Measured in three games, and its cost below the frame limit on 2026-12-30.
**Related:** [#334](https://github.com/luohoa97/cordial/issues/334), [ADR-044](/adr/ADR-044-settings-reach-a-running-game) (present mode, the other frame pacing control)

## Decision

`CORDIAL_FRAME_SPACING=<ms>` (0 to 8, unset is off) makes `vkQueuePresentKHR`
follow the beat of the engine's frames and hold one that is ready early until its
slot (`android/frame_spacing.rs`). A frame is never held longer than the value or
a quarter of a frame, whichever is less, and one that is late goes at once.

It is an environment variable and not a setting. It becomes a setting only if
somebody can see the difference in a game. **It must not simply be turned on for
everyone:** a game the processor holds below its frame limit loses 7 to 17% of its
frame rate ([below](#cost-when-the-game-does-not-reach-its-limit)).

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
- **Not measured:** a variable refresh rate screen, and whether anybody can see it.
- The beat has to be measured again all the time. The first version kept its
  estimate while it was within 3%, and one 0.2% short made every frame look late,
  so almost none was held: 0.09 ms on average, against 1.96 ms once fixed.

### Cost when the game does not reach its limit

2026-12-30, RX 6800 XT, 4 ms, signed in, a hidden KWin, the hold switched off and on
in one client in random order. The rule was fixed before the first run: a loss over
2% with the whole 95% interval below zero, in any scene, means not on for everyone.

| Scene, session | Limit | Off | On | Change (95% interval) |
|---|---|---|---|---|
| Graphics card at 99%, 1 | 1000 | 957.3 fps | 957.1 fps | -0.35% (-1.10 to +0.41) |
| Graphics card at 99%, 2 | 1000 | 943.0 | 942.5 | -0.15% (-0.47 to +0.18) |
| Processor limited, Phantom Forces menu, 1 | 1000 | 869.1 | 721.4 | **-16.83%** (-17.81 to -15.84) |
| Processor limited, Phantom Forces menu, 2 | 1000 | 875.9 | 732.8 | **-16.52%** (-17.43 to -15.61) |
| Just under the limit, The Mystery of Duvall Drive, 1 | 186 | 181.0 | 166.1 | **-7.06%** (-10.06 to -3.96) |
| Just under the limit, The Mystery of Duvall Drive, 2 | 97 | 93.8 | 82.6 | **-12.63%** (-13.60 to -11.65) |

12 pairs of stretches a session in the first four, 14 and 13 in the last two. The
99th percentile frame time did not improve in the four processor-limited sessions.

Reaching the limit is not enough to be free of it. With the limit at 173, which the
same game only just held, the loss was 3.27% (1.28 to 5.23). With time to spare at a
limit of 186 there was none (+0.15%, -1.57 to +1.89) and the 99th percentile fell
6.8%, but those nine pairs were picked afterwards, when the other players had moved
to a lighter place.

So an automatic version would have to hold frames only while the engine has time to
spare. That this keeps the gain is `INFERRED`: no build does it.

## What was not done

- **A separate thread for the wait**, as #334 suggested and Rosemary has. Vulkan
  requires the queue and swapchain to be used by one thread at a time, so every
  submit, acquire and wait-idle would need a lock against that thread. The cost of
  waiting on the engine's own thread is that an engine with no time to spare is
  slowed: 8 to 10% in a simulation, 7 to 17% measured above.
- **"Previous frame plus one interval".** Small delays then add up and lower the
  frame rate, as #334 says of another client.
- **`VK_EXT_present_timing`**, which would let the driver do this. Mesa 26.3 has the
  extension, but KWin 6.8 does not offer the Wayland protocol
  (`wp_commit_timing_manager_v1`) for it. That it needs that protocol is `INFERRED`.

---
title: "ADR-086: Early frames are held for an even beat while there is time to spare"
---
**Status:** accepted, 2026-12-28. Automatic and on by default since 2026-12-30; before that it was off unless asked for.
**Related:** [#334](https://github.com/luohoa97/cordial/issues/334), [ADR-044](/adr/ADR-044-settings-reach-a-running-game) (present mode, the other frame pacing control)

## Decision

`vkQueuePresentKHR` follows the beat of the engine's frames and holds one that is
ready early until its slot (`android/frame_spacing.rs`). A frame is never held
longer than 4 ms or a quarter of a frame, whichever is less, and one that is late
goes at once.

Frames are held **only while the engine has time to spare**, decided once a second:

- **Time to spare** is what is left of a second after the time the presenting thread
  worked, waited for a processor (both from `/proc/thread-self/schedstat`) or was
  blocked in a Vulkan acquire, fence wait or present. The frame limit need not be
  known.
- Holding starts when that is over one and a half times the longest hold, so 36% of
  the time at 60 fps and 38% above 62 fps. It stops below one time, 24 or 25%. No
  hold is longer than that, so our own hold never counts as time to spare.
- It also stops, for ten seconds, if the beat gets 2% longer than it was without
  holding. That is for a game whose other threads are the limit: the presenting
  thread then waits for them and looks idle. The beat leaves out hitches, so one
  slow frame does not stop it.
- A gap of 100 ms or more stops it until the next decision.

`CORDIAL_FRAME_SPACING=0` turns it off. A number up to 8 holds for up to that many
milliseconds whatever it costs, which is what the variable did before. The
**Frame spacing** switch in Settings, on by default, passes `0` when off; a variable
the launcher was started with wins.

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
not, and there are no more late frames. Whether anybody can see it is still open.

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

So frames are held only while the engine has time to spare.

### Automatic mode

2026-12-30, same PC and method, held against never held in one client in random
order. Another game client was using 1 to 2.8 cores and some of the graphics card
the whole time, in both halves alike, so the rates are lower and the intervals wider
than above. 12 pairs a row, except 8 for the control and 6 at 240.

| Scene | Limit | Never held | Automatic | Frame rate (95% interval) | 99th percentile | Held in |
|---|---|---|---|---|---|---|
| Processor limited, Phantom Forces menu, 1 (a) | 1000 | 618.3 fps | 610.2 fps | -0.81% (-3.58 to +2.05) | no change | 0 of 192 s |
| Processor limited, Phantom Forces menu, 2 | 1000 | 590.7 | 589.3 | -1.36% (-5.01 to +2.44) | no change | 0 of 191 |
| The same, always held (control) | 1000 | 674.3 | 580.2 | **-12.89%** (-17.35 to -8.18) | no change | all |
| Graphics card at 99% | 1000 | 837.7 | 838.0 | -0.60% (-1.91 to +0.72) | no change | 0 of 188 |
| Near the edge, Phantom Forces menu | 400 | 395.3 | 396.6 | +0.48% (-0.19 to +1.15) | no change | 12 of 191 |
| Time to spare, Phantom Forces menu (a) | 60 | 60.0 | 60.0 | 0.00% (-0.05 to +0.05) | 19.3 to 16.9 ms, **-11.2%** (-13.1 to -9.4) | 178 of 187 (b) |
| Time to spare, Phantom Forces menu (a) | 144 | 144.0 | 144.0 | +0.05% (-0.07 to +0.17) | 8.4 to 7.3 ms, **-12.8%** (-15.0 to -10.5) | 191 of 191 |
| Time to spare, the graphics card scene | 240 | 240.0 | 240.0 | -0.01% (-0.08 to +0.05) | 5.0 to 4.4 ms, **-13.7%** (-16.5 to -10.7) | 95 of 95 |
| Time to spare, Natural Disaster Survival | 60 | 60.0 | 60.0 | +0.04% (-0.03 to +0.10) | 19.2 to 17.3 ms, **-8.5%** (-13.0 to -3.7) | 188 of 188 |

- (a) An earlier build, which compared the mean frame time of a second, not the beat,
  to notice frames getting longer. (b) A 63 ms hitch made
  that build stop holding for ten seconds, which is why it is the beat now.
- "To spare" read 1 to 9% in the processor-limited scene, 1% (median) in the graphics
  card one and 60 to 95% where frames were held.
- The intervals below the limit are wide, but not a frame was held there, so what is
  left is the cost of deciding: a few clock reads and a lock a frame and one small
  file a second. That this is too little to notice is `INFERRED`.
- **Not measured:** a game whose other threads are the limit (only simulated, at most
  2% lost), a slow graphics card at an ordinary frame rate, a real game just under its
  limit in this mode, FIFO, other hardware, and a variable refresh rate screen.

## What others do

Read in their source on 2026-12-30.

- **Frame limiters** (DXVK, MangoHud, libstrangle, Special K) sleep for what is left
  of the frame. A frame with nothing left is not held, so they cost nothing below the
  limit. They can do that because they are the limit; Cordial's hold sits on top of
  Roblox's, so it has to measure what is left.
- **Android's Swappy** decides over two seconds of frames. It gives way when over 10%
  are late, and takes a stricter mode only with none late and time to spare. The
  different thresholds for starting and stopping here are the same idea.
- **Latency tools** (Reflex, Anti-Lag, dxvk-low-latency) delay the start of a frame's
  work. Cordial only sees the end of it, so its hold is added delay.
- **VKD3D-Proton** warns that a layer's own sleep can make a game look more limited by
  the processor than it is. Hence our hold is not counted as work.

## What was not done

- **A separate thread for the wait**, as #334 suggested and Rosemary has. Vulkan
  requires the queue and swapchain to be used by one thread at a time, so every
  submit, acquire and wait-idle would need a lock against that thread. The cost of
  waiting on the engine's own thread is that an engine with no time to spare is
  slowed, 7 to 17% measured above, which is why it is not held then.
- **"Previous frame plus one interval".** Small delays then add up and lower the
  frame rate, as #334 says of another client.
- **`VK_EXT_present_timing`**, which would let the driver do this. Mesa 26.3 has the
  extension, but KWin 6.8 does not offer the Wayland protocol
  (`wp_commit_timing_manager_v1`) for it. That it needs that protocol is `INFERRED`.

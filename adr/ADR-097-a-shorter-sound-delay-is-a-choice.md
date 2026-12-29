---
title: "ADR-097: A shorter sound delay is a choice, and Normal asks for nothing"
---
**Status:** proposed, 2026-12-28.
**Related:** [ADR-023](/adr/ADR-023-host-audio-backends) (the backends), [ADR-044](/adr/ADR-044-settings-reach-a-running-game) (why the row says "Applies at next launch")
**User page:** [`docs/settings.md`](/settings#sound-delay)

## Decision

**Settings > General > Performance > Sound delay** has three positions. The launcher
passes the choice as `CORDIAL_AUDIO_LATENCY`, in frames, and nothing for Normal.

| Position | PipeWire playback streams | PulseAudio `minreq` |
|---|---|---|
| Normal (default) | no `node.latency` | 1024 frames |
| Low | `512/44100` | 512 |
| Lowest | `256/44100` | 256 |

It is a request. PipeWire runs a device at the shortest block any stream on it asks for,
within the user's `clock.min-quantum` and `clock.max-quantum`, and `PIPEWIRE_LATENCY`
replaces it. Cordial never forces a quantum. The microphone, ALSA and OSS are unchanged.

The fraction is over 44100 because PipeWire converts it to the graph's rate and rounds
down to a power of two. Null sink, private PipeWire 1.6.12, `clock.force-rate`:

| Graph | Low, over 48000 | Low, over 44100 | Lowest, over 48000 | Lowest, over 44100 |
|---|---|---|---|---|
| 44100 | 256 | 512 | 128 | 256 |
| 48000 | 512 | 512 | 256 | 256 |
| 88200 | 512 | 1024 | 256 | 512 |
| 96000 | 1024 | 1024 | 512 | 512 |

Normal runs at 512 on a 44100 Hz graph, so Low changes nothing there.

`pipewire-pulse` makes its own fraction, so the PulseAudio backend still ran at 128 on a
44100 Hz graph for both positions.

## What it gains

`CallbackStream` to a null sink and back through `CaptureStream`, private PipeWire
1.6.12, 40 clicks a run, 2 runs, medians. The request was made with `PIPEWIRE_LATENCY`,
so the capture stream asked for it too:

| Block | Click to capture |
|---|---|
| 1024 (no request) | 43 ms |
| 512 | 21.7 ms |
| 256 | 11.1 ms |

With the variable, the null sink ran at 1024, 512 and 256 for the three positions, for the
AAudio and OpenSL ES streams alike, and stayed at 1024 when `clock.min-quantum` was 1024.
Through `pipewire-pulse` it ran at 512, 256 and 256.

That leaves out the sound hardware and Roblox's own buffer. Roblox asks for nine blocks of
capacity (9216 frames at 1024). That it therefore shrinks with the block is `INFERRED`.

## Why Normal is the default

The stream's callback runs on an ordinary thread, not a realtime one, so a shorter block
is a shorter deadline. Same server, everything pinned to two CPUs with six busy
processes, three 8-second runs. The callback was a test tone:

| Block | Audio lost | `pw-top` errors |
|---|---|---|
| 1024 | none | 0, 0, 0 |
| 512 | 0 to 0.13% | 0, 0, 2 |
| 256 | 0.5 to 1.9% | 8, 14, 50 |
| 128 | 13 to 16% | 590, 506, 529 |

0.13% is one block, which can be the edge of the run; the two errors are not. The
server had no realtime priority either, which a desktop's normally has, so this is
harsher than the same load there. It is still the only evidence, and 1024 is the only
size that lost nothing. 128 is not offered.

In a game the callback itself is short: over 384 one-second traces from earlier sessions
at 1024 the slowest took 1.19 ms.

## Not verified

- Any of it in a game, including whether Roblox's mixer keeps up at 512 or 256.
- The real PulseAudio daemon, Bluetooth, and the Flatpak.

## Reopen when

Low has been played on slow machines without crackling. It could then be the default.

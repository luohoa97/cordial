---
title: "ADR-072: Cordial has no audio device picker and no recorder"
---
**Status:** accepted, 2026-12-19. Supersedes [ADR-059](/adr/ADR-059-recording-is-the-swapchain-read-on-a-timer-handed-to-ffmpeg) in full, and the `audio_output` and `audio_input` parts of [ADR-044](/adr/ADR-044-settings-reach-a-running-game).
**Related:** [ADR-023](/adr/ADR-023-host-audio-backends), [ADR-071](/adr/ADR-071-settings-apply-to-the-runtime-through-one-path)

## Decision

Both features are removed from the Android runtime, because each duplicates
something a user already has.

1. **Recording.** Roblox has its own recorder, and every desktop has a system
   one. Cordial's F9 recorder, the `Record gameplay` and `Record sound too`
   rows, `CORDIAL_RECORD*`, the runtime's `recording` module, the engine-sound
   tap in `native/`, and the `cordial_record` and `cordial_tone` MCP verbs are
   gone. `cordial_screenshot` stays: it is the one capture of Cordial's own
   swapchain that nothing else on the host can take (ADR-019).
2. **Audio device picker.** Choosing where Roblox's sound goes belongs inside
   Roblox, which lists input and output devices itself. The Audio group in
   Settings, the `audio_output` and `audio_input` keys of `cordial.runtime/1`,
   the shell's PipeWire enumeration and the launch-time `CORDIAL_AUDIO_SINK` and
   `CORDIAL_AUDIO_SOURCE` settings are gone. Rosemary is the model: it exposes
   the host's input and output devices to the guest and lets Roblox choose.

## What stays

The host backend selection of ADR-023 (PipeWire, PulseAudio, ALSA, OSS) is
unchanged. The native backend still reads `CORDIAL_AUDIO_SINK` and
`CORDIAL_AUDIO_SOURCE` if somebody exports them, but nothing in Cordial sets them
and they are not documented as a feature.

## Not done

**The in-game list cannot be filled on the Android runtime.** Roblox gets it from
FMOD, not from Android's `AudioManager`, whose `getDevices` already answers with the
host's devices. Every device list in the logs of 12 play sessions with 2.749.0.1427,
on a PC with several outputs, had one entry, `Android audio output`, which is a
constant in `libroblox.so`. The library also has no `AAudioStreamBuilder_setDeviceId`
to open another device with. Listing more would mean changing the engine in memory,
which [ADR-001](/adr/ADR-001-in-process-hooking) rules out. The desktop's own mixer can
move Cordial's sound while it plays
([ADR-044](/adr/ADR-044-settings-reach-a-running-game)). **INFERRED:** that the menu
shows that one entry; it was read from the logs, not looked at in a game.

An old `shell.json` that still carries `audio_output`, `audio_input`,
`record_session` or `record_audio` loads normally; the keys are ignored.

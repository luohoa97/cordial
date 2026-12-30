---
title: "ADR-051: Overrides are handed to the engine again after its own settings refresh"
---
**Status:** accepted
**Date:** 2026-10-01
**Related:** [ADR-001](/adr/ADR-001-in-process-hooking), [ADR-005](/adr/ADR-005-flag-service), [ADR-044](/adr/ADR-044-settings-reach-a-running-game)

## Context

Users set `DFIntTaskSchedulerTargetFps`, saw it work, and found it back at 60
after a few minutes. The engine runs a `DynamicFastVariableReloader` that
refetches Roblox's settings document and applies it over whatever is in force
(`docs/analysis/flag-init.md` section 47). The log of every run that lasted two
minutes shows it finishing at about 120, 241 and 362 seconds, signed in or out.
A flag merged into the launch document is therefore in force until the first of
those and not after.

## Decision

1. **After each refresh, hand the engine the document again with the overrides
   merged in.** `nativeInitClientSettings` takes a second call and answers `0`
   (measured 2026-09-01); it is the entry point Cordial already calls at launch,
   so nothing new reaches into the process and ADR-001 is untouched.
   `cordial_runtime::flag_reapply` owns it.
2. **The trigger is the engine's own log, not a timer.** `game_log` already tails
   it from the pump, and the reloader writes `DynamicFastVariableReloader
   finished flag fetch` (or `Skipping flag cache write: ...` in a session on
   another channel) when it is done. `game_log::poll` notes it; a worker thread
   applies at once when the line lands, and never applies twice within 2 s. Each
   refresh-triggered apply is followed by exactly one confirmation apply after
   that gap, in case the engine overwrites the early one (an overwrite later than
   that would hold until the next refresh); a refresh line or live request landing in between
   takes the confirmation's slot instead, and a confirmation never chains. A
   failed fetch (`Could not fetch settings`) applies nothing and triggers nothing.
3. **A timer is only a net.** A client that has gone 150 s without ever seeing a
   refresh line re-applies on that interval; one line seen turns it off for good.
4. **Every override counts, not only `DF*`.** Anything a layer above Cordial's own
   built-in default contributes (user file, plugin, Performance, Frame rate
   limit) is kept. Only the dynamic family is measured to be reverted, so a
   profile of `FFlag`s alone pays one pointless call per refresh; that was chosen
   over a list of which names the reloader touches, which would have to be right
   on every Roblox build. **With no overrides nothing is read and nothing is
   called.** The check is made when the trigger fires, so a flag added to
   `flags.json` while the client runs is kept from the next refresh.
5. **The work is off the pump.** The document is built (resolve the layers, read
   the cached base, merge, serialise) and handed over on the worker's own
   thread, and one `[reapply]` line records what it cost.
6. **The Frame rate limit row uses the same path and is live.** It rides the
   settings socket (ADR-044); the client stores the choice, the flag layer reads
   it, and the worker applies at once. The row sits in the flag layers above
   plugins and below the user's own `flags.json`.
7. `CORDIAL_NO_FLAG_REDELIVERY=1` turns the whole thing off. It exists for the
   control below.

**One mechanism, and where it came from.** A contributor's pull request (73)
reached the same trigger independently: the engine's log, then the launch
document sent again. This implementation keeps that switch name and the
`Skipping flag cache write` wording from it. It differs in rebuilding the
document each time (so live changes and edits to `flags.json` are picked up, for
about 25 to 40 ms in all) rather than resending the launch document held in memory,
in covering every family instead of `DF*` alone, and in holding the call to a
worker with a minimum gap. Both should not ship; this one is the superset.

## Measured

Signed out, own nested headless sway (60 Hz output), throwaway data root, input
driven at 60 moves a second for the whole run, presents read from the devctl
`info` counter every five seconds. `DFIntTaskSchedulerTargetFps=20` in the
profile's `flags.json`. 20 is the value `flag-init.md` section 49 used as its
positive control, because the machine delivers about 57 with nothing set.

| Arm | presents/s before 120 s | at and after the 120 s refresh |
|---|---|---|
| A: re-apply on | 20.0 throughout | 20.0 to the end (175 s run: 19.9, 20.0, 20.0; 195 s run: 18.8 to 20.7) |
| B: `CORDIAL_NO_FLAG_REDELIVERY=1` | 20.0 throughout | 56.5, 56.2, 57.6 ... 58.1 from the first sample after the refresh |
| C: no flags | 55 to 58 | no `[reapply]` line, nothing called |

The engine log's refresh line sat at 120.3 s (A), 120.1 s (B) and 120.1 s (C),
and A's client output carries exactly one `[reapply]` line after it. B is the
control: same build, same profile, only the switch differs, and the rate jumps
at the refresh.

**Cost of one call**, from the `[reapply]` lines of five calls:

```text
engine settings refresh seen: nativeInitClientSettings -> 0 (2 override(s), 1373891 bytes; load 2 ms, merge 19 ms, call 21 ms)
engine settings refresh seen: nativeInitClientSettings -> 0 (2 override(s), 1373891 bytes; load 1 ms, merge 12 ms, call 13 ms)
live change: nativeInitClientSettings -> 0 (1 override(s), 1373856 bytes; load 0 ms, merge 10 ms, call 14 ms)
live change: nativeInitClientSettings -> 0 (2 override(s), 1373891 bytes; load 3 ms, merge 10 ms, call 19 ms)
live change: nativeInitClientSettings -> 0 (1 override(s), 1373856 bytes; load 0 ms, merge 9 ms, call 13 ms)
```

Building the document is 10 to 20 ms and the engine's call 13 to 21 ms, all on
the worker. The pump is not involved, and presents held 20.0 a second across the
call. Whether a 60 fps game hitches when the engine takes the document was not
measured with a frame-time trace; the call is a once-in-two-minutes event.

### The live row

`CORDIAL_FRAME_RATE_LIMIT=20` at launch, then over the socket: `90` at 45 s,
`Display` at 85 s, 140 s run.

- 20 to 90 took effect at once: about 20 a second before, about 31 after.
- Back to Display did **not**. The re-apply carried no override and the rate
  stayed at 31 until the engine's own refresh at 120 s, then went to 56.5. A
  call that merely stops carrying a key does not unset it; only the reloader
  does. Display refresh is the absence of the flag, and Cordial does not know the
  engine's compiled default for it (the key is not in Roblox's document), so it
  does not send one. The reply carries a note saying so, and the Settings row's
  subtitle says going back takes up to two minutes.
- After that refresh, with no overrides left, no `[reapply]` line was printed.

## Consequences

- **A key absent from Roblox's document is reset by the refresh too.**
  `DFIntTaskSchedulerTargetFps` is not in the document and reverted at 120 s.
  Section 47's advice to pick a key Roblox does not ship for a long experiment
  no longer holds without the re-apply.
- **The base is the cached document, not the one the engine just fetched.** That
  one is not reachable without touching the engine. A key Roblox changed since
  the cache was written is sent at its older value, as at launch.
- **Nothing is applied for the engine's first fetch (about 2 to 4 s).** The
  reloader logs no line for it, and measured values held through it.
- **No cap above 240 through this flag.** The engine stops there. Higher limits
  go another way ([ADR-095](https://github.com/luohoa97/cordial/blob/main/docs/adr/ADR-095-limits-above-240-go-through-robloxs-own-setting.md)).
- **On the 60 Hz headless output a cap above 60 measured worse than none**: 90
  presented about 31 a second, against 57 to 60 with nothing set. Earlier
  measurements of 240 and 9999 gave about 36. Users on fast monitors report the
  opposite. This is one environment, not a finding about monitors, and it is why
  Display refresh is the default and why FPS Flex's own default (240) deserves a
  second look.
- Not run: any signed-in client. Whether the refresh behaves differently once
  signed in is **INFERRED** from the earlier logs that show it at the same
  times; no signed-in launch was spent on it.

## Alternatives

- **A fixed timer** (the first draft re-called every 30 s). Wasteful: it hands
  a 1.3 MB document to the engine every 30 s for a refresh that is announced in
  the log.
- **Resend the launch document held in memory** (the pull request). Cheaper per
  call, but it cannot carry a live change or an edited `flags.json`, so a live
  Frame rate row would have needed a second path.
- **Stop the reloader.** Reaching into the engine's settings service; ADR-001
  rules it out.

## Notes moved from docs/plugin-api.md (2026-10-02)

### A startup flag is the stronger surface

**A `DF*` override in your `flags.json` governs about the first two seconds.**
The engine fetches Roblox's own settings document 1.6–2.3 s in and reapplies it
over the top, so any `DF*` key that document also contains is reverted to
Roblox's value while the client is still starting. Keys the document does not
contain keep your value for the whole run. Measured both directions inside one
run with a control. The durable family is the one read once — so a startup flag
is the *stronger* surface, not the weaker one, which is the opposite of how it

## Update, 2026-12-19: the Frame rate limit row is gone

Settings no longer offers a frame limit, on any runtime: Roblox's in-game Max
Frame Rate covers it, and a fixed target is a `DFIntTaskSchedulerTargetFps`
FastFlag, which this ADR's re-apply keeps in force as it does any user flag.
`CORDIAL_FRAME_RATE_LIMIT`, `CordialFrameRateLimit` and the `frame_rate_limit`
settings key are ignored (an older launcher's `settings.set` carrying it is
reported as an unknown key, not refused). What stays is the display-refresh
default above 60 Hz, now a layer below plugins and the user's file rather than
above them, so any FastFlag overrides it. Whether it should stay at all, given
the in-game setting, is `INFERRED` unanswered: nobody here has measured the
in-game slider against a 120 Hz-plus output.

## Update, 2026-12-23: a Frame rate row again, as a view of the user's flag

The premise above was wrong: the in-game Max Frame Rate setting is not there on
the Android client 2.749.0.1427 on a 180 Hz desktop (one report; ADR-095 has the
cause, and now turns it on), so Settings had
no way to raise or lower the rate short of typing a flag. Settings → Graphics →
Frame rate now writes `DFIntTaskSchedulerTargetFps` into the profile's
`flags.json`, and Automatic removes it.

The old row's `shell.json` key, environment variable, wire key and flag layer stay
gone. The user's file already beats the display-refresh default and every plugin,
and this ADR already keeps it in force, so the row is a second editor of one value.
So that a running game does not wait for the engine's next refresh, the client
checks the file's timestamp once a second and asks for a re-apply when it changes.
That covers any edit of the user's `flags.json`, not only the row's. As before, the
engine does not unset a flag the document stops carrying until its own refresh,
which matters for Automatic on a display at or below 60 Hz. The exception is a run
that has been on a faster display, which is sent 60
([ADR-044](/adr/ADR-044-settings-reach-a-running-game)).

Measured 2026-12-24 on 2.749.0.1427, signed out, a hidden 60 Hz KWin, pointer moving
at 58 a second throughout, other builds running on the machine. Two-second windows
read 52 to 57 presents a second with nothing set, 29.9 from the second window after
`30` was written, and 44 to 45 from the second window after `45`. With the flag removed
it stayed at 45 for the eight seconds watched, as expected at 60 Hz. One run, not in a
game, and not above 60 Hz.

## Update, 2026-12-20: the re-apply follows the line at once, confirmed once

The 250 ms wait costs frames. The engine's refresh, about 118 s after joining in
every recorded run, puts `DFIntTaskSchedulerTargetFps` back to 60, and until the
re-apply lands every frame takes ~17 ms: about 16 frames, 0.28 s. `MEASURED` in
Phantom Forces' menu and free camera with the target set to 240. The runs were too
short to see the later refreshes; that each one does the same is `INFERRED`.

The apply now follows the refresh line at once. What the wait was for, room for the
engine to finish its own bookkeeping, is covered by exactly one confirming apply
2 s later. That covers an overwrite within those 2 s; a later one would hold until
the next refresh, as before. A refresh line or live request in between takes the
confirmation's slot, a confirmation never chains, and none follows a live change or
the fallback timer.

`MEASURED`, before / after, two runs each, interleaved:

| | all cores | two cores |
|---|---|---|
| frames over 12 ms at the refresh | 16, 16 / 1, 1 | 16, 16 / 1, 1 |
| time lost to them, ms | 199, 208 / 15, 14 | 199, 202 / 11, 23 |

The target held after all four refreshes, so no early apply was overwritten.
Frames over 25 ms did not change: this removes a short dip, not a freeze.

## Update, 2026-12-28: a limit for variable refresh rate is offered, not guessed

Automatic asks for the screen's rate. On a variable refresh rate screen a limit
at the top of the range leaves frames waiting for the refresh, so the usual
advice is to sit just under it (`INFERRED` here: not measured). Automatic cannot
do that itself. No core Wayland or `wayland-protocols` interface tells a client
whether VRR is on for its surface, and GTK 4 reports only the mode's rate. What
exists is compositor-specific settings interfaces (KWin's output device protocol,
Mutter's D-Bus display configuration, wlroots' output management), which say what
is configured, not whether this window is being shown that way.

So the Frame rate row lists `hz - hz²/3600` for the screen it is on, marked
"for VRR", and saves it as a number like any other. It does not follow a change
of monitor.

## Update, 2026-12-29: nothing is sent until the engine has copied the launch document

A signed-in client crashed about two seconds after its launch settings went in
(SIGSEGV in `memcpy`, called from `libroblox.so` on an `RBX Worker` thread). The core
shows a copy of 1,652,514 bytes, the size of the settings document, whose source was
unmapped part way through. The engine's log ends with:

```text
2.678296  nativeInitClientSettings
2.702354  [FlagCache] Writing pending flag cache to disk        (the thread that crashed)
2.702367  [FlagCache] Deferring flag cache write to post TTI    (the re-apply worker)
```

The engine keeps the last document it was given and copies it once per launch, when
its app is up, to write its flag cache. A document arriving during that copy replaces
the one being read. That the re-apply did the freeing is `INFERRED` from those lines:
no stack caught it. The re-apply was the one every launch makes, two seconds in, when
the display's rate is announced.

So the worker now holds every re-apply until `writeFlagCache: Writing flag cache file`,
which follows the copy, or for 30 s on a build that never logs it. The announced rate
can take effect that much later on a slow start. Dropping the launch re-apply instead
was not done: it may be what restores the `DF*` keys the engine's first fetch reverts,
and a `flags.json` edit during startup would still have raced.

`MEASURED` on 2.749.0.1427, signed out, hidden 60 Hz KWin, one physical core:

| | launches | re-applied before the copy was over |
|---|---|---|
| before | 5 | 5 |
| after | 6 | 0 |

A test build that sent documents back to back sent none before the copy was over in 14
launches with the hold.
**The crash was not reproduced**: 26 such launches without the hold did not crash, so
the evidence for the fix is the order of events, not a crash that stopped.

## A second `nativeInitClientSettings` mid-run takes effect (2026-09-01)

The engine takes another call while running, answers `0`, and the new values
apply. Three arms of a 75 s run, `DFLogHttpTrace`/`DFLogHttpTraceLight` as the
probe, counting the engine's HTTP trace lines:

| Arm | lines | after t=35 s |
|---|---|---|
| A: flags present at launch, no re-call | 2050 | the instrument works |
| B: flags written at 35 s, re-call at 45 s | 338 | about 330 |
| C: flags written at 35 s, no re-call | 16 | about 6 |

B and C differ only in the re-call; both reproduced bucket for bucket. The probe
is a `DFLog*` flag, so whether `FFlag`/`FInt`/`FString` also update on a second
call is untested.

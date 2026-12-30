# NEXT.md archive: Startup, freezes and loading

Moved verbatim from `docs/NEXT.md` (only relative links changed). A record of what was
measured and ruled out at the time, not a statement of what is true now.
Section numbers such as §0 or §1d may point at another of these files;
[NEXT.md](../NEXT.md#the-record) says which.

## Slow HTTP stalls the late post; wait for `HOME_PAGE_INTERACTIVE`, 2026-11-08

A local HTTP proxy that delays every connection by 12 s, with `flag_cache.dat`
set aside, reproduces the "skeleton on some launches" shape deterministically at
3840x2159 in nested headless KWin. The client reaches `RootSwitchNavigator`, the
late post is made, and it then presents 1-2 frames for the rest of a 60 s run.

Arms, one launch each, presents at 2 / 12 / 60 s:

| arm | presents | note |
|---|---|---|
| ADR-065 gate, async | 1 / 1 / 2 | |
| gate off, sync 250 ms | 0 / 0 / 1 | |
| async, Home + 80 ms | 0 / 0 / 1 | |
| no post | 2 / 150 / 2935 | healthy, but no `ClientRunInfo` / `RbxStorage::init` in the engine log |
| post at Home + 20 s | 1 / 148 / 3036 | 5 s pause at 447 frames, then recovered |
| post at `HOME_PAGE_INTERACTIVE` | 1 / 149 / 4496 | post at 24.4 s, then healthy |

The early post wedges the render thread while startup HTTP is outstanding; the
no-post arm proves the feed can be laid out without the call, but it is not the
same client. Waiting for the engine's own `HOME_PAGE_INTERACTIVE` before posting
fixes the permanent stall and costs about 5 s of pause on the slow arm instead.
On an ordinary network it is not visible: warm and cold launches announced the
marker at 616 and 675 ms, and presented 1355 and 1319 frames in the first 30 s.
Signed-out and `Landing` sessions never announce Home and keep ADR-065.

Repeated 2026-12-21 on 2.749.0.1427, three launches each: ADR-065's gate now stalls
for 24 to 26 s and recovers, and the wait draws steadily 9 to 11 s after Home. A
launch carrying a link keeps ADR-065's gate, because a post made after sign-in
restarts the Lua app and loses the join.
See [ADR-076](../adr/ADR-076-the-late-post-waits-for-the-home-page-on-a-slow-network.md).

## #109: the startup crash is a locale that is not installed, 2026-12-19

Reproduced on demand, official 0.27.0 and Roblox 2.742.0.1059:
`LANG=en_US.UTF-8 LC_TIME=ru_RU.UTF-8` on a host without `ru_RU` gives the five
reported frames exactly (`0x61dc1e8`, `0x24f50d9`, `0x22fe070`, `0x22fdf03`,
`0x22fddc2`). A missing `LANG` does the same.

While the app bridge initialises, the engine calls `newlocale(LC_ALL_MASK, "")`.
bionic always answers; glibc returns null when any `LC_*` names a locale that is
not installed. The engine's init then stops before it builds the app's
controllers, and `StartLuaAppDM` calls one of them through a null pointer. That
libc++ turns the null into a C++ exception is `INFERRED`.

`bionic_newlocale` now answers `""` with C.UTF-8, as bionic does and as the
arm64 guest already did. With the same missing locale, 3 of 3 launches reached
Landing with it and 0 of 3 without it.

**Ruled out:** a decimal comma (`ru_RU`, `de_DE`, `fi_FI` and `tr_TR` all start
when they are installed), the GPU, and FastFlags (both switches on the crashing
path have the same value in a healthy launch).

Roblox 2.746.0.1266, the build in #143, crashes the same way: 2 of 2 launches
without the fix, 0 of 2 with it. 2.749.0.1427 reached Landing with the locale
missing even without the fix, so a launch crash there needs its own evidence.
That the reporters' locales were missing is `INFERRED`: nobody has
posted `locale` output.

## #122: overlapping Home tiles are a decimal comma reaching the engine, 2026-11-09

Reproduced on CachyOS, GNOME Wayland, Intel Arc 140V, Roblox 2.742.0.1059, the
0.34.1 `.pkg.tar.zst`, `LANG=es_ES.UTF-8` and an empty `flags.json`. The second
row of "Recommended for You" drew over the first.

The same binary and profile with `LC_NUMERIC=C` drew the grid correctly. With
the fix built, `cordial-run` drew it correctly in all 5 launches that reached
Home (3 with the session's locale, 2 with `LC_ALL=es_ES.UTF-8`), against 2 of 2
broken for the package alternated between them. `cordial-run` now takes the
user's locale once, before the engine has a thread, and stops GTK re-applying it
when the window opens. Which libc call the layout goes through is `INFERRED`:
nothing looked inside the engine.

**Only `LC_CTYPE` and `LC_MESSAGES` are the user's; every other category stays
C.** Those launches were of a build that reset `LC_NUMERIC` alone, which left
`strftime`, another libc call the engine imports, writing `sáb, 06 dic 2025`
under `es_ES`. That was measured in a standalone GTK program, not in the client,
and whether the engine builds a date that way is `INFERRED`. Still open: under
`tr_TR`, `LC_CTYPE` makes `strcasecmp("ID", "id")` non-zero.

**`FFlagUIGpuGradient` is not what this was on this machine.** It was never set
here. It may still matter for a build or GPU not measured here; the reports on
#122 that it helped or did not are unexplained by this. Nor is "Flatpak against
native" the distinction: the same symptom was reported from the Flatpak, and
whether a given runtime has the user's locale is `INFERRED`.

**The `SIGBUS` seen while measuring this is older and is not this fix.** Killing
a client and relaunching at once crashed with a write to an empty
`LocalStorage/memProfStorage<previous pid>.json`, the killed client's own file:
2 of 7 relaunches of the fixed build and 1 of 10 of the unfixed 0.34.1 package.
Not only after a kill: explained below, 2026-12-23.

**What those files are, 2026-12-23.** A `strace` of five signed-out launches of
0.37.0 (Roblox 2.749.0.1427): each creates `memProfStorage<own pid>.json`, reads
every other `memProfStorage<pid>.json` and deletes it within half a second,
after a kill and after a normal quit alike. The prefix is the site's name, so
builds before 0.36.0, which had not told the engine its site by then, wrote
`_memProfStorage<pid>.json`. The engine left two seeded ones alone. One profile
held 267 of them, 27 MB, the newest from the day 0.36.0 was installed. Cordial
deletes those at launch, and the plain ones too (next paragraph). The cause is the
one behind `_appStorage.json` ([flag-init.md](flag-init.md)): 0.37.0 with
`CORDIAL_EARLY_DIRS=files,cache`, which leaves the site out, wrote one again.

**Why a leftover can crash a launch, 2026-12-23.** A healthy leftover does it, not
an empty one: 0 of 4 launches with only zero-length files crashed. The engine opens
a healthy one `O_TRUNC`, extends it with `posix_fallocate` and maps it, and 140 to
400 ms later, as its Lua app comes up again, often truncates and extends it a second
time with the first mapping still there. A write through that mapping in between is
a `SIGBUS` on an empty file. Unaided it did not reproduce: 0 of 37 launches with
healthy leftovers. With a test preload holding only the second `posix_fallocate`
for a second, and three leftovers, 7 of 20 launches crashed, and 0 of 20 interleaved
ones once Cordial deleted the leftovers. In a surviving launch that was logged the
engine had not opened them at all; why it sometimes does not is not known. Two
earlier runs crashed on the `HttpClient` thread at the libc offset of a real crash
from 2026-12-19. That this is what #122 met, and so that it is fixed, is `INFERRED`;
why it was as frequent there is not known. The cost is the engine's report on the
last session's memory.

The deletion has to come before the engine is loaded. Next to the engine's directory
tree, where it first was, it won by luck: the engine had already mapped its own file,
which went too, and in a `strace` of a launch without the deletion it opened the
leftovers 12.6 ms after its own, against 7 ms for the deletion. From `host::prepare`
the deletion is 1.4 s ahead.

## #92: two startup regimes, a stall that is Cordial's own sleep, and the freeze's window, 2026-10-16

Fourteen signed-in launches of `CordialTest` (Roblox 2.742.0.1059, nested headless
sway, 150 s or more apart, every one with `cachedUserId` set, `Home` reached and no
`DID_LOG_OUT`), run in place on the Flatpak profile data. Raw logs and backtraces:
`~/.cache/cordial-handoff/signed-2026-10-16/`.

**Which regime a launch is in depends on the engine's flag cache, and this
confounded the first four launches.** With no usable `flag_cache.dat` in
`<profile>/data/cache/cache/` the engine answers Cordial's bootstrap with
`onFlagsFailed` twice, waits in state 11 for the post-settings call, fetches the flags
from the CDN when that call arrives (`getFlags: flag cache miss`), and only then runs
`startLuaApp_` and the teardown whose wait is the classic freeze. With a valid cache
it answers `onFlagsLoaded` straight away, never logs `getFlags`, and starts its own
Lua app at the first `onStart` (`initEngine_` in the same millisecond, state 7), so
the post that Cordial makes 250 ms later is logged `ignoring call in state:7`. Every
launch writes the cache about a second in, so back-to-back launches are mostly in the
second regime and a launch after six hours or after a client that never wrote it is in
the first. The 2026-10-04 logs are all first-regime, so this is new on 2.742 or was
simply not looked for. Launches 2 to 6 alternated between the regimes, tracking whether the
previous run had written the file; the delayed-post arms I interleaved landed on the
same parity, which made "delayed post" look like a cause of the stall below that
it is only the occasion of.

**The stall at four presents is Cordial's own sleep.** In the second regime,
`CORDIAL_LATE_POST_MS=1200` and a post held until Home (+80 ms) left the client
presenting exactly four frames and nothing after, 3 launches of 3, and so did one
first-regime launch whose post was held 80 ms: 4 of 4 launches with the pump thread
asleep for 330 ms or more, against 0 of 6 at the unmodified 250 ms (two first-regime,
four second-regime) that stalled this way. `cordial_backtrace` on two of them
(`L02.bt1.txt`, `L11.bt1.txt`) shows the engine's render thread in
`vkAcquireNextImageKHR` -> `wsi_wl_swapchain_acquire_next_image_explicit` ->
`wsi_drm_wait_for_explicit_sync_release` -> `drmSyncobjTimelineWait`: four swapchain
images presented, none ever released by the compositor. The late post in `load.rs`
sleeps on the thread that goes on to pump the looper and the window's GTK main loop,
so for those 330 ms and more nothing ran it. **Control: the same delay with the post
made from a thread of its own (`CORDIAL_POST_ASYNC=1 CORDIAL_LATE_POST_MS=1200`, same
regime) presented 75, 83, 91 at 14, 22, 30 s.** One launch each, so this is a
demonstration that the thread decides it, not a rate. Whether the default 250 ms
sleep ever stalls a slower machine is not measured; 0 of 6 here. `INFERRED`: the
release is owed to a Wayland round trip the blocked thread should have made.

**The classic freeze has a window, and an early post is outside it.** Fresh specimen
(launch 1, first regime): `Forcing finalize` 1.309 s, no `~UgcExperienceController()`,
presents fixed at 1 for 139 s, three backtraces over 66 s, identical in their top frames (the spinning
AGDK thread at 1.16 billion polls, `events=9`, the finalize thread parked), all as
documented above. Its order: Home 1.046, throttle restored 1.057, the post at 1.061,
the render job's first step ("No DM yet" then "Bind workspace now") at 1.076. In the
two healthy first-regime launches that followed the first step came before the post
(0.568 against 0.611 and 0.543 against 0.577), and in the corpus of 56 engine logs the
bind lands 2-9 ms after `getFlags: success` in 16 of 19 frozen and 1 of 19 healthy.
So: the first render step landing between the post and the end of the teardown is the
freeze. Held out of that window both ways: a post held until Home + 80 ms from its own
thread (`CORDIAL_POST_ASYNC=1 CORDIAL_POST_AFTER_HOME_MS=80`, first regime) logged
step 0.570, post 0.690, healthy; a post 20 ms after the handoff
(`CORDIAL_POST_ASYNC=1 CORDIAL_LATE_POST_MS=20`, first regime) finished its teardown at
0.47 s, before Home (0.81) and the step (0.74), healthy, and did not crash, which the
comment on `CORDIAL_LATE_POST_MS` says a zero delay does.

**Counts, first regime only, since only it can freeze:** default 1 frozen of 3 (launches
1, 3, 5); post made from its own thread, held or early, 0 of 2. Second regime: default
0 of 4, the held-on-the-pump-thread launches excluded as stalled above. A rate cannot be read
from this and nothing here claims one. Both knobs are off by default and
`CORDIAL_POST_AFTER_HOME_MS` does nothing in the second regime (it logs
`post not held`), because there the post is ignored.

**What was not done:** no launch at the 250 ms default with the post made from its own
thread, so "make it asynchronous by default" is unmeasured; no second place or machine
(the Mesa/Intel stack and nested sway are this host's); the stall was never seen on
the host session; the flag cache was set aside (`flag_cache.dat` renamed, rebuilt by the
engine within the launch) for the last three first-regime launches. The first-regime
launches are 1, 3, 5, 11, 13 and 14; the others are second-regime.

**Corrections.** The 2026-09-17 entry's "Re-issue the app-bridge start..." line of
inquiry and the 2026-10-04 "delay `initialize`" lever are both about this post call:
delaying it on the pump thread is harmful, not a lever. `docs/analysis/startup-freeze-capture.md`
describes only the first regime.

### Round 2, cache-miss only, 2026-10-16: 16 launches, no freeze in either arm

Sixteen signed-in `CordialTest` launches (150 s or more apart, flag cache set aside
before each, every one `cachedUserId` set, `Home` reached, no `DID_LOG_OUT`, a Home
screenshot at the end of each), alternating the post made from its own thread
(`CORDIAL_POST_ASYNC=1`, the 250 ms default timing, 8 launches, the arm round 1 never
ran) with the default (8). **Frozen: 0 of 8 and 0 of 8, and all sixteen presented 85 to
129 frames at 14 s and kept going.** So the default-flip rule (own-thread 0, default 2
or more) was not met and the default stays as it is.

Why it says nothing about the post's thread: in all sixteen the first render step
landed 24 to 46 ms *before* the post (Home at 0.46 to 0.50 s, step at Home + 26 ms, post
at Home + 50 to 70 ms; one slow launch had Home at 0.97 s and the same spacing). The
freeze window, the step between the post and the end of the teardown, never opened, and
the post's time does not depend on which thread makes it, so the own-thread arm cannot
have avoided a window the default arm also missed. Round 1's frozen launch had the post
15 ms after Home, with Home at 1.05 s. If the freeze rate is near the 1 in 3 round 1 saw,
0 of 8 default launches would happen about 4 times in 100; if it is nearer 1 in 6 or less,
about a quarter of the time, so these counts do not separate a rate that low from zero.
**What would**: a way to place the post at Home + 0 to 20 ms on demand (a launch hold
that releases on the engine's `Home` announcement without the extra margin, from the own
thread) so the window opens in every launch, then compare the default placement with a
post held until the step has run.

`CORDIAL_POST_ASYNC` was read with `var_os(..).is_some()`, so `CORDIAL_POST_ASYNC=0` turned
it on; fixed on 2026-10-16 (it is a switch now).

### Round 3, 2026-10-16: the window opened, and the gate is the default

Sixteen more signed-in `CordialTest` launches (flag cache set aside before each, 155 s
apart, all `cachedUserId` set, `Home` reached, no `DID_LOG_OUT`, `post gate` lines and
engine logs in `~/.cache/cordial-handoff/signed-2026-10-16-round3/`). The decision is
[ADR-065](../adr/ADR-065-the-late-post-waits-for-the-first-render-step.md).

**What the gate is.** The post is made from a thread of its own, after the usual 250 ms,
and waits until the engine's own log shows `stepDataModelJob: No DM yet` (the render job's
first step), then 10 ms more, then posts; 3 s and it posts anyway. The marker is read
from `appData/logs/*_Player_*.log`, because FLog lines never pass through liblog: of 395
lines of Cordial's stderr in a signed-in launch none was a render step. Only on the
cache-miss path (`onFlagsFailed` seen); `CORDIAL_POST_GATE=0` turns it off.

**Making the window open took three tries.** Gate off, own thread, post held to Home
(`CORDIAL_POST_AFTER_HOME_MS=0`): the 250 ms sleep before the hold had already passed
Home in 4 of 5, so the post landed at Home + 42 to 50 ms, after the step at Home + 28:
the safe order, not the window (X01 was the exception: slow start, Home at 1.03 s,
post at Home + 22, step 6 ms after it, **frozen**). Adding `CORDIAL_LATE_POST_MS=20`
put the post at Home + 0.2 ms, 27 to 30 ms before the step (X04, X05): healthy. At
Home + 15 ms, 13 ms before the step, the same geometry as round 1's frozen launch
(X06, X07): healthy. **The same Home + 15 ms under `taskset -c 0,1` with
`stress-ng --cpu 2 --timeout 25s` on the same two cores: frozen both times** (X08, X09,
presents 1 and 1, `Forcing finalize` with no `~UgcExperienceController`, the round-1
signature).

| Arm | Post vs step | Launches | Frozen |
|---|---|---|---|
| gate off, post before the step, no load | 6 and 27-30 ms before, Home + 0 to 22 | X01, X04-X07 | 1 of 5 |
| gate off, post before the step, 2-core load | 13 ms before, Home + 15 | X08, X09 | 2 of 2 |
| gate off, post after the step (the old accident) | 14-23 ms after | X02, X03 | 0 of 2 |
| gate on, same timing knobs, no load | 10-18 ms after | Y01, Y02, Y04, Y05 | 0 of 4 |
| gate on, same knobs, 2-core load | 10-11 ms after | Y06, Y07, Y08 | 0 of 3 |

Y01 and Y02 found the step already in the log (the gate waited 0 ms); Y04-Y08 waited 27,
27, 15, 14 and 16 ms. **Frozen: gate off 3 of 9, gate on 0 of 7**; at the forced timing
under load 2 of 2 against 0 of 3. The prediction in round 2 ("if the window opens, the
gate closes it") held in every launch, and it is **not a significant count**: a
Fisher exact test of 3 of 9 against 0 of 7 gives p = 0.15 one-sided (0.21 two-sided), and 2 of 2
against 0 of 3 gives p = 0.10. What carries the claim is that the order is now guaranteed by
construction and was observed in all seven gate-on launches, not the counts.

**What the window is not.** Post-before-step is necessary in every frozen launch seen
(L01, X01, X08, X09) and is not sufficient: 4 of 5 launches with the post before the step
and no load were healthy, and in every one of them `Bind workspace now` followed
`getFlags: success` by 1 to 2 ms, the signature the 56-log corpus had called the freeze.
So that signature is the window opening, not the freeze. What decides it afterwards is
not in the engine log: X08's `Forcing finalize` came 41 ms after `startLuaApp_`, as in a
healthy launch, and `~UgcExperienceController` never followed. Load made it likelier
(2 of 2); the slow start of X01 and L01 (Home near 1 s) is a second occasion and is not
understood, since the loaded launches had Home at 0.53 s. `INFERRED`: a race between
the first app's teardown and the render job's bind that wider thread timing resolves the
wrong way.

**Not measured.** The gate on a *signed-in cache-hit* launch (own thread, post ignored):
five signed-out cache-hit launches logged `post gate: not needed` and were healthy
(780 presents at 30 s). Load on the gate-off, post-after-step arm (no control for load
alone). Any machine but this one. One signed-out launch in about thirteen stopped
during the audio-backend probe, before the engine was loaded, with the gate not yet
involved; unexplained.

### Round 4, 2026-10-16: the gate holds under load, 0 of 10 against 3 of 3

Sixteen more signed-in `CordialTest` launches (Roblox 2.742.0.1059, nested headless sway,
build 7531f17 with the gate on by default, flag cache set aside before each, 155 s or
more apart, every one `cachedUserId` set, `Home` reached, no `DID_LOG_OUT`, a Home
screenshot after each healthy one). **Every launch ran under round 3's load**: client
and `stress-ng --cpu 2 --timeout 25s` both on `taskset -c 0,1`. Gate-off arms used round
3's forcing knobs (`CORDIAL_POST_ASYNC=1 CORDIAL_LATE_POST_MS=20
CORDIAL_POST_AFTER_HOME_MS=15`); the gate-on arm used the same knobs plus the gate.
Logs and scripts: `~/.cache/cordial-handoff/signed-2026-10-16-round4/`.

| Arm | Post vs step | Launches | Frozen |
|---|---|---|---|
| gate on, forced early timing (Y) | 10 to 12 ms after | Y01-Y10 | 0 of 10 |
| gate off, forced early timing (X) | 9, 18 and 14 ms before | X01-X03 | 3 of 3 |
| gate off, default timing, no knobs (Z) | 4 ms before | Z01 | 1 of 1 |
| gate off, post held to Home + 45 ms, after the step (W) | 17 and 18 ms after | W01, W02 | 0 of 2 |

Fisher exact, one-sided, Y 0 of 10 against X 3 of 3: p = 0.0035 (0.0010 against X and Z
together, 4 of 4). Adding round 3's two loaded gate-off launches, gate off with the post
before the step is 6 of 6 frozen under this load and gate on is 0 of 13; unloaded, the
same forcing froze 1 of 5 in round 3, so on this machine the load is what makes the
window deadly. Every frozen launch had `Forcing finalize` and no
`~UgcExperienceController`, presents fixed at 1 at 14, 22 and 30 s: the round-1
signature. Every launch with the post after the step (Y and W, 12 of 12) presented 85 to
132 frames at 14 s and kept climbing.

**W is the control round 3 lacked.** Gate off, same load, the post made after the step
by a timer instead of by the gate: 0 of 2. So the load does not freeze a launch by
itself; it needs the post ahead of the step, and the gate is what puts it behind.

**Z is a finding about the default, not a control.** With no knobs and the gate off (the
0.33.0 behaviour), the post is made 250 ms after the handoff on the pump thread. Under
the load Home came at 0.716 s, the post at 0.7435 and the step at 0.7477: the window
opened by itself and the launch froze. One launch, so it is not a rate; it is the first
frozen launch on the old default in these rounds with an ordinary Home time (0.72 s), and it is the
shape the gate was written for. `INFERRED`: a user on a busy or slow machine meets this
timing without any knob.

**What was not seen.** No gate-on launch froze, so there is no engine log for a freeze
past the gate and no backtrace to take; the "order was safe and the cause is elsewhere"
case in ADR-065 is not yet observed. Nothing here is a signed-in cache-hit launch, a
second machine, or an unloaded launch at the default timing with the gate off (round 2:
0 of 8). The gate's cost was 12 to 18 ms of waiting after the 20 ms delay.

## Open: two frozen specimens at last, one with the condition-variable wrapper removed; the network is not what they wait on, 2026-09-30

Build `Cordial 0.20.1 (bb5620b54-dirty)` (the dirt is the `third_party/mcpelauncher-linker`
submodule marker), signed-in `CordialTest` on a nested headless sway, three
launches from 11:04 before the round was stopped early (a third of the 16 budgeted).
`tools/freeze-capture.py` ran against both frozen clients before anything else
attached, again five minutes later, and both stayed frozen throughout.

| run | arm | client | verdict | presents at 1/3/5/7/9/11 s |
|---|---|---|---|---|
| r01 | control | free | healthy, Home | 0 / 2 / 67 / 78 |
| r02 | `CORDIAL_COND_PASSTHROUGH=1` | free | **frozen** | 0 / 2 / 2 / 2 / 2 / 2 |
| r03 | control | core 0 + one busy loop | **frozen** | 0 / 1 / 1 / 1 / 1 / 1 |

**The wrapper is not necessary.** r02 froze with `pthread_cond_*` handed straight
to glibc: `wrappers.txt` found zero wrappers in it, and the freeze is otherwise
the same shape as the control's -- `Forcing finalize`, no `~UgcExperienceController`,
`sync cookies from engine`, `presents` fixed. One frozen passthrough client is
enough for that claim; it says nothing about the rate (1 of 1 there, 1 of 2
controls).

**The finalize thread is in the engine's own park in both, not in a cond wrap.** The
thread that logs `Forcing finalize` (log id `9996c6c0` / `527fc6c0`, mapped to its
LWP through gdb's `Thread 0x...`), in both clients:

```
r02 (P) tid 328193  futex 0x7fe90be8cf0c  op=0x89 val=0x4  timeout NULL  raw syscall() frame
r03 (C) tid 352125  futex 0x7fc5ae9fa50c  op=0x89 val=0x3  timeout NULL  raw syscall() frame
```

Both addresses are in the anonymous rw region shared with the `RBX Worker` parkers
(the same 128-byte-stride array), neither inside a Cordial cond backing (in r03,
where 90 wrappers exist, `wrappers.txt` says so by name). The word and
the value did not change across the five minutes in either. So this is `0x89`, not
the `0x189` a healthy gdb-launched run showed (a glibc cond wait), and it is the
same park an idle worker sits in: **INFERRED** that this thread may be idle rather than
waiting *for* anything, i.e. that the missing thing is a task or continuation nobody
posted, not a wake nobody sent.

**No lost wakeup in the Cordial wrappers.** In r03, 90 wrappers, none duplicated, and
conds with waiters (4 in the first capture; 6, 29 and 1 in the second) all with
`g_signals = 0` -- an idle pool. The
tool's old tag ("waiters/signals non-zero") fired on those and on three conds in the healthy
r01, so it over-reported; `freeze-capture.py` now flags waiters only beside pending
signals, and none of the three captures has one.

**The 1 ms `HttpClient` poll is the LAN websocket, and the freeze does not wait on it.**
In both, the poll is `poll(nfds=2, timeout=1)` with `fd=90`/`92` at `events=0x4`
(`POLLOUT`), and `ss -tnpei` gives that socket as `SYN-SENT` to `10.110.101.222:5052`.
That is the websocket that times out at 60 s in every run, healthy ones and Sober
included (`docs/analysis/handover.md` row for `10.110.101.222:5052`); the healthy r01 also had
two of them in `SYN-SENT`. It ended in `Connection timed out after 59999 ms` at 61.1 s
in r02 (61.2 s in r03) and the poll went back to `poll(1 eventfd, 69 s)`; the client
stayed frozen. **This retires the 2026-09-29 reading that in a frozen client curl believes
one transfer is still in flight for minutes.**

**The engine's HTTP layer is alive in a frozen client.** In r02 the same `HttpClient`
thread (`8bfff6c0`, the one that logged `sync cookies from engine`) completed the
settings refresh at 120, 240 and 360 s (`Settings Date header`, `writeFlagCache`,
`DynamicFastVariableReloader finished flag fetch`), and `HttpThreadPool`/`Main`
cond values moved between the two captures. Nothing is stuck in networking, the
cookie callback, the getaddrinfo shim or the trust store: every one of them is
demonstrably exercised after the freeze started.

**Where the chain ends.** One `Main`-named engine thread parked in the engine's own
futex park since 1.4 s, every worker idle in the same park, the HTTP thread
serving requests, the AGDK thread spinning as documented. Nothing Cordial answers is
implicated by this evidence, so no fix is made: a toggle would be a guess. Not
done, and not authorised this round: the `shutdown(fd)` poke (moot now -- the socket
it was meant for is the benign websocket) and anything that calls into the process.

**Also settled cheaply.** The `client settings ... (engine document, fetched)` line in the
healthy r01 against `(cache)` in both frozen runs is `MAX_AGE` (six hours): r01 was the
first launch in thirteen hours. Not a discriminator; every earlier back-to-back round was
all-cache.

**Not done.** Thirteen of the sixteen budgeted launches were not made (stopped at three
by request), so there is no per-arm rate: control 1 frozen of 2, passthrough 1 of 1.
`devctl.txt` in r02's capture says connection refused, because `freeze-capture.py` reads
`XDG_DATA_HOME` and the harness had not exported it; r03 onwards has it. The captures are
in `~/.cache/cordial-handoff/freeze-round7/`.

## Open: eight launches, no frozen specimen; the engine's condition variables were Cordial's all along, and two "frozen" signatures are also healthy, 2026-09-29 (late)

Eight signed-in `CordialTest` launches, 21:01-21:29 local, nested headless sway,
client pinned to core 0 with one or two busy loops on the same core (the
amplification the 2026-09-28 entries used), each at least 150 s after the
last, `tools/freeze-capture.py` run against every one after a 30-100 s hold.
Every run had `cachedUserId` set, `DID_LOG_IN`, no `DID_LOG_OUT`, and reached
`HOME_PAGE_INTERACTIVE`. **0 of 8 frozen** -- the same all-healthy stretch
the 2026-09-29 entry below had (0 of 8), now 0 of 16 across two sessions -- the trough
the earlier entries describe -- and this round did not photograph the thing it
was built to.

| run | env | presents at 20/26/32 s |
|---|---|---|
| C1 | control, 1 busy loop | 79 / 85 / 91 |
| T1 | `CORDIAL_COND_PASSTHROUGH=1`, 1 loop | 102 / 108 / 114 |
| C2, T2 | control, passthrough; 2 loops | 91 / 97 / 103, both |
| C3, C4 | control, 2 loops | 88 / 94 / 100, 90 / 96 / 102 |
| C5, C6 | control, 2 loops | 103 / 110 / 116, 100 / 106 / 112 |

Two runs is not an A/B for the passthrough switch and nothing here claims it is.
That makes 26 signed-in launches today, counting the 18 before this session.

**What Cordial owns on the HTTP path.** The earlier entries treated everything
but `getaddrinfo` as the host's libc. Read from the override tables and the
engine's import list (`readelf --dyn-syms`), the Cordial-answered pieces are:

- **`pthread_cond_*` (all six the engine imports).** `bionic/pthread.rs` puts a
  128-byte heap glibc condition variable behind every engine `pthread_cond_t`
  with a lazy-init state machine in front. Every `HttpClient`, `HttpThreadPool`
  and `RBX Worker` wait passes through it. **The 2026-09-29 "waker" -- an
  `HttpClient` thread's `pthread_cond_broadcast` at `libroblox.so+0x241a6d8` --
  is this wrapper tail-calling glibc** (a `jmp` in the built binary, which is why
  the frame above glibc's was libroblox), so it was Cordial's code on that path
  and not "the host's libcurl/TCP stack". `sem_*` likewise (`sem_t` is 16 bytes in
  bionic and 32 in glibc). `pthread_mutex_*` and `pthread_attr_*` are not
  wrapped on x86_64.
- **`getaddrinfo`/`freeaddrinfo`** (`native/netdb_compat.cpp`): translates bionic's
  `AI_*` bits and `EAI_*` numbers, swaps the two pointers in `struct addrinfo`,
  copies the list. No shared state, no lock. One A record (128.116.51.3) on this
  host, IPv4 only.
- **Path calls** (`native/system_paths.cpp`): `/system` remap, and
  `realpath(path, NULL)` refused with `ENOTSUP` (the CA-bundle path, once per
  connection on an `HttpClient` thread). Deterministic.
- **The trust store**: `exe/cacert.pem` symlinked to the extracted APK asset in
  `load.rs::enter_run_dir`.
- **Cookies**: the engine calls `OnSetCookieHandler::onSetCookie` (jnivm, then a
  mutex and an atomic in `cookies.rs`) from its HTTP thread; the restore
  (`nativeSetMultipleCookies`) and the first jar read-back run on Cordial's main
  thread, the read-back at the first pump iteration of every run.
- **Small ones**: `__system_property_get`, `sysconf`, `__errno`, the FORTIFY
  forwards (`__poll_chk` and friends), signal-mask translation, the
  `vasprintf`/`getcwd(NULL)` refusals. No `[alloc]` refusal fired in eight
  runs, and the only stubs called were the two ZSTD ones.
- **Not Cordial's**: `socket`, `connect`, `poll`, `epoll_*`, `select`,
  `eventfd`, `fcntl`, `ioctl`, `getsockopt`, `send*`/`recv*` go to glibc.
  `__FD_SET_chk`/`__FD_CLR_chk`/`__FD_ISSET_chk` are stubs returning 0 and were
  not called in any of the eight runs.

**Checks made on those, all passing, none finding a defect.** `cargo test`
now has (a) `first_use_race_never_loses_a_wakeup`: 12,000 rounds of a fresh
all-zero cond and mutex, four workers, waiter and signaller racing the wrapper's
lazy init; a control that makes `pthread_cond_broadcast` a no-op fails it at the
60 s watchdog, so it can see a lost wakeup; (b) three `netdb_tests` through the
override table (bionic layout, `EAI_NONAME` as 8, 2,400 lookups on eight
threads). In the six control clients `tools/freeze-capture.py` decoded 92-94 live
wrappers each (none in the two passthrough clients, as it should be): none
referenced twice, none with waiters beside pending `g_signals`. That is the baseline a frozen client should be compared with.

**Two frozen-state signatures are healthy too, and one earlier claim needs
retracting.**

- *The looper census.* `devctl loopers` on all eight healthy clients reads
  `fds=1 [31:1:-]`, `events=9` (seven) or `6` (one), `since_event` equal to the
  process age, 315-484 million polls. The "spinning thread that has only seen
  nine events" in `docs/analysis/startup-freeze-capture.md` and in the
  2026-09-28 entries is what a healthy client looks like a minute in. Corrected
  in that file.
- *`CLOSE-WAIT`.* A healthy client's connection pool decays from 50 to 9
  `ESTAB` over three minutes and reaps what the server closes (`C4`, sampled
  every 30 s: one transient `CLOSE-WAIT` at 212 s, gone by 242 s). Sockets sitting
  in `CLOSE-WAIT` in a frozen client are ones nobody reaped; that says its network
  thread was not doing housekeeping, or was occupied, and is weaker than the
  2026-09-29 entry's "evidence of an actual stuck network completion".
  `INFERRED`: how long the frozen client's had sat there was not recorded.

**A new observation from the two old frozen captures that is not in any entry.**
In both `ctrl2` and `ctrl7` an `HttpClient` thread is inside `poll(nfds=2,
timeout=1)`: one syscall record each, and in `ctrl2` the same thread in `poll`
at both gdb samples 83 s apart, having used about 1% of a core (0.57 s of CPU
in the first minute, a 1 ms loop rather than a spin). In the six healthy clients held 100 s or more an idle `HttpClient`
sits in `poll(1 eventfd, 28-69 s)`, and the 1 ms form appears only while
transfers are running (`h2/F1` at 26 s: three fds; `C5` and `C6` at 60 s: three
and seven).
So in a frozen client curl believes **one transfer is still in flight, for
minutes**. Which socket, and its state, is exactly what nobody recorded;
`freeze-capture.py` now takes the fd array (many snapshots, because the loop
rewrites it every millisecond) and the `tcp_info` row beside it.

**What the healthy logs say about the wait, and what they refute.** In every
healthy run `Forcing finalize` to `~UgcExperienceController` takes 48-104 ms
(eight runs), with the finalize thread's log silent in between; in two of the eight it resumes 0.4 and
3.3 ms after a `PerformanceControlIXP` line on another thread, in the other six
there is no such line near it. A model that
the wait is teardown of the first Lua app's aborted HTTP requests does **not**
survive: `Http request aborted` warnings fall inside that window in four runs
and outside it in four, with the same wait either way. Nothing here says what
that thread is waiting for. The frozen `ctrl7` has the `PerformanceControlIXP`
line and no thread ever ends the wait.

**A discrepancy between the two kinds of specimen, not yet explained.** The
2026-09-28 reading of the `syscall()` futex wait as a generic pool primitive
stands, but the finalize thread in a *healthy* gdb-launched run (`rootcause4/F1`)
was seen in a glibc condition wait (`op 0x189`, an address in a
glibc thread arena, i.e. one of Cordial's backing objects), while in both frozen
specimens it is in the engine's own `syscall(SYS_futex)` park (`op 0x89`, a
128-byte-stride array). Those are different waits, and no run has yet shown
which one precedes which.

**Cookie read-back timing, checked and dropped.** The first read-back on Cordial's
main thread lands in the same 40 ms as the engine's `sync cookies from engine`
line, and in one frozen run (`ctrl7`) inside it. Across the runs with both
timestamps it overlaps in 1 of 3 frozen and 1 of 17 healthy (`T2`), and `ctrl2`
and `B` froze with the engine's line 230-430 ms *after* the read-back. It is
neither required nor sufficient. It was not tested with a switch, and there is
not one.

**Not done, and how to finish it.** `CORDIAL_COND_PASSTHROUGH=1` (x86_64,
`--host-libc`) removes the condition-variable wrapper for a same-binary A/B; a
freeze *with* it on would settle that the wrapper is not necessary, and only a
freeze will. `tools/freeze-capture.py PID OUTDIR` is written and has been run on
eight healthy clients and a dummy process, never on a frozen one. After
photographing a frozen client the useful poke, untested and not in the
repository, is `shutdown(fd, SHUT_RDWR)` from gdb on the socket the `HttpClient`
poll names: if startup resumes, the finalize thread was waiting on that
transfer. Spend a launch on it only with a specimen already captured.

## Open: the double Lua-app cycle is not a Cordial-side call, and a stale comment said otherwise for a month, 2026-09-29

Tasked with H1 ("does Cordial order or answer something differently from real
Android, causing a second Lua-app cycle that real Android doesn't take"), this
round checked the claim mechanically rather than re-guessing it, on existing
captures where possible so no launch budget was spent proving it.

**`docs/traces/waydroid-roblox-startup.log.gz` cannot answer this.** It is a
signed-out capture (`onAppReady: Landing`, never `RootSwitchNavigator`, never
`DID_LOG_IN`) taken on 2026-07-31. The "real Android and Sober essentially
never take the forcing-finalize path" claim two sections down is sourced to a
*Sober* comparison (`$S/sober-comparison.md`, a different session, 0/17), not
to this trace, and the distinction matters: a signed-out Android capture
saying nothing about `Forcing finalize` is not evidence either way about a
signed-in engine's own internal retry, because the signed-out path never
reaches the code in question at all. Whoever next wants the real-Android side
of this comparison needs a **signed-in** waydroid capture, which does not
exist yet.

**Cordial issues `nativeAppBridgeStartLuaAppDM` exactly once per default
launch, confirmed from `crates/cordial-runtime/src/bin/cordial-run/` and from a
live log** (`$S/rootcause4/F1/stdout.log`, a healthy run,
`CORDIAL_STARTUP_RETRY` unset): the string `Lua app DataModel started`
appears once. The engine's own log for that same run nonetheless shows the
`gameLoadedCallback`/`APP_READY PlatformAccountRouter/Startup/Home/
RootSwitchNavigator` sequence **twice**, with `DID_LOG_IN` only after the
second pass — exactly the "0-old" 2026-08-24 finding two thousand lines below,
reconfirmed on today's binary. `looper::STARTUP_RECOVERY`, the only Cordial
code that would re-issue the call, is gated behind `startup_retry_enabled()`
(`CORDIAL_STARTUP_RETRY`, off by default and "must stay off" per its own
comment) and never fires in these runs. **This settles the strongest form of
H1: the second cycle is not caused by Cordial calling into the engine twice.**
It leaves open the softer form — an ordering or answer difference that
changes whether the engine's *own* internal retry succeeds — which is the
open question the rest of this file already tracks and this round did not
move further (see below).

**`~/Projects/mocktail`'s own handling of this exact native call is
corroborating, not decisive.** `src/legacy/legacy_runtime.cc` wraps every
call to `nativeAppBridgeStartLuaAppDM` (three mutually-exclusive env-selected
calling positions: before `StartApp`, inline, or after it — not three
sequential retries) in `sigsetjmp`/`siglongjmp` recovery tied to a
`g_stage6_empty_gl_helper_returns` counter, and a large SIGSEGV-handler-based
patch mechanism for a "Stage6 GL" null-deref loop nearby. That mechanism is
about GLES/EGL scratch-queue null derefs during rendering setup, a different
subsystem from Cordial's Vulkan path and from the `UgcExperienceController`/
finalize wait this file's other entries have localised — so it is **not** the
same bug, and should not be cited as one. What it does show is that a second,
independent from-scratch Android-native-loader project needed heavyweight
crash recovery around this same native call regardless of *which* position it
called it from, which is mild supporting evidence that the engine's own
bootstrap machinery is fragile off real Android generally, not that a
particular Cordial ordering is the lever. No ordering guidance was found to
adapt from mocktail's cookie/identity restore path either — it stores cookies
in a plain file (`auth_runtime_composition.cc`) rather than facing the
keyring-timing questions Cordial's own cookie restore comments already
resolved (see `crates/cordial-runtime/src/bin/cordial-run/`'s `CORDIAL_COOKIE_PROBE`
comment).

**A stale comment was found and fixed.** The `CORDIAL_BRIDGE_DELAY_MS` comment
in `load.rs` (added around the 2026-08-24/25 timing investigation) stated as
established fact that "a run that freezes reaches every startup milestone
earlier than one that does not" and that load reduced the freeze rate. Both
claims are retracted a few hundred lines below in this same file ("RETRACTED:
frozen runs are not the fast ones", "Load is not it") on larger, interleaved
samples — the apparent gap was Simpson's paradox from pooling `LOAD` arms
that themselves shift startup speed, and the freeze rate drifts in
minutes-long bursts independent of code. The comment had been repeating the
retracted claim as fact for over a month, through four further investigation
rounds, and it was handed to this round's brief as an "established" fact
verbatim. Fixed in this round's commit; the knob itself is kept, unchanged,
as a cheap lever for a future timing idea. **This is the failure mode
AGENTS.md's documentation section warns about, not a one-off: a comment that
lies costs more than no comment, and it costs more the longer it survives
being asked about.**

**H2 (the CLOSE-WAIT socket ownership question) got no signal this round.**
Eight signed-in `CordialTest` launches, spaced >=90s apart, all confirmed
signed in (`cachedUserId:11400949329` restored, no `DID_LOG_OUT`, presents
growing on a `devctl info` pair taken 6s apart) and all reached
`HOME_PAGE_INTERACTIVE` — 0/8 frozen, an all-healthy burst of the kind this
file's "Load is not it" section already documents happening independent of
any code change. No new evidence on which thread owns the `CLOSE-WAIT`
sockets' epoll registration; the question stands as the 2026-09-29 entry
below left it. A capture-ready harness for it
(`ss -tnpe` + per-fd `/proc/<pid>/fdinfo` + per-thread
`/proc/<pid>/task/*/syscall`, triggered on a `devctl info` pair showing
presents flat and `sync cookies from engine` already logged) exists for next
time but was never exercised against a frozen specimen.

## Fixed: a blank screen (signed in and signed out alike) traced to the wrong settings document, 2026-09-24

A live Roblox rollout put the default AGDK startup path onto a single-cycle
render with no `Forcing finalize` and a flat grey screen — signed in and on a
brand-new signed-out profile alike, every launch, for roughly the two hours
it was measured. `client_settings.rs` has fetched
`clientsettingscdn.roblox.com/v2/settings/application/**AndroidApp**` since
it was written (2026-07-31); the engine's own `DynamicFastVariableReloader`
asks for **`GoogleAndroidApp`** instead, over a different, compressed
endpoint. `docs/analysis/flag-init.md` §23.4 found the two documents differ
(441 values, 2026-08-20) and called switching "worth correcting on its own
terms... but a separate change" — deferred, not rejected, because the
storage bug it was chasing then tested negative either way.

Measured: signed-out throwaway profile, `AndroidApp` 10/10 blank,
`GoogleAndroidApp` 10/10 Landing, delivery mechanism (`--client-settings`
versus the normal cache) isolated and shown not to matter — content is what
matters. Timestamps ruled out a race between delivery and the engine's own
live re-fetch. Signed in on `CordialTest`, 3/3 reached real Home in a single
cycle (screenshot-verified: username, friends list, recommended games) —
Sober-shaped, no placeholder-swap needed at all when the document handed
over is the right one.

**Fix**: `client_settings.rs` fetches `GoogleAndroidApp` by default now.
`CORDIAL_ENGINE_SETTINGS=0` reverts to the old `AndroidApp` endpoint, kept
because a future rollout could reverse which one works and nothing here can
tell that from either document's shape alone. Cordial's own flag overrides
(`apply_overrides`) still apply on top either way — reconfirmed live with
the existing `DFFlagRbxTransportUseRtcioRna` control.

**Unverified**: whether this was a transient rollout incident or something
that recurs; whether the classic two-cycle placeholder-swap freeze (the
`FROZEN` bucket lower in this section, unrelated to this blank-screen
symptom) is affected one way or the other by fetching the engine's own
document instead of Cordial's — not measured, only the blank/Landing split
was.

## Open: the missing-AGDK-command theory is refuted live, and the wait is confirmed to be inside the engine, 2026-09-28

Reproduced on `8c85be7` + this session's own `devctl redraw` addition, `just
build toolbox`, signed-in `CordialTest`, nested headless sway, `taskset -c 0`
on the client process (no separate CPU hog): one clean capture of the
documented signature, unchanged from 2026-08-26 — `loopers` on the frozen
client read `tid=<engine> fds=1 [31:1:-] polls=1115187357 events=9`, i.e. the
AGDK `native_app_glue` thread spinning on `ALooper_pollOnce(timeout=0)`
against its own command pipe (`ident=1` is `LOOPER_ID_MAIN`), nine events
delivered, `presents` fixed at 1. `gdb thread apply all bt`, twice 90s apart,
both show the spinning thread in `looper::looper_poll_once` at 98-100% of a
core (`crates/cordial-runtime/src/android/looper.rs:1794`), matching the
2026-08-26 capture exactly.

**The "one missing command" theory (the `redraw` script action added in
09d315b, never run before this session) is refuted as a recovery mechanism,
by direct live test.** A `redraw` verb was added to `devctl` (`Cmd::Redraw` in
`crates/cordial-runtime/src/devctl.rs`, tested by
`devctl::tests::redraw_verb_queues_exactly_one_redraw_command`) specifically
so the same `onSurfaceRedrawNeededNative` call the script action fires blind
at a fixed time could instead be fired at an already-wedged client, with no
guessing about timing. Sent once: the looper census's `events` counter went
9 -> 10 and `since_event` reset to 0, proving the command was delivered and
consumed — and `presents` stayed at 1. Sent ten more (`events` 10 -> 20) and
then a `fullscreen`/`windowed` cycle, which drives a real resize and pulls in
far more command traffic than one redraw grant (`events` on both loopers
jumped by 67-75 in one shot): still `presents=1`, no new engine-log line, no
`~UgcExperienceController()`. **The spinning thread accepts and processes
every command handed to it and none of that unwedges anything.** Whatever it
is waiting for is not "one more Android lifecycle event" — this is now a
result, not an inference, and 09d315b's redraw action can be read as
"attempted as a recovery, refuted" rather than merely "not yet run". Whether
firing it *before* the wedge (rather than after) changes anything is a
narrower, separate claim — see below.

**The keyring/secrets-block theory (`freeze-root.md`, flagged there as
"unverified by this session") does not hold either, on this capture.** The
full 69-thread backtrace shows `cordial-secrets` (`crates/cordial-shell/src/
secrets/keyring.rs:155`) parked in `Receiver::recv` on its own `mpmc` job
channel — a worker idly waiting for the *next* request, indistinguishable
from a healthy idle pool, not a thread stuck mid-transaction. No thread in
the census (workers, `HttpClient`, `HttpThreadPool`, `RBX Worker A`-`P`,
`gmain`, `pool-spawner`, asset cache threads) shows anything but an ordinary
blocking wait on its own condvar/fd. There is no visible lock-ordering cycle
anywhere Cordial's own code or the OS can see.

**Where the wait actually is, confirmed rather than inferred this time**: the
engine's own player log. Healthy and frozen runs are identical through
`Forcing finalize experience coordinator with state 1` ->
`UgcExperienceController: finalize: Did not finalize due to state.` (same
millisecond in both). A healthy run then logs
`UgcExperienceController::~UgcExperienceController()` about 48ms later — with
nothing from Cordial's own side logged in between that could have caused it —
followed by a second `vkCreateSwapchainKHR` at a new size, `sync cookies from
engine`, `DID_LOG_IN`. A frozen run never logs the destructor. Both reach
`sync cookies from engine` (1.185s healthy, 1.338s frozen — comparable), and
then the frozen run's engine log **stops outright**: no further `FLog::` line
of any kind, from any subsystem, for as long as the process was left running
(228s in this capture). This confirms the "next instrument has to see into
that gap" note from the 2026-08-24 entry below, and answers it as far as
external instruments can: the retry that either succeeds or does not is
private to `UgcExperienceController`/`SingleSurfaceApp` inside `libroblox.so`,
with no OS-visible primitive (no futex, no held lock, no blocked syscall
anywhere else in the process) standing in for whatever internal condition it
is testing. **AGENTS.md's rule against reasoning from a disassembly is why
this is the floor of what can be said here without further engine-side
evidence** (a future real-Android capture that logs the same coordinator's
internal state, or a mocktail comparison of the same class, are the two
routes that stay inside the rules).

**A small, inconclusive prevention arm**: firing `redraw` continuously every
50ms for the first 3 seconds, from process start (rather than at a wedged
client), interleaved with plain controls, same `taskset -c 0`: control 1/4
FROZEN, early-redraw 0/2 FROZEN. Too few runs to read as evidence either way
at the ~30% historical base rate — 0/2 is within noise — and it is reported
only so nobody re-spends launches re-deriving it. Given the recovery result
above, there is no remaining mechanistic reason to expect this would help;
it was tried anyway because it was cheap and the timing-sensitivity note in
09d315b's commit message had not been tested.

`crates/cordial-runtime/src/devctl.rs`'s `redraw` verb is kept regardless of
this result — it is a real diagnostic capability (ADR-019), independent of
whether this particular hypothesis panned out.

## Open: the spinning AGDK thread is not the wait; found and named the thread that is, 2026-09-28 (later)

No `perf` binary exists on this host or in the `cordial` toolbox
(`perf_event_paranoid=2` either way), so this used repeated/targeted `gdb`
attaches and direct `/proc/<pid>/task/<tid>/{wchan,syscall}` reads instead.

**The spinning AGDK thread's own behaviour is fully explained by Cordial's own
`BACKOFF_AFTER_PRESENTS` gate and is not itself informative.**
`crates/cordial-runtime/src/android/looper.rs:1775-1784`: once
`glcount::QUEUE_PRESENT >= 120` (a constant, `BACKOFF_AFTER_PRESENTS`) *and*
the poll has come back empty enough times in a row, the zero-timeout poll
takes a `nanosleep` branch instead of `epoll_wait` — this is the documented
idle backoff, working as designed. Sampled the same thread (by its `ident=1`
looper registration, i.e. the AGDK `native_app_glue` command-pipe owner) on a
healthy client with `presents` past 120: 30/30 gdb samples land in the
`nanosleep` branch at `looper.rs:1784`. On a frozen client, where `presents`
is stuck at 1 and never reaches 120, the same thread is permanently in the
`epoll_wait` branch at `looper.rs:1794` instead — not because anything is
different about *that thread*, but because the gate it reads
(`QUEUE_PRESENT >= 120`) can never pass while presents are stuck. This closes
off "the spinning thread is waiting for something" as a lead on its own
terms: it is a downstream reflection of the stall, reading a Cordial-side
counter, not a cause.

**Found and named the actual blocked thread, by correlating the engine's own
log with `gdb`'s thread list.** The engine's FLog CSV format's third field is
a truncated hex thread-pointer (the low 32 bits of the `pthread_t`/TLS
address printed by `gdb`, leading zero dropped). The thread that logs
`Forcing finalize experience coordinator with state 1` /
`UgcExperienceController: finalize: Did not finalize due to state.` /
`Lua app running status has been updated to true` matches, on two
independent frozen captures (`ctrl2` and `ctrl7`, different ASLR layouts),
one specific `LWP` — generically named `"Main"`, indistinguishable by name
from a dozen other threads, but identifiable this way with no guessing:

```
ctrl2: engine log thread id a7fc6c0  -> gdb Thread 53 (LWP 1370557) "Main"
ctrl7: engine log thread id a16d6c0  -> gdb Thread 53 (LWP 1427306) "Main"
```

**That thread is genuinely blocked on a futex, not spinning, in both
captures, with an identical signature:**

```
ctrl2 (LWP 1370557): syscall 202 0x7f0b67142dcc 0x89 0x3 0x0 0x0 0xffffffff 0x7f0b0a7f9dc8 ...
ctrl7 (LWP 1427306): syscall 202 0x7fb9a4b2244c 0x89 0x3 0x0 0x0 0xffffffff 0x7fb90a16adc8 ...
```

`syscall 202` is `SYS_futex`; `0x89` is `FUTEX_WAIT_BITSET_PRIVATE`; `val=3`;
`timeout=NULL`; `val3(bitset)=0xffffffff` — the standard shape of an
unconditional condition-variable wait, called through a bare `syscall()`
(gdb frame #0, not glibc's `__syscall_cancel_arch` path), meaning this is the
engine's own bundled wait primitive, not anything routed through Cordial's
host-libc pthread shim (`crates/cordial-runtime/src/bionic/pthread.rs` has no
raw `futex`/`syscall(` call anywhere in it — checked directly, this is not a
shim bug). **On `ctrl7`, the identical syscall record — same address, same
`val`, same `val3` — was read twice, 89 seconds apart, with nothing in
between.** Not a fast retry loop that happens to look the same on two
snapshots: the same single syscall, unresumed, for at least 89 seconds. gdb's
own backtrace for this thread is otherwise all bare `libroblox.so` offsets
(`??`), so no more than this can be said about what object it is without
disassembling the engine, which AGENTS.md forbids.

**A second, independent discriminator, from the real-Android trace**: every
`SingleSurfaceApp` init cycle logs a `Register rendering frequency during
startup.` / `Restoring rendering frequency to normal.` pair
(`docs/traces/waydroid-roblox-startup.log.gz:1085,1304`; this pair exists on
real Android too and is unrelated to any freeze there, since real Android and
Sober essentially never hit `Forcing finalize` at all). **Healthy Cordial
runs log this pair twice** (once per init cycle, matching the two-cycle
startup); **frozen runs log it exactly once** and never again. This is
consistent with, not independent of, the destructor-never-fires finding
already recorded above — cycle two's own init sequence, gated behind the
finalize retry succeeding, never gets far enough to register its own
frequency pair — but it is a second, cheaply-checked marker for the same
divergence that does not need a debugger.

**mocktail was checked and does not model this.** Nothing under
`~/Projects/mocktail` references `SingleSurfaceApp`'s startup finalize path;
its one hit for these terms (`tests/network_readiness_gate_test.sh`) is a
game-*join* validator fixture, a different stage entirely, and its own
`UgcExperienceController: finalized` line there is the terminal, successful
case with no retry modelled.

**Where this leaves it**: the wait is confirmed real (not a busy spin dressed
up as one), confirmed stable across 89+ seconds with zero spurious wake, and
confirmed to be the engine's own internal wait primitive rather than
anything in Cordial's pthread shim. What it is waiting for, and who holds the
other end, is not observable without either disassembling `libroblox.so`
(ruled out) or a source-level comparison this session did not have — the
Java/C++ classes involved (`SingleSurfaceApp`, `UgcExperienceController`) are
Roblox's own, not documented in `docs/traces/` beyond log-line order. No fix
is proposed this round because none of the mechanisms tried are load-bearing
on it; shipping one anyway would be a guess. **Next measurement, if someone
continues this**: a single, minimally-perturbing `gdb` watchpoint on the
futex word's exact address (already known from `/proc/.../syscall`, no
search needed) set the instant a fresh launch's PID exists, left running
un-attached until the 0.9-1.5s divergence window, then one attach to read
whether the word's value ever changed — this would show whether *anything*
ever calls `FUTEX_WAKE` on it, without the repeated-attach perturbation risk
a sampling profiler would carry over that exact window.

## Open: named the wait's own code, confirmed it is generic pool machinery, 2026-09-28 (later still)

**Module+offset, via `/proc/<pid>/maps`, not disassembly.** On a frozen `Main`
thread's full `gdb bt`, every frame maps cleanly:

```
#0  libc.so.6                          (syscall())
#1  libroblox.so+0x29c9687             executable (r-xp) -- the real caller
#3  libc.so.6                          (a wrong gdb heuristic guess, see below)
#4  libroblox.so+0x29d3e1c             executable (r-xp) -- plausible next frame up
#5  anon heap, file_offset 0x2396c0    rw-p -- NOT a return address
#6  libroblox.so+0x2e434b0             executable (r-xp) -- unreliable past this point
#7  anon heap, file_offset 0x2000f00   rw-p -- NOT a return address
#8  libroblox.so+0x713ab00             rw-p (DATA segment, not code) -- NOT a return address
```

Only frames #1 and #4 are trustworthy: return addresses must point into
executable code, and #5/#7 (writable anonymous heap) and #8 (libroblox.so's
own writable data segment) are stack-scan artefacts from a stripped binary
with no reliable unwind info -- the same limitation AGENTS.md already
documents for this engine's frames. **The wait is issued from
`libroblox.so+0x29c9687`, full stop** -- not a separate `libc++_shared.so`
(there is none; `/proc/<pid>/maps` lists exactly one Roblox-side object,
the single 108MB `libroblox.so`, confirming the engine statically links its
own C++ runtime), and not any Cordial binary.

**Confirmed against `build.rs`, as asked: cordial-linker-sys compiles none of
bionic's futex users.** `third_party/mcpelauncher-linker/CMakeLists.txt`'s
`linker` target source list is `bionic/linker/*.cpp` plus a handful of the
port's own `core/base`/`core/liblog` helpers, `bionic_call_ifunc_resolver.cpp`,
`async_safe_log.cpp`, and `bionic/libdl/libdl.cpp` -- no
`pthread_cond.cpp`/`pthread_mutex.cpp`/`pthread_once.cpp`/`semaphore.cpp`, and
no `__cxa_guard` anywhere in it. Cordial's own
`crates/cordial-runtime/src/bionic/pthread.rs` has no raw `futex`/`syscall(`
call either (checked directly, not inferred). This wait is not something
Cordial builds, forwards, or could have a shim bug in.

**`strace -f -tt -e trace=futex` was tried first, as suggested, and rejected
on measurement, not guess.** Wrapping the launch stalled the whole client at
`bootstrapTheApp_:` for over 60 real seconds where an untraced run reaches
`Home` in under two -- a demonstrated 60x-plus slowdown from tracing every
futex call across every thread of a ~65-thread process, unusable for
observing a race this timing-sensitive.

**Switched to a `gdb` breakpoint on the wait's own return address
(`libroblox.so+0x29c9687`), which is genuinely cheap (a static code patch,
not a syscall trace) -- run twice, both healthy, both replicate the same
shape**: two "RBX Worker" peers (`A`/`B` both times) wake simultaneously at
that exact PC. This is real and repeatable, but **it is not evidence about
the specific `Forcing finalize` thread's own wake, and saying so would have
been the wrong conclusion.** Correlating engine-log thread IDs the same way
as the previous entry: in both captures the thread that actually logs
`Forcing finalize experience coordinator` is a *third*, differently-named
`LWP` (`"Main"`, distinct from either `A` or `B`) — the breakpoint, being
unconditioned on the futex address argument, caught the *first* thread(s) to
resolve *any* wait through this shared code path, which fires very early
(before `Forcing finalize` is even logged) for what is evidently a generic,
heavily-reused "pool worker: wait for the next job" primitive — the same
`libroblox.so+0x29c9687` PC recurred in **36 of the ~65 threads** in one
frozen census (every plain `"RBX Worker A"`-`"P"` slot, several `"HttpClient"`
/ `HttpThreadPool`-adjacent names, and the `"Main"`-named finalize thread
itself), all sharing one generic wait implementation with different objects
as arguments. Two independent replications is enough to trust the mechanism
(shared queue, `notify`-style multi-wake), not enough — and not the right
instrument — to name who wakes *this specific* futex.

**What would actually isolate it, not attempted this round (launch budget
exhausted at 16/16 for this task)**: a breakpoint at the wait's *call* site
(one frame further down, where `rdi`/`rsi` still hold the raw `futex(2)`
arguments before the kernel is entered) with a `condition` on `$rdi` equal to
the address recovered live from `/proc/<pid>/task/<tid>/syscall` the moment
`Forcing finalize` is seen in the engine log — or the plain hardware
watchpoint recommended in the previous entry, which needs no call-site
address at all and reports the writing thread directly. Both are cheap
(static breakpoint / debug-register trap, not syscall tracing) and were not
reached only for lack of remaining launches.

**Where the chain ends, with the evidence for it**: the wait is real, stable
(unchanged over 89+ seconds, `docs/NEXT.md`'s previous entry), issued from
inside `libroblox.so` through a generic thread-pool primitive that Cordial
neither implements nor can be missing a call for (confirmed against
`build.rs`/`CMakeLists.txt` and `bionic/pthread.rs` directly), and every
other Cordial-observable subsystem checked across three separate frozen
captures this task (secrets/keyring, HTTP, the AGDK looper, JNI-registered
natives) stays idle and unimplicated. **This ends inside the engine, with no
Cordial-visible dependency identified** — which is the answer the coordinator
asked for in that case, not a stopping point chosen for convenience.

## Open: named the waker -- an HttpClient thread's `pthread_cond_broadcast` -- and found a second, simpler freeze shape, 2026-09-29

Used the exact instrument the previous entry asked for: on a live launch,
poll the new engine log for `Forcing finalize experience coordinator`,
extract its truncated-pthread-pointer thread-id field the instant it
appears, map it to an `LWP` via `gdb`'s thread list, read that thread's own
`/proc/<pid>/task/<tid>/syscall` for its exact futex address, and arm **one**
hardware watchpoint on that word (`watch *(int *) ADDR`, cheap -- a debug
register, not a syscall trace) via a single `gdb --args` session that starts
paused at library-load and only engages the watchpoint reactively. Detection
to watchpoint-armed took 5-14ms in the runs that worked, and the watchpoint
fired within 14ms of being armed both times it was in place before the
natural resolution -- fast enough that the intervention itself does not look
like it is racing the event, though see the "who exited before I could
check" paragraph below for the failure mode this exposed.

**Two clean, fully replicated hits, byte-identical (gdb disables ASLR for a
process it launches itself, which is why the addresses below repeat exactly
and is worth knowing before anyone reads too much into two runs landing on
the same number):**

```
run 1: Thread 23 "HttpClient" hit Hardware watchpoint: *(int *) 0x7fff4c001930
       Old value = 0 / New value = 1
       0x00007ffff674d855 in pthread_cond_broadcast@@GLIBC_2.3.2 () from libc.so.6
       caller: libroblox.so+0x241a6d8
run 2: Thread 23 "HttpClient" hit Hardware watchpoint: *(int *) 0x7fff4c001930
       Old value = 0 / New value = 1
       0x00007ffff674d855 in pthread_cond_broadcast@@GLIBC_2.3.2 () from libc.so.6
       caller: libroblox.so+0x241a6d8   (identical address, identical offset)
```

**The finalize thread's futex is woken by an `HttpClient` thread calling
`pthread_cond_broadcast`.** Both runs went on to reach `Home` normally
afterward, confirming the watchpoint's own presence did not itself prevent
the healthy outcome it caught.

**The technique has a real failure mode, and it cost several launches to
find rather than to guess at.** In three other runs, the same thread-id
extracted from the log matched *no* thread gdb could see, even after 30 more
breakpoint-driven checkpoints. The likely reading: whatever thread runs this
specific retry is a one-shot worker that exits once its task completes, and
a *healthy* run resolves and tears that thread down faster than this
pipeline's own detect-then-attach latency in most cases -- meaning the
technique reliably catches the wake only when it is slow enough to still be
in flight, which is a real form of survivorship: what gets caught skews
toward the (still perfectly genuine) slower half of healthy resolutions.
Labelled **INFERRED**: no run was slowed down deliberately to confirm this is
*why* the thread was gone rather than some other cause.

**A live frozen specimen, caught by accident while chasing a match, turned
up a second, simpler failure shape that has not been on record before.**
This run's engine log never logged `Forcing finalize experience coordinator`
at all -- the whole retry/finalize apparatus this task has spent three
rounds on never engaged -- and it still froze, stopping one line after `sync
cookies from engine`, `presents` fixed at 4. The thread that logged that
line (`HttpClient`, a different one from the waker above) is *itself*
blocked in `pthread_cond_wait` at `libroblox.so+0x241d9dc` -- 0x3304 bytes
(about 13KB) from the waker's own `pthread_cond_broadcast` call site above,
consistent with both being part of the same networking module's wait/signal
pair rather than a coincidence. **Independent, OS-level corroboration that
this is a real stall and not merely a slow one**: `ss -tnp` on the live
process showed three sockets to `128.116.51.3:443` sitting in `CLOSE-WAIT`
-- the remote end already sent its close, and the local side never finished
processing it -- while the process's two `RBX IoEvLoop 0` threads sit in an
otherwise perfectly ordinary `epoll_wait`. Nothing here says which thread
owns those three sockets' epoll registration, or why their close was never
serviced; that is the next thread to pull, not a conclusion reached.

**Where this leaves the chain**: the waker is named (an `HttpClient` thread,
`pthread_cond_broadcast`, `libroblox.so+0x241a6d8`) and replicated twice.
Recursing *its* own wait one level further landed inside the same
networking module, on a `pthread_cond_wait` whose completion is plausibly
gated on real socket I/O -- and a live frozen specimen shows real,
unprocessed `CLOSE-WAIT` sockets, which is evidence of an actual stuck
network completion, not an artefact of the debugger. **This still ends
inside the engine and the host's own libcurl/TCP stack** (`--host-libc`
means these calls resolve to the host's real networking libraries, which
Cordial does not implement or intercept) **as far as this round's launch
budget allowed tracing it.** No fix is proposed: nothing pulled on this
thread is Cordial's to fix yet. The concrete next step is to find which
thread owns the three `CLOSE-WAIT` sockets' epoll registration on a fresh
frozen capture, and to check whether Cordial's own path to the host's
resolver/TLS stack (rather than the generic host-libc forwarding this
project already relies on) has any observable difference between the
socket's two endpoints and a healthy run's equivalent connection.

## Open: the startup freeze has a second failure on the other side of it, 2026-09-17

Four things were measured on `4c9d1b5`, built with `just build toolbox`, all on
the signed-in `CordialTest` profile with one client on the machine at a time.
The survey is `tools/startup-freeze-survey.sh`; the copies that ran, the logs,
the screenshots and the scorer are under the session scratchpad at
`agdk-combo/` (`classify.py`, `flatness.py`, `divergence.md`).

**The freeze does not need a nested compositor.** Ten launches an arm: signed
in 7/10 frozen in nested sway and 4/10 on the host GNOME session, signed out
0/10 and 0/10. `docs/analysis/startup-freeze-capture.md` is corrected in
`32f3abc`; its 0/7 on the host was too few launches. Sign-in is the variable.

**mocktail's default AGDK combination removes the freeze and replaces it with a
blank window.** mocktail keeps `initializeNativeCode` and skips both the AGDK
surface natives and the lifecycle natives; its two gates default to 0
(`legacy_runtime.cc:2873`). Cordial can be put in that state today with
`CORDIAL_SKIP_AGDK_SURFACE=1 CORDIAL_SKIP_AGDK_LIFECYCLE=1`. Fifteen runs an
arm, interleaved:

```text
control                6/15 frozen   0/15 blank   9/15 reached Home
surface+lifecycle off  0/15 frozen  15/15 blank   0/15 reached Home
```

Fisher one-tailed: frozen p = 0.0169, reached-Home p = 0.0007. The blank runs
are not a partial render. The engine reaches `app ready: RootSwitchNavigator`
and presents at 240/s, and the screenshot is one flat colour plus the FPS
overlay, identically in all fifteen (modal fraction 0.981 +/- 0.0001 against
0.517 on a healthy control). **The present-count verdict scores every one of
them HEALTHY**, so any future arm needs a screenshot check as well.

**What separates them is one cycle.** Every control run, frozen or good, runs
`[FLog::SingleSurfaceApp] initializeWithAppStarter` a second time and then logs
`StartupController started: stage`. No run with the AGDK natives skipped ever
gets that second cycle, in 15 of 15. So something in the AGDK surface or
lifecycle block is what starts the Lua app, and that same block is where the
freeze happens. Dropping it is not a fix on its own.

**Frozen runs stop at a known line.** 6/6 frozen controls end at `Forcing
finalize experience coordinator` -> `Did not finalize due to state.` ->
`StartupController started` -> `sync cookies from engine`, with
`~UgcExperienceController()` absent. 9/9 good controls log the same abort and
then continue through `~UgcExperienceController()` to a third init. This
repeats the 2026-08-24 discriminator on today's build.

**Real Android does not need any of it.** In
`docs/traces/waydroid-roblox-startup.log.gz` around lines 1085-1140 the order
at Home is `surfaceCreated`, "Start the lua app",
`setTaskSchedulerBackgroundMode() enable:false context:ASMA.start`,
`nativeAppBridgeV2StartApp:`, then `startLuaApp` / `returnToLuaApp` /
`replaceDataModel` / `RenderView created`, then `StartupController finished
starting: stage = 2`. No GameActivity native is called anywhere in the
capture. The app bridge starts the app **after** the surface exists.

**Next step, and what it is not.** Re-issue the app-bridge start in Android's
order on top of the skipped-AGDK state, after the surface is delivered, behind
an env switch, and score arms on FROZEN / BLANK / STARTUP-HANG / GOOD rather
than on presents. **That next step was taken on 2026-09-18, and all three arms are refuted.**
Six runs an arm, interleaved with controls, same profile and harness: arm A
re-issued `ASMA.start` and `nativeAppBridgeV2StartApp` after surface delivery,
arm B moved the existing calls after it instead of duplicating them, and arm C
replayed a pause/resume cycle whose natives are logged as having fired 6/6.
Every one of the eighteen runs was blank, on the same screenshot signature as
the plain skipped-AGDK state (modal fraction 0.981), with one
`initializeWithAppStarter` cycle and no `StartupController started` in any of
them. Controls reached Home 6/6 in the same batches. So the app-bridge start
is not what is missing: re-ordering or repeating it changes nothing. The diffs
and the draft ADR are in the scratchpad (`freeze-fix.diff`,
`ADR-draft-lua-app-start.md`); nothing was committed.

`nativeAppBridgeV2StartGameWithParam` was assessed and not attempted. It takes
a 24-field `StartGameParams` object (`placeId`, `userId`, `joinRequestType`,
`accessCode` and more), and at Home there is no game being joined, so every
field would be invented rather than observed.
`nativeAppBridgeV2StartGameWithParam` was suggested as the call to try and is
the wrong one to start with: it is a game-session call and it does not appear
in the Home trace.

**The lifecycle split, 2026-08-27**, fifteen runs an arm on a signed-in profile.
Skipping all three lifecycle natives took the present-freeze from 9/15 to 2/15
(Fisher one-tailed p = 0.011), but counting every shape of stall it was 4/15
against 9/15 (p = 0.14), two of them a new hang on the Startup screen, and
`StartupController started: stage` was never logged. `onStartNative` and
`onResumeNative` block in `android_app_set_activity_state`;
`onWindowFocusChangedNative` does not. Dropping only the blocking pair froze
0/15, only the non-blocking call 0/15, neither 13/15, so waiting on the
acknowledgement is not what freezes. Skipping either of the two halves
(surface, lifecycle) also took it from 13/15 to 0/15 (p = 1.75e-06), with a
blank window that the present-count verdict scores healthy.

**Ruled out, and not to be re-run:** every single-group AGDK skip (state-only,
focus-only, lifecycle-only, surface-only) is blank; the blocking-acknowledgement
account is refuted at 0/15 against 0/15 (the lifecycle split, below);
`CORDIAL_SKIP_AGDK=1` dies on `Can't initialize the TaskScheduler before flags
have been loaded`, and that path never calls `nativeInitClientSettings`,
`nativePostClientSettingsLoadedInitialization3` or
`nativeInitializeNativeFlags` at all, so the crash is that gap rather than a
conflict between skipping AGDK and loading flags.

## Recovery and a settings-race prevention attempt, both measured, 2026-09-18

Prevention stays out of reach; recovery has a real but unproven candidate.
Full data and method: `$S/freeze-recovery.md`.

**`CORDIAL_STARTUP_RETRY=1` re-confirmed harmful, n=10 pairs against a fresh
`d61375b`+`just build toolbox` binary.** This switch already carried a
"must stay off" warning from a single anecdotal run on 2026-08-25
(`b4368c1`); this session re-ran it properly. It fired 5 times across 10
frozen-fated launches and **5 of 5 hung identically**: the announcement
("Expect this to be the last line: the call does not return") is the literal
last line of the log every time, confirmed by line count, not just eyeballing.
`nativeAppBridgeStartLuaAppDM` never returns. Present-count FROZEN rate was
unchanged by the switch (control 4/10, retry 5/10, Fisher p=1.0) — it cannot
touch the initial freeze, only make it worse once it has happened. Left off.

**A settings/flags race was floated as the prevention mechanism and refuted
by measurement.** A concurrent session's Sober comparison
(`$S/sober-comparison.md`) found Sober's engine never once logs `Forcing
finalize experience coordinator` in 17 signed-in launches (0/17), where every
signed-in Cordial run — good and frozen alike — logs it exactly once; the
hypothesis was that Cordial's flags/settings handshake only lands ahead of
the app bridge when it wins a race against the engine's own asynchronous
`bootstrapTheApp` (measured elsewhere at 0/75 winning it), and that losing
that race is what puts a run on the retry-dependent path. `CORDIAL_SYNC_BOOTSTRAP=1`
(`load.rs`, right before `initializeNativeCode`) tests this directly: it calls
the existing, already-idempotent `run_bootstrap()` synchronously, so the
handshake is complete before the engine's own bootstrap thread is even
created — confirmed working exactly as designed in every run (the engine's
own later async delivery logs "already delivered" every time, no double
registration). **It made no difference.** All 4 runs tried still logged
`Forcing finalize experience coordinator` exactly once, the same as every
plain run, and 3 of 4 were FROZEN by the engine-log discriminator (the
present-count rule mis-scored one of those three as HEALTHY — `p10=1,p25=0`
slipped past `p10==p25`, another instance of the known false-negative). n=4
is not enough to rule the ordering fix out at a rate below its natural
variance, but it directly contradicts "a run that never asks for the retry
can never be stranded": Cordial's healthy runs already ask for the retry
every time, ordering fixed or not, and recover from it or don't for reasons
this change does not touch. **Left off, not pursued further with the time
available**; the real difference between Sober's clean single-pass finalize
and Cordial's is still open.

**`CORDIAL_STARTUP_SELFRELAUNCH=1`, a genuinely different kind of recovery,
mechanism verified, outcome unproven.** Rather than asking the wedged engine
to do anything (`CORDIAL_STARTUP_RETRY`'s mistake), this exits the whole
process and starts a fresh one, reusing the exact lock-handoff
(`Claim::hand_to`/`claim_for_instance`) already built for the shell-to-client
handoff — a client handing its own profile lock to its own successor rather
than a shell handing it to a client. Capped at one hop via `CORDIAL_RELAUNCHED`.
Verified working exactly as designed every time it fired: clean exit, new
PID, lock adopted by the child (confirmed by the child completing cookie
restore etc, which only happens once the lock is held), zero interference on
a healthy run (the gate never opens above `RECOVERY_MAX_PRESENTS`). n=20
pairs, signed-in `CordialTest`: control 6/20 FROZEN, selfrelaunch 3/20 FROZEN
— **but the relaunch only fired 3 times, and all 3 of those fired instances
still ended FROZEN**, because the freshly-relaunched attempt froze again too.
Zero observed recoveries. The arm's lower overall FROZEN count is explained
by fewer of its 20 first attempts freezing at all, not by the mechanism
rescuing any of the ones that did — a distinction the top-line 6/20-vs-3/20
number hides and the per-run log does not (`$S/freeze-recovery.md` has the
per-run table). Fisher p on the top-line number is 0.225 one-tailed and would
be the wrong thing to quote for this reason even if it were significant.
**Not shipped as default.** The mechanism is sound and safe (never fires on
a healthy run, cannot loop) but there is no positive evidence yet that a
second attempt succeeds more often than a first one would anyway — plausibly
because launches this close together are not independent (same machine load,
same freshly-torn-down engine state), which would mean an immediate
relaunch is the wrong recovery to make default even if teardown/bring-up
were free. Whoever continues this should get more relaunch-fired samples
before trusting a rate, and try a short delay before the relaunch as a
cheap next arm.

## 0-new. A freeze specimen that arrives AFTER the home page, 2026-08-30

A user's Flatpak run, reported from Discord, froze in a shape the sections
below do not describe, and two details in it are new. No backtrace: the process
was gone by the time the log reached us, which is the one thing to fix about
how these arrive -- `cordial_backtrace` on a live frozen client settles more in
thirty seconds than a log does in a day.

It did not fail to start. It reached `HOME_PAGE_INTERACTIVE` at 11:58:37.035,
signed in, drew **185 frames**, and only then stopped:

    11:59:10.162 [android] the engine has presented nothing for 6s after 185
    frames; rect=Some((0, 0, 3440, 1440)) placed=(0, 0) setpos=1 qcommit=1.
    The pump is still running, so this is not the idle throttle.

After that, nothing but the 15-second battery poll for five solid minutes. So
the process is alive, the looper is pumping, and the engine has stopped
presenting -- which is a different animal from the sections below, where the
app shell never reaches Landing at all. Whether it is the same underlying bug
arriving later or a second one is **not established**, and merging them would
be the mistake this file exists to prevent.

The two new details, both correlations and neither a cause:

**It follows the patch downloads immediately.** The last thing the engine says
before going quiet is

    11:58:37.258 I/DataModelPatchConfigurer in-app polling: downloading patch
      _InExperiencePatch assetId=80471914653504 assetVersion=12200
    11:58:37.273 I/DataModelPatchConfigurer in-app polling: downloading patch
      _UniversalAppPatch assetId=118593852151835 assetVersion=12252

and presents stop roughly 27 seconds later. Nothing here has looked at
`DataModelPatchConfigurer` before. It is worth knowing whether a client that
never polls for patches freezes at the same rate, which is a control somebody
can actually run.

**Cordial could not name a refresh rate.** First line of the run:

    refresh: 2 outputs differ and nothing here knows which the window is on;
    not naming a current rate

Two monitors at different rates, and an ultrawide 3440x1440 surface. Every
freeze measurement recorded in this file was taken on a single-output host. The
refresh path is honest about not knowing rather than guessing, so this is not
itself a bug -- but "the engine was told nothing about the refresh rate" is an
untested variable sitting right next to a presentation stall, and it is cheap
to test by forcing a rate.

**A third detail, from a second user on 2026-08-30:** *"first i had no
sensetivity option avaible and the next second it froze"*. The mouse-sensitivity
row missing from Roblox's own settings menu, and the freeze arriving
immediately after.

That ordering is worth more than either half. Every measurement in this file
treats the freeze as presents stopping -- a rendering symptom -- but a settings
menu that fails to populate its own rows is the engine's Lua app already
failing to do work, *before* anything stops being drawn. If that holds up it
moves the search earlier, away from the swapchain and towards whatever the app
shell is doing when it stops.

Unconfirmed and second-hand, so it is written here as a report and not as an
observation. The thing to establish is whether the missing row reproduces on
its own without a freeze following, which would make it an unrelated bug, or
only ever immediately before one.

Neither of the first two is a theory yet. They are things that were true of
these runs and have never been true of a measured one.

## 0-gdb. The frozen thread is parked on an empty pipe, holds no lock, and two
## things this file says about it are wrong, 2026-09-01

Three frozen clients caught and photographed under gdb on `CordialTest`
(roughly three freezes in eleven launches). §0 below ends by asking for exactly
this -- "look for what the engine's app thread holds while it sits in
`ALooper_pollOnce`" -- and the answer is **nothing**.

**It is parked, not spinning, and that is measurable rather than inferred.**
`cordial_loopers` twice, ten seconds apart, on a frozen client:

```
engine thread  polls 7,083,545 -> 7,083,744   199 in 10s = 20/s
pump           polls       721 ->       920   199 in 10s = 20/s
process CPU    2.60s -> 2.76s                 1.6% of one core
events=9 unchanged   wakes=0   since_event 35430 -> 45430ms
```

Twenty a second is exactly `BLOCK_CEILING_MS = 50`. The seven million polls are
accumulated from startup and are not still being spent -- reading the total
without a second sample is what makes this look like a spin. **`BLOCK_CEILING_MS`
is working precisely as designed and the client is frozen anyway**, because the
thread wakes twenty times a second, finds nothing, and goes back. That is the
strongest confirmation yet of this file's own line: the work item is not late,
it is never created.

**The stack says `timeout_millis=-1`, and §0 below says it is 0.**

```
#3  epoll_wait () from /lib64/libc.so.6
#4  cordial_runtime::android::looper::looper_poll_once (timeout_millis=-1, ...)
#5  0x00007f273f30152b in ?? ()          <- libroblox, stripped
```

§0 dismisses the lost-wakeup theory on the grounds that "both threads in a
frozen client are polling with a timeout -- the pump at 50 ms, the engine's own
thread at 0". The engine's own thread is asking to block forever; the 50 ms it
actually gets is Cordial's ceiling, not the engine's request. The reason given
for ruling the theory out is therefore not a fact about this bug.

**No thread is blocked on a lock. Not one.** 73 threads in the capture, every
frame 0 in `syscall` or `__syscall_cancel_arch` -- futex waits and `epoll_wait`
-- and **zero** in `pthread_mutex_lock` or `lll_lock_wait`. So "this is a lock
and not a lost message", which §0 concludes from the `CORDIAL_STARTUP_RETRY`
call blocking, is not what a frozen client looks like. `looper.rs`'s own note
above `BLOCK_CEILING_MS` already said the same thing from an earlier capture --
"nothing else in either process was holding a lock" -- and the two documents
have been contradicting each other since. This capture agrees with `looper.rs`.

### What it is waiting on

A pipe, and both ends are inside the process:

```
fd 29 -> pipe:[92904650]   fd 30 -> pipe:[92904650]   pump's looper, ident=-2, callback
fd 31 -> pipe:[92904651]   fd 32 -> pipe:[92904651]   engine's looper, ident=1, no callback
```

The engine's app thread holds the read end of `92904651` and waits. Nothing
ever writes fd 32, and `wakes=0` says `ALooper_wake` has never been called on
that looper either -- so neither of the two ways it can return is ever taken.
**Cordial does not create these pipes**: `pipe(`/`pipe2(` appear nowhere in
`native/` or `src/android/`, so the engine made both ends and is failing to
post to its own queue.

### Where that leaves the search

The looper is exonerated. It registers what it is asked to register, blocks
when asked, wakes on the ceiling, and reports honestly; a producer inside the
engine never runs. So the cause is upstream of anything in `looper.rs`, which
is where several sessions of this file have been looking.

That agrees with the two sharpest clues already here and previously unconnected
to it: `~UgcExperienceController()` present in every healthy engine log and no
frozen one, and the second-hand report of Roblox's settings menu losing a row
immediately before a freeze. Both point at the app shell failing to do work
*before* anything stops being drawn, which is exactly what an unposted command
would look like from outside.

**The next measurement**, and it is now a narrow one: find what the engine
posts into that pipe in a healthy run and what precedes the first post. A
`strace -e write -f` filtered to the pipe's fd across a healthy and a frozen
launch would name the producer and the last thing that ran before it should
have fired.

## 0. The freeze has a reliable reproduction, 2026-08-24

**It stalls at `StartupController stage = 2`, immediately after `sync cookies
from engine`.** That much is exactly right and has now been measured at n=25.
The rest of this sentence used to read "and on a signed-in profile it does this
every time", from three consecutive launches on `CordialTest`; **it is not every
time.** On `default`, signed in, twenty-five launches with no input driven:
**nine frozen, sixteen healthy -- 36%, Wilson 95% CI 20-56%.** Three-run
agreement at a 36% base rate happens about one time in twenty, which is roughly
how often it should be believed. Use `tools/startup-freeze-survey.sh`; the
interval is wide enough that a candidate fix needs a comparable n in both arms
before it means anything.

`presents=1` is also not universal. Of the eight, six presented 1, one presented
0, and one presented **5** before stopping -- and that last one is the reason
the stall watchdog's `after N frames` is worth reading rather than skimming.

    t=2.87  [FLog::RobloxTelemetry] Lua app running status has been updated to true
    t=3.00  [FLog::NativeDM] (callback) initEngine_: ... StartupController started: stage = 2
    t=3.00  [FLog::NativeDM] (callback) initEngine_: ... sync cookies from engine.
    (nothing further, ever)

A healthy run continues from there into `CorePackages...ReactFiberCommitWork`,
registers its navigation routes, and reaches `APP_READY Landing`.

**Read `appData/logs/*_Player_*.log`. It is the engine's own narration, Cordial
writes one per run, and nothing in this repository had ever looked at it** --
two days of theories argued from Cordial's stdout while this sat on disk beside
it. Sober's equivalent carries 9722 `FLog::` lines. It is the same class of
evidence as `docs/traces/`, and unlike a trace it is per-run and already there.

### What the reproduction has already killed

Each of these looked right on three to six runs and died on the next test:

- **Present mode.** MAILBOX vs FIFO, both directions, retracted twice.
- **Focus.** A scripted loss at 3.9 s does not stop a client that is still in its
  60/s startup phase. The `visible()`-derived focus loss was a genuine bug and is
  fixed in 4f818cc, but the frozen run above shows `APP_CMD_GAINED_FOCUS` and no
  loss at all, so it is not this freeze.
- **Cookies. Dead, 2026-08-25.** This used to read: "Same profile three times:
  the run that restored **0** domains froze, both runs that restored 4 were
  healthy." Across twenty-five launches on `default`, **every single run
  restored 6 domains** -- frozen and healthy alike -- and the freeze still came
  at 32%. There is no variance left to correlate with. The original reading was
  three runs on a profile whose restore count was itself unstable, which made a
  varying number look like a cause.
- **The OTA cache.** 147 MB of `ota_rbxm_decompressed_cache` and
  `UniversalApp_cache` moved aside; froze identically on the next launch.
- **A missing Choreographer, 2026-08-25.** `Register rendering frequency during
  startup` is the first line a healthy run logs past the stall, which makes a
  frame-callback the engine never receives an obvious suspect --
  `AChoreographer_postFrameCallback` is how an Android app asks for the next
  vsync, and Cordial implements none of it. **The engine does not import it.**
  `readelf --dyn-syms` on `libroblox.so` matches `choreograph` zero times, in
  any case. `symtab.rs` lists an `AChoreographer` prefix that nothing has ever
  asked for.
- **The looper's idle backoff (`2b42e63`), 2026-08-25.** Suspected because it
  puts a 250µs sleep in a loop the engine spins on while the race is being
  decided, and because the first two arms measured 9/25 frozen with it and 3/25
  without (Fisher p=0.10, run sequentially rather than interleaved). It is
  almost certainly not the cause: gated behind `BACKOFF_AFTER_PRESENTS` -- so
  that a client which never presents 120 frames never sleeps at all -- **the
  freeze still happened on six of eleven launches.** Recorded because the
  suspicion was reasonable and the next person will have it too.
- **A lost looper wakeup -- and the experiment that replaced it with something
  better, 2026-08-25.** A healthy run starts the Lua app twice and a frozen one
  once, so `CORDIAL_STARTUP_RETRY=1` was written to ask the platform's own entry
  point, `nativeAppBridgeStartLuaAppDM`, for the second start when the engine
  stops during startup. **The call never returns.** The announcement flushes and
  no completion line ever follows it, and the pump thread joins the engine in
  being stuck, so the window stops responding at all -- strictly worse than the
  freeze. It is left in the tree, off, in the way `CORDIAL_LOOPER_BLOCK` is.
  **That failure is worth more than the fix would have been: a call that blocks
  means the wedged thread is still holding something the app bridge needs, so
  this is a lock and not a lost message.** Look for what the engine's app thread
  holds while it sits in `ALooper_pollOnce`, not for a notification nobody sent.
- **A lost looper wakeup.** The shape fits and the mechanism does not: a lost
  wake strands a thread in a *blocking* `ALooper_pollOnce`, and both threads in
  a frozen client are polling with a timeout -- the pump at 50 ms, the engine's
  own thread at 0. `BLOCK_CEILING_MS` already caps an infinite block for
  exactly this reason (`CORDIAL_LOOPER_BLOCK=1` is its control). The work item
  is not being delivered late; it is never being created.

### The marker that separates them, 2026-08-25

**`~UgcExperienceController()` is in all eight surviving healthy engine logs and
none of the six surviving frozen ones.** (The engine prunes its own log
directory, so eleven of the twenty-five were already gone when they were read;
Cordial's stdout survives for all of them.) That is the sharpest discriminator this bug has had, and
it is one line rather than a rate.

Both kinds of run log `Forcing finalize experience coordinator with state 1` and
then `finalize: Did not finalize due to state.` -- so that pair reads like the
failure and is not; it appears once in each. The difference is what happens
afterwards: on a healthy run the coordinator is destructed and the shell goes on
through `Register rendering frequency during startup`, `setStage:
(stage:InitializedLuaApp)`, `startLuaApp_` and `RenderView created[2]`. On a
frozen run the destructor never runs, `startLuaApp_` is never reached, and the
log simply stops. Frozen logs are 279-293 lines; healthy ones 607-620.

Cordial's own stdout separates them just as cleanly and is not pruned: **`[stub]
ZSTD_trace_compress_begin` appears in all sixteen healthy runs and none of the
nine frozen ones**, along with `DID_LOG_IN`, `HOME_PAGE_INTERACTIVE`,
`LUA_HOME_PAGE_LOADED` and the two `DataModelPatchConfigurer` downloads. Nothing
appears in a frozen run that does not appear in a healthy one, except Cordial's
own stall warning. **There is no failed call, no unresolved symbol and no error
anywhere in a frozen run** -- the difference is entirely what is missing.

That line is no longer printed: zero is the documented answer for the zstd trace
hooks, so a run without it now means nothing. The other markers above still hold.

**It is the second Lua app start that never happens, not the first.** Both kinds
of run call `nativeAppBridgeStartLuaAppDM` and reach
`initializeLuaAppWithLoggedInUser` at t=0.56-0.57s, log `Lua app running status
has been updated to true` at t=0.71-0.75, and get `TestServiceLog
[onServiceProvider]` two milliseconds later. Identical. Then at t=1.16-1.20 both
log `Forcing finalize experience coordinator with state 1` and `Did not finalize
due to state`, and there the two part: a healthy run sets the running status back
to **false**, destructs the coordinator, and calls
`initializeLuaAppWithLoggedInUser` a *second* time; a frozen run does none of it.

The same fact is visible in Cordial's own stdout, which -- unlike the engine's
log -- is never pruned: **`app ready: PlatformAccountRouter` appears twice in
all sixteen healthy runs and once in all nine frozen ones.** The shell mounts
its router once per Lua app start. That is the cheapest frozen-run detector
there is, it needs no engine log, and it is 25 for 25.

**So the engine is waiting between "stage 2" and the second `InitializedLuaApp`,
and whatever releases that destruction is the thing to find.** `load.rs`'s own
comment on the bridge order is the place to start looking: *"the engine spawns
its own 'Main' thread inside `nativeGameGlobalInit`, which independently races
through the same `StartLuaAppDM` machinery our own explicit call drives."* A
frozen client has two threads named `Main`, and the race that comment describes
is the right shape for a bug that happens on a third of launches. It is not a rendering
problem: no thread is inside a Vulkan call, and the engine's own thread sits in
`ALooper_pollOnce` at about 1% of a core, which is a wait rather than a spin.

`http://10.110.101.222:5052` -- a LAN websocket that times out after 60 s -- was
recorded here as appearing "in every `CordialTest` log and no healthy one", and
suspected for being a private address. **It appears in none of the fifty logs
from the survey above**, stdout or engine, frozen or healthy, and `default`
freezes at 36% without it. Whatever it is, the freeze does not need it.

`INFERRED`, but it probably has a name: every run above logs `[FLog::
TestServiceLog] [onServiceProvider] DebugUTPLauncherWebSocketUri='' wsOptIn=0`
at the same point. On `default` that setting is empty. A `CordialTest` whose
account or flag cache carries a non-empty `DebugUTPLauncherWebSocketUri` would
produce exactly the reported symptom -- a LAN websocket nobody configured,
attempted once, timing out. Not a mystery, and not a cause: the runs that freeze
here have it empty.

### Load is not it, and the rate drifts in bursts

Thirty launches, **strictly interleaved**, eight busy loops running through the
launch against none:

    LOAD=8   1 frozen / 15   6.7%   [1.2%, 29.8%]
    LOAD=0   5 frozen / 15  33.3%   [15.2%, 58.3%]
    Fisher two-sided p = 0.17

**Load does not raise the freeze rate**, and the point estimate runs the other
way. The theory is retired.

The more useful thing in that data is the shape rather than the arms. **All six
freezes fall in runs 6 to 18, a contiguous burst across both arms**, with runs
1-5 and 19-30 giving twenty-three consecutive healthy launches, also across both
arms (p = 0.06 for the split). The rate drifts over minutes independently of
anything being varied. That is exactly what produces "9 in 25, then 3 in 25,
then 8 consecutive healthy" with no code difference at all -- **so the earlier
arms above, including the one that made the looper backoff look guilty, are
confounded and must not be quoted as evidence about code.** Both ran one arm
after the other. Interleave.

### RETRACTED: frozen runs are not the fast ones

This section said, on the strength of thirty launches, that a run which freezes
reaches every startup milestone earlier than one that does not --
`nativeAppBridgeStartLuaAppDM` at a median 0.490s against 0.665s and so on down
the list. **It does not replicate, and it was almost certainly the burst
structure two paragraphs up wearing a disguise.**

Twenty-four more launches, eleven frozen and thirteen healthy, with the same
measurement:

    nativeAppBridgeStartLuaAppDM, engine clock   frozen 0.483   healthy 0.482
    the same event, Cordial's own clock          frozen 0.692   healthy 0.692

Identical. And the offset between the two clocks is the same in both groups
(+0.214s against +0.210s), so it is not a clock artefact either -- the two
groups simply run at the same speed.

**The cause is more specific than "drift", and worth naming exactly, because it
is a trap this comparison will set again.** The thirty launches it came from
were the `LOAD=8`-against-`LOAD=0` arms, and **`LOAD=8` slows startup by roughly
250 ms**. Five of the six frozen runs landed in the fast idle arm and fourteen
of the twenty-four healthy runs in the slow busy arm, so pooling them put the
healthy median in the empty space between two modes. Split by arm, it vanishes:

    idle arm   frozen med 0.488   healthy med 0.479
    busy arm   frozen med 0.906   healthy med 0.745

Within each arm a frozen run is, if anything, marginally *slower*. It is
Simpson's paradox, from pooling across an intervention that moves the very
quantity being compared. **A frozen-versus-healthy split is not an A/B and does
not look like it needs the interleaving warning, and it needs it more**: it has
no randomisation at all, so any variable that moves startup timing will sort
itself into the groups.

The replication above also ran an AUC test on every one of 313 stdout lines
present in both groups, and on the phase durations between them, which remove
any run-level offset. **Nothing separates them.** No line reaches |AUC-0.5| >
0.35; the best is 0.78 on the second swapchain recreate, whose ranges overlap
completely.

`CORDIAL_BRIDGE_DELAY_MS` remains, off, as the knob that would have tested the
retracted theory. It is harmless and it is the cheapest way to hold the bridge
back if a future timing idea needs testing.

### Where the two actually part company, in one clock

Cordial's stdout is timestamped by `tools/startup-freeze-survey.sh`, which puts
every line of a launch on one clock. Across twenty-four runs, **frozen and
healthy are identical to within three milliseconds** all the way through:

    0.692  Lua app DataModel started              frozen 0.692  healthy 0.692
    0.798  surface handed to the engine           frozen 0.798  healthy 0.798
    1.006  app ready: Home                        frozen 1.010  healthy 1.006
    1.051  mainWorkCallback                       frozen 1.051  healthy 1.051
    1.07   reporting surface extent to the engine frozen 1.098  healthy 1.072

and then, **in healthy runs only**:

    1.366  vkCreateSwapchainKHR (the second one)
    1.871  DID_LOG_IN
    2.895  LUA_HOME_PAGE_LOADED

A frozen run reports the new surface extent like every other run and the engine
never acts on it. Nothing Cordial does differs, at any point, by more than three
milliseconds -- so **whatever decides this is inside the engine, between the
resize being reported and the swapchain being rebuilt**, and no amount of
further staring at Cordial's own log will find it. The next instrument has to
see into that gap: the engine's own log is the only thing that does, and it
stops one line after `sync cookies from engine`.

Two corrections to how that has been put here before. Cordial's stdout is
**identical up to the divergence**, not identical outright -- a healthy run goes
on to log `DID_LOG_IN`, the home page loading, both `DataModelPatchConfigurer`
downloads and a second swapchain, and a frozen run logs the stall warning
instead. Those are consequences of the second Lua app start, not causes, but
"the logs are identical" is the wrong sentence and invites the wrong search.

### The correlation still standing

Signed-in profiles reach `Home` and freeze. Logged-out profiles reach `Landing`
and mostly do not. Every clean headless run in this repository has been logged
out. That is the axis still untested at a useful n, and testing it needs a
logged-out profile put through the same twenty-five launches -- `tools/` has the
survey harness the numbers above came from.

## 0-old. The freeze is the app shell never reaching Landing, 2026-08-24

**The best characterisation so far, and the instrument that found it is a diff
of two startup logs.** Take a frozen run and a healthy one, normalise the
numbers out of the `[roblox]`/`[android]` lines, and `comm` them. The entire
difference is two lines:

    [roblox] datamodel notification: APP_READY Landing
    [roblox] app ready: Landing

Everything else about the two startups is identical. Looking at the sequence
rather than the set makes it sharper still:

    frozen   APP_READY PlatformAccountRouter, APP_READY Startup
    healthy  APP_READY PlatformAccountRouter, APP_READY Startup,
             APP_READY PlatformAccountRouter, APP_READY Startup, APP_READY Landing

A healthy client runs the router-then-startup pair **twice** and then lands. A
frozen one runs it once and stops. Both reach `app upgrade status 0/3` and
neither goes past it. So the stall is in the engine's own app shell, after that
point, and it is a second pass that fails to happen rather than a first pass
that dies.

### What it is not, all read off a live specimen with lldb

- **Not blocked in Vulkan.** 128 threads, and the only `libvulkan_intel.so`
  frames are Mesa's own queue workers in `cnd_wait` -- idle driver threads.
  Nothing is in `vkAcquireNextImageKHR`, a fence, or a present.
- **Not executing at all.** **Zero `libroblox` frames in the whole capture.**
  Every engine thread is parked in libc. The engine is not spinning on anything,
  it is waiting.
- **Not blocked on the network.** `ss -tnp` shows two ESTAB HTTPS connections
  with `Recv-Q 0` and `Send-Q 0`, and nothing in `syn-sent`. No request is
  hanging at the socket layer, which is worth knowing because "the internet was
  slow" is the natural first guess and it does not survive.
- **Not a deadlock.** 0.007 cores. The engine's game thread sits in
  `looper_poll_once(timeout_millis=50)` with `out_events` non-null -- the
  native-activity drain-then-draw loop, polling twenty times a second and
  finding nothing to do. A client that has not been told it may draw looks
  exactly like this.

lldb unwound this one properly (109 frames past `#0`), unlike the
`__syscall_cancel_arch_end` case this file records elsewhere.

### What to do next

Find out what the second `PlatformAccountRouter` pass is waiting on. It is a
platform answer the shell needs and sometimes does not get, and Cordial is what
answers those. The `--dump-classes` surface and jnivm's unresolved-call register
are the places to look for a call that goes unanswered on a frozen run and is
answered on a healthy one -- **diff those two the same way the logs were
diffed**, because that comparison is what turned this from "presents=1" into a
named stall in four commands.

**And measure the base rate before testing any fix.** Every attempt on this bug
so far has been read off three to six runs and three of them were wrong.

## 0-prev. RETRACTED: the freeze is not the focus report, 2026-08-24

**Everything in the section below is wrong and is kept because the way it went
wrong is the point.** Two further runs, made while building the fix it
recommended, killed it:

    CORDIAL_SCRIPT=1:focus-off    focus -> false at t=3.9s,
                                  then presents/s 59.2, 60.0, 57.0, 60.0 ... to the end
    CORDIAL_SCRIPT=25:focus-off   no focus report at all -- the script never reached 25s
                                  presents/s 0.0 from t=1.0s, "presented nothing after 1 frames"

So reporting focus loss does **not** stop the engine rendering: a client told it
was unfocused at 3.9 s went straight to a full 60/s and stayed there. And a
client that froze did so from its first frame, before any focus report existed
to blame.

The six runs below split perfectly along the scripted focus states, and that
split was a coincidence -- the `focus-off` runs happened to be the ones that
froze at startup on their own. Two arms of three runs looked like a mechanism
and were sampling noise, which is the *same* error this file already records
twice: for the present mode on 2026-08-23, and for the CPU comparison on
2026-08-21. Three times now. **On this bug, six runs is not enough to separate
an arm from the base rate, and nothing under about twenty should be believed.**

### What the runs do establish

The freeze is a **startup** failure, not a stall: the client presents exactly one
frame and never gets going. A healthy run ramps to ~60/s by t=4s and then drops
to the 1.0/s idle throttle; a frozen one reads 0.0 from t=1s with a single stray
present. `after 1 frames` in the watchdog line, and `presents=1` on the live
specimen, are the same state.

And the live-specimen reading still stands, because it did not depend on the
focus theory: the engine's own game thread was **awake and polling at 20 Hz** in
`looper_poll_once(timeout_millis=50)`, at 0.01 cores, with **no thread anywhere
inside a Vulkan call**. Nothing is blocked in `vkAcquireNextImageKHR` or in the
driver. The engine is running its idle loop and never starting to draw.

The headless-versus-desktop asymmetry is also **not** established. Headless runs
froze too, once enough of them were run -- `late-1` above was headless. Earlier
clean headless runs were a small sample of an intermittent bug.

## 0-old. The freeze is the focus report, 2026-08-24 -- WRONG, see above

**An engine told it lost focus stops presenting entirely, and resumes only when
told focus came back.** Reproduced on demand, headless, with a control, twice:

    CORDIAL_SCRIPT=3:focus-off              presents/s 0.0  freeze warning   (2/2)
    CORDIAL_SCRIPT=3:focus-off,8:focus-on   presents/s 1.0  none             (2/2)
    no script                               presents/s 1.0  none

1.0/s is the documented idle throttle and is healthy; 0.0 is the freeze. So a
focus-loss that is reported and never followed by a focus-gain wedges the client
permanently, and that is exactly what a user sees: a window that is plainly
focused, with an engine that believes otherwise.

This matches the live specimen captured the same day. `presents=1`, 0.01 cores,
and -- the reading that redirected the whole investigation -- the engine's own
game thread **awake and polling at 20 Hz** in `looper_poll_once(timeout_millis=50)`,
not blocked. No thread was inside a Vulkan call at all, so nothing was stalled in
`vkAcquireNextImageKHR` or the driver. The engine was running its idle loop and
declining to draw, which is what an unfocused Android client is supposed to do.

It also explains why **every headless run in this repository has been clean while
desktop runs freeze intermittently**: a headless seat delivers no focus events, so
the report never fires. That asymmetry was visible for two days and read as luck.

`android/mod.rs` already predicted the shape of this, and its own note stands:

> **This is a diagnostic, not the fix.** If it turns out to be the cause, the
> answer is to stop reporting focus loss *while the game is still loading*
> rather than to stop reporting it at all.

What is **not** yet established is why Cordial reports the loss without the
matching gain on a real desktop. `backend_focused` returns `None` for "not
known" and leaves the last reported state alone, so a `false` published early --
before the compositor's first `wl_keyboard.enter`, or across a transition where
`wayland::focused()` goes unknown -- would never be corrected. That is the next
thing to measure, not to assume: run with `CORDIAL_INSTR=1` and read the
`focus -> ` transitions against the freeze.

Quick confirmation available to anyone holding a frozen window: alt-tab away and
back. If a real focus transition unwedges it, this is the cause.

## 0a. What 2026-08-23 settled, and what it retracted

A day with one lesson, and it is the same one as 2026-08-21: **n=1 against a
probabilistic bug is not a result, and acting on one costs more than waiting.**

### The freeze is characterised. Its cause is still open

Two clients were caught frozen at once, which is the first time there has been a
live specimen. What that settled, all read from the running processes:

    presents, read twice 8 s apart through devctl
      profile CordialTest   2198 -> 2198
      profile evr_l            1 -> 1

So it strikes after half a minute of healthy rendering and also on the very
first frame. Both processes sat at **0.01 cores** with 63 threads each and
identical thread rosters.

**It is not a deadlock.** The main thread was in `looper::pump` ->
`looper_poll_once(timeout_millis=50)` -> `epoll_wait` in both, waking twenty
times a second throughout. Nothing held a contended lock. Quoting the CPU beside
the stack is what separates that from a blocked pump, and it is why AGENTS.md
insists on it.

**It is not Wayland.** `CORDIAL_X11=1` reproduces it identically, watchdog line
and all, which exonerates the compositor and the subsurface path.

**No wake was sitting unconsumed.** Every `eventfd-count` in
`/proc/<pid>/fdinfo/*` read zero in both processes. That rules out a wake
written but not noticed; it cannot distinguish "never sent" from "drained just
before the sleep", which is what `looper::BLOCK_EXPIRED` now exists to count.

### Retracted the same day: the present mode is not the cause

One run with `CORDIAL_PRESENT_MODE=off` printed no freeze warning and one run
with the MAILBOX default froze, on both backends. **That was written up as a
lead, acted on, and was wrong.** The default was flipped to forward the engine's
own FIFO and then reverted within the hour, because the control said the
opposite:

    new default (FIFO)      froze YES, YES, no   (and one segfault)
    CORDIAL_PRESENT_MODE=mailbox   froze  no, no

MAILBOX is not implicated and `1d(ii)`'s frame-rate measurement stands
untouched. Worse, every one of those trials ran with a benchmark agent working
and other clients rendering, at load average 6 -- exactly the contamination
AGENTS.md warns makes two clients' numbers meaningless. **The user pointed out
the load before the arithmetic did.** Anyone re-opening the freeze should start
by reproducing it on a quiet machine, because it is not yet known whether
contention is a cause or a coincidence.

### Capping the infinite looper wait does not fix it

`187f7fa` bounds an infinite `ALooper_pollOnce` at 50 ms so a lost wakeup costs
one frame rather than the window. **It was verified not to fix this freeze** --
a client built with it still printed `presented nothing for 5s after 1 frames`.
It is worth having anyway and `CORDIAL_LOOPER_BLOCK=1` is the control, but do
not credit it if the freeze goes quiet for some other reason.

### A client can sit in `teardown` indefinitely

**Bounded since 2026-09-30** (`a091a963`), with
[one hang it did not catch](nvidia-support.md#reports-from-nvidia-users-of-cordial-itself).

A leftover client ignored SIGTERM and stayed in `looper::teardown` ->
`cordial_game_activity_lifecycle` for twenty minutes before needing SIGKILL.
`teardown_returns_within_its_grace_period_with_no_native_handle` covers only the
case where the natives never resolve; with a real handle the loop is evidently
not bounded. Untriaged, separate from the freeze.

### mocktail does not draw text boxes. Its display code is dead

CLAUDE.md sends you to mocktail before guessing a platform contract, and that
remains right in general -- but **not for text entry**. Its
`src/runtime/roblox_text_display_state.cc` computes caret positions and password
masking into a shadow buffer that **nothing renders**: grep finds no caller
anywhere in `src/` outside the file itself, and no draw, blit, glyph or font
call inside it. The user confirmed independently that mocktail does not show
text as you type.

An agent read that file and reported that mocktail "draws the box's text and
caret itself"; that was relayed here without checking whether the code had a
caller, and it was wrong. Its `roblox_text_editor.cc` call sequence is still
readable as *design* -- `sync` then `pass_text(finished=false)` per keystroke,
`return_pressed` then `pass_text(finished=true)` at Enter -- but it is the
design of a client that demonstrably does not get text on screen. The one thing
worth keeping is the **name** of `nativePassText`'s boolean, `finished`, which
`input.rs` records as "not declared anywhere Cordial can read".

§1's conclusion is untouched, because it never depended on mocktail: the engine
does not paint a focused box's own text, established from the dex superclass
chain and confirmed by the `abc` experiment.

### Sober cannot be introspected the easy ways

For anyone planning to watch Sober rather than guess:

    /proc/<pid>/fd        DENIED   (same uid)
    /proc/<pid>/environ   DENIED
    /proc/<pid>/io        DENIED

The flatpak sandbox refuses these to the owning user, and they go through the
same `ptrace_may_access` check `PTRACE_ATTACH` uses, so **plain `gdb -p` on
Sober is expected to be refused** -- INFERRED, not yet tested, because a
successful attach stops the process and the machine's owner was playing.
`flatpak run --devel` is the documented way to get debugging permissions, and it
needs Sober restarted.

Its logs are at `~/.var/app/org.vinegarhq.Sober/data/sober/sober_logs/`, **not**
`appData/logs`, which is empty. They carry Roblox's own FLog stream and are
useful -- and they contain **zero** hits for `TextBox`, `Keyboard`,
`InputConnection`, `passText` or `syncTextbox`, so they cannot answer anything
about text entry. (A first grep of them appeared to hit, because the pattern
included `IME` and matched "runt*ime*". Beware.)

## 0b. What 2026-08-21 settled, and what it retracted

A long session with one theme: **every number trusted without a control turned
out to be wrong, and every control caught it.** Four mechanisms and two of this
project's own instruments died here. Read this before re-opening any of it.

### Cordial does not have a CPU problem. Sober has the same one

`088e69c` ("Sober and mocktail idle at 8%; Cordial burns a core") compared an
**idle** Sober against a **rendering** Cordial. In the same state there is no
difference. Per-thread from `/proc/<pid>/task/*/stat`:

    Cordial, signed out      111%   99.7% in one thread named "Main"
    Cordial, signed in       117%   99.2% in one thread named "Main"
    Sober                    120%   99.5% in one thread named "Main"
    Sober, two more samples   193%, 197%   99.5%, 99.3%, same tid throughout

Sober's total was higher in every sample. `lldb` names the thread:
`ALooper_pollOnce(timeout_millis=0, out_events/out_data non-null)` at
`looper.rs:1159`, under three unsymbolised libroblox frames and `__clone3` --
a thread **Roblox** created, not Cordial's pump, which passes a 50 ms timeout
and three nulls. That is Google's own `native-activity` idiom, where a zero
timeout while animating means drain-then-draw, and it costs nothing on a phone
because presentation paces the loop.

Dead, all measured rather than argued: the present-mode substitution
(`CORDIAL_PRESENT_MODE=fifo` gives 110.2%, with the frame rate correctly
following the output to 50 Hz -- so presentation *is* pacing the outer loop);
the display-connection registration (removing it entirely, so Cordial registers
nothing as mocktail does, gives 111.3% at 60 fps); all eight TaskScheduler flags
(108.9-112.2% against a 111.4% control); and making the syscall cheaper --
coalescing sixteen zero-timeout polls per real `epoll_wait` moved CPU not at all
and raised the poll rate fourfold, because the loop is CPU-bound and simply
spins faster. Full working in `docs/analysis/startup-and-idle-cost.md`.

**Do not copy mocktail here.** Its `ALooper_pollOnce` returns a constant and its
`ALooper_addFd` registers nothing. That is an amputation, not a fix: a looper
which answers without listening can never deliver an input event, a wake or a
surface change.

**CPU affinity is not a lever, and this is measured rather than argued.** The
idea was to keep the engine's hot thread on a P-core and push background threads
off it. The engine has already done it: every thread in the process carries an
affinity mask of `fff` -- CPUs 0-11, which on this machine is exactly the six
hyperthreaded P-cores, with the four E-cores excluded. The busiest thread sits on
cpu 7, one of the four 4900 MHz top-bin cores. **Cordial sets no affinity
anywhere** (`sched_setaffinity` appears nowhere in the tree) and an ordinary
shell on the same machine gets `ffff`, so the mask is Roblox's own choice --
which is what a client written for Android big.LITTLE would do.

There is also nothing to relieve: one hot thread against twelve logical P-cores
is not contention. Overriding the engine's own placement would be arguing with a
decision it made deliberately, on hardware where it happens to be right.

Two levers remain and both are trades rather than fixes. The focus report
(128% focused against 27.5% unfocused, at the same frame rate and the same
`ident` count) means telling the engine a focused window is unfocused. Making
`pollOnce(0)` actually wait would work where coalescing did not -- it reduces
iterations rather than their cost -- but a zero timeout is the caller saying
"do not wait", so honouring it with a sleep is the platform lying. Given Sober
ships with this, neither looks worth it.

### Flag delivery works, and there is finally a positive control

`DFIntTaskSchedulerTargetFps` caps the frame rate on the requested number:
10 -> 9.5-10.9, 15 -> 14.4-16.0, 20 -> 19.3-20.7, against an uncapped 36.5-47.2,
six runs, measured with input driven throughout. It tracks the *value*, not the
presence of an override. `FIntTaskSchedulerTargetFps` -- same name, durable
prefix -- does nothing, which shows the engine matches the whole name so a
misspelling fails detectably.

Consequences: overrides written to `CORDIAL_FLAGS` reach the engine and are acted
on; a `DFInt` override survives the settings reloader §47 describes; and every
earlier null result is now a real statement about its flag rather than an
uninterpretable one. See `flag-init.md` §49.

### Instruments retired -- check this list before trusting a number

- **`mainWorkCallback` fires exactly twice in healthy runs.** "It stopped after
  two" is not a symptom.
- **`onFlagsLoaded`'s byte count is a constant.** 1,308,253 for an `FInt` six
  characters longer, an `FString` 1,001 longer, and a document with 903 keys and
  87 KB removed.
- **Present counts without input are the idle throttle**, pinned at exactly
  1.0/s. A wedged client leaves the counter *fixed*; a throttled one ticks at
  1.0/s and wakes on input. `cordial_info` twice, a few seconds apart, is the
  test.
- **Zero CPU does not disprove a deadlock.** A futex-blocked thread burns
  nothing. Quote the process CPU beside every backtrace.
- **A screenshot that reads the recorded swapchain instead of the presented one
  returns a stale, never-drawn image** -- a uniform field, identical to six
  decimal places between runs that looked nothing alike. That was very nearly
  written up as "the engine presents blank frames". Fixed in `7d85816`; both the
  swapchain and the image index now come from `VkPresentInfoKHR`.

### The freeze was an audio deadlock. Fixed and confirmed 2026-08-22

**Everything in this subsection below was written while the freeze was
attributed to the looper, and the looper had nothing to do with it.** Kept
rather than deleted, because the observations in it are all correct and it is a
good record of how a well-instrumented investigation can point steadily at the
wrong component: every fact here about Cordial being healthy was true, and it
was true because Cordial *was* healthy.

The cause was an AB-BA deadlock between Cordial's own audio teardown and
PipeWire's thread loop, caught live with gdb on a client the user reported
frozen after leaving a game:

    Thread 53 " RBX Worker B"        Thread 16 "cordial-pipewire"
      AudioDevice::close               loop_iterate -> Impl::process
        holds lock_                      holds PipeWire's loop lock
      PlaybackStream::set_active       AudioDevice::drained
        -> pw_thread_loop_lock, waits    -> lock_, waits

Every `stream_` entry point takes the thread-loop lock, and the loop thread
calls `drained`, which takes `lock_`. So holding `lock_` across any `stream_`
call is an AB-BA against PipeWire's own loop, and it never recovers. `close()`
did exactly that. Leaving a game is what calls `close()`, which is why it fired
on game exit, and the roughly one-in-twenty rate is the race window -- the loop
thread has to be inside `drained` at that moment.

Fixed in `c7215eb` by never holding `lock_` across a call into `stream_`, and
**confirmed by reproduction**: on the user's own game exit,
`AudioDevice.close: playback stream closed.` now completes in 549 ms, where in
the frozen run that line never appeared at all. Its absence in the log, next to
a gdb stack showing a thread *inside* `AudioDevice::close`, is what proved the
diagnosis from the other side.

Three things worth carrying forward:

* **The stall detector's positive branch is no longer `INFERRED`.** It fired
  correctly on the real thing -- "the engine has presented nothing for 5s after
  5966 frames ... The pump is still running, so this is not the idle throttle"
  -- and explicitly ruled out the throttle, which is exactly what it was written
  to do.
* **Read the engine's threads before the looper's.** The pump being healthy is
  not evidence about the pump; it is evidence the fault is elsewhere. Two days
  went into the wrong half of the process because a healthy pump kept being
  re-measured.
* **lldb could not unwind this stack and gdb could.** The return address landed
  on `__syscall_cancel_arch_end+0`, a zero-size label with no unwind plan, and
  lldb stopped at frame #0. `cordial_backtrace` now detects that and retries
  with gdb (`bc04085`). lldb is not broken in general -- it out-unwinds gdb on
  an ordinary address -- but a one-frame stack is not an answer and must not be
  reported as one.

### How it was characterised while still unfixed

Cordial is healthy throughout: 74 million polls, the pump ticking at its normal
20 Hz cadence, main thread in `epoll_wait` inside `looper::pump`. The engine
stops presenting -- 42 frames in one case, 92 in another -- with **zero** Vulkan
errors, no thread blocked in the driver, and every thread idle.

It reproduced once in about twenty launches here against a machine where it
happened reliably, which is not enough to bisect with and nowhere near enough to
verify a fix against. Cold-start and warm-start rates were the same (0/6 and
0/6 with the present-mode substitution on and off).

One instance examined in detail turned out **not** to be this bug at all: it had
a 60-second connection timeout to a private address, no `AssetsManifestManager`,
no `JNINativeHelper`, and one frame drawn -- a client that never finished
starting because it could not reach the network, sitting on the one frame it
managed. Check the engine's own player log for those subsystems before calling
an instance frozen.

The pump now reports its own stall: no present for five seconds while the pump
is still running prints the geometry, the pid and the backtrace command, once,
ungated. Verified negative (an idle run produces none across 35 s); the positive
branch is `INFERRED` -- no wedge occurred while it was compiled in.

### WASD is dead after joining through the Play button, and fine via deep link

**The variable is the join path, not the focus change.** Measured 2026-08-22
with Cordial's own `devctl` socket driving `pass_key_event`, scored by RMSE
between swapchain screenshots before and after a key hold. Calibrated first: in
a healthy session a 2 s hold scores ~0.34 against an idle control of ~0.06, and
the character is visibly in a different room.

| join path | runs | W hold RMSE (idle) | movement |
|---|---|---|---|
| `--join-url roblox://experiences/start?placeId=…` | 6 | 0.353 (0.056), 0.305 (0.072), 0.337 (0.100), 0.340 (0.072) | works |
| the game tile, then **Play**, in the app shell | 4 | 0.193 (0.167), 0.047 (0.033), 0.112 (0.111) | dead |

Both places tried on both paths. The decisive pair ran back to back with a
verified single engine: deep link `0.340 / idle 0.072`, character walked into a
different corridor; Play button `0.112 / idle 0.111`, camera pixel-for-pixel
unmoved after a 4 s hold.

**No focus change is required.** Play-button runs with no alt-tab at all are
just as dead. In the dead state a right-button camera drag scores 0.361 — mouse
and camera are entirely healthy — and Space and the arrow keys are dead
alongside WASD. Delivering a large mouse drag and re-testing does not revive
movement, so "the engine re-picks a scheme from the last input type" does not
survive contact.

Everything below was closed with a control, same binary:

* **Focus reporting.** `CORDIAL_SCRIPT=12:focus-off,50:focus-on` spanning the
  whole load drives real `onWindowFocusChangedNative` both ways. Movement fine
  (0.305), presents held 60/s so the throttle was not involved either. Agrees
  with `CORDIAL_REPORT_FOCUS=0` from the opposite direction.
* **A genuine focus change**, a GTK window mapped for 35 s mid-load producing a
  real `wl_keyboard.leave`. Movement fine (0.337).
* **No mouse event during the load.** `CORDIAL_TRACE_MOUSE=1` counted exactly
  one `nativePassMouseMove` per deep-link run — the `pointer_enter` hover — and
  movement worked. The `POINTER_ON_CANVAS` hypothesis is dead.
* **Clicks during the load.** Six, spread across a deep-link join. Fine (0.178).

Two things that were believed and are not true. **The orientation lock is a
constant, not a lead**: `orientation 2 (locked: no→yes)` fires at t≈2 s in every
run including the healthy ones, and is not at spawn. **Pointer tracing already
existed** — `CORDIAL_TRACE_MOUSE=1`, `input::trace_mouse` — and was written up
here as missing.

Where to go next, in order: read `focused_textbox()` in the dead state (already
printed in the `CORDIAL_TRACE_TEXT` key line, but note `devctl key` calls
`pass_key_event` directly and bypasses `dispatch_key`, so it needs a real
keypress or the field added to that trace); instrument the divergence between
`deeplink.rs`'s `Linking.detectURL` publish and the app shell's own join; and
redo the Sober comparison **through Sober's Play button**, because the control
run against Sober was a deep-link join, which is the half that works here too.

Unexplained: the reporter experiences this as an alt-tab trigger, while the
measurements say the Play button alone is sufficient. Their "no alt-tab is fine"
observation may predate this or the failure may be intermittent.

#### Sharpened 2026-08-22, and two claims above are wrong

**A respawn fixes it, and that is the control.** Twice in one session, same
binary: six W probes over 34 s scoring 0.026–0.037 against idle 0.029–0.055,
then Escape → Respawn, then 0.263 / 0.303 / 0.242 / 0.171. Corroborated outside
RMSE entirely — the game prints a plot coordinate bottom-left, which read
`(0, 0)` through the dead window and `(0, -1)` after.

`INFERRED`: the movement controls never bind to the character the Play-button
join spawns with, and a fresh `CharacterAdded` binds them. Nothing here can see
inside the engine's Lua and ADR-001 keeps it that way.

**The dead state is much narrower than "input is dead".** In it: Escape opens
and closes the menu (0.341 / 0.335), clicks on the game's own Lua buttons work
(Shop 0.258, Podiums 0.254), the camera answers a right-drag (0.244). Only
WASD, Space and the arrow keys do nothing. So keys reach the engine, reach
CoreGui, and reach the game's own GUI.

**No text box is involved — that lead is closed.** The focus reading was added
to `pass_key_event`'s own trace (`input.rs`, and note `devctl key` bypasses
`dispatch_key`, which is why the existing line never fired for synthetic keys).
Every event in every run, dead and healthy alike, reads `focus=None gen=0`;
`showKeyboard` is never called inside an experience.

**Correction: "dead" is not always permanent.** One Play-button run came alive
on its own between 46 s and 55 s after the button — `W=0.021` then `0.151`,
then 0.07–0.21 for the next 90 s. Another was still dead past 95 s. **Any run
measured only in the first ~45 s will read as uniformly dead**, which is a trap
for anyone repeating this.

**Correction: "the camera is entirely healthy" needs a qualifier.** In Podiums
VC the camera was dead too — a 40×40 px right-drag scored 0.019 — while the
game's own GUI clicks still worked at 0.254. Probably game-specific, but the
unqualified claim above is wrong.

The engine-log divergence between the two joins, so far: `startLuaApp_` /
`continueAfterLuaAppStarted_` and `pauseLuaAppAndDestroyIfNeeded …
destroySurfaceView:true` appear on the Play path only, with
`SurfaceController[_:2]` reused rather than a second one created. Nothing is
logged at the moment a run heals itself.

Still not done: the Sober comparison **through Sober's own Play button**. Every
Sober control so far has been a deep-link join, which is the half that works in
Cordial too, so none of them has tested this.

**Practical caution for whoever measures this next.** 3440×1359 uncompressed
PNGs are 14 MB each and the scratchpad is tmpfs; a few hundred filled 6 GB of
RAM and took the shell down mid-measurement. Write captures to `~/.cache` and
delete them as they are scored. Roughly one capture in a few dozen comes back
with a truncated IDAT and must be retried, or it loses the whole curve.

### A fullscreen window over the client wedged the renderer once

Presents went 60/s to 0.0/s at t=37 s and never recovered, 80 s after focus and
visibility both returned, with `looper::pump` still spinning at 8.7 M polls/s
and 92–133% CPU. Occluding *after* spawn did not do it. **One occurrence, and
that run had a second engine alive on the same profile**, so it is a lead and
not a result. Distinct from the audio deadlock above: the pump is spinning here,
not blocked.

### Roblox exposes no accessibility tree

Settled four ways, see §4 and `native/accessibility.cpp`. Any development or
automation surface has to work in coordinates and pixels.

## Folding visibility into focus froze clients

`backend_focused` once reported a focused but not visible window (`xdg_toplevel`
SUSPENDED or MINIMIZED) as unfocused. It was added because in 2 of 15 runs
mutter reported `FOCUSED | SUSPENDED` for 20 s and 7 s, and the looper thread
spun at 8.5 to 10 million `ALooper_pollOnce` calls a second, 105% of a core.

Focus is reported only on a transition, so a `false` taken from a SUSPENDED that
is never cleared cannot be taken back. A client frozen for eleven minutes showed
this in the engine's own log (`appData/logs/*_Player_*.log`):

```text
t=13.08  nativeActivity_onSurfaceChanged: state:7
t=13.09  APP_CMD_WINDOW_REDRAW_NEEDED
t=17.33  APP_CMD_LOST_FOCUS
(then six hundred seconds of nothing but flag-cache timers)
```

The timing matters: presents fall to the 1.0/s idle throttle at about 13 s, so
the loss lands on a quiet engine and takes it to zero. A scripted loss at 3.9 s,
while the engine was still in its 60/s startup phase, kept drawing and appeared
to disprove this. It was reverted; visibility belongs to the pump's throttle.

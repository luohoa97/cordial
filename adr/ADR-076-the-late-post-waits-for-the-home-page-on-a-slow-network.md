---
title: "ADR-076: The late post waits for the home page on a slow network"
---
**Status:** accepted
**Date:** 2026-11-08
**Amends:** [ADR-065](/adr/ADR-065-the-late-post-waits-for-the-first-render-step)
**Issue:** #92

## Context

ADR-065 holds `nativePostClientSettingsLoadedInitialization3` until the engine's
first render step. It fixed the cache-miss freeze in the ordinary case, and its
own "what this does not claim" section says a launch that freezes after
`post gate: ... posting` has a cause elsewhere.

A slow network is that cause. A local HTTP proxy that holds every connection for
12 s, used from a cold flag cache, reproduces a permanent stall at one to two
presents. The client reaches `RootSwitchNavigator`, the gate posts, and then it
stops drawing for the rest of the run. The arms, one launch each, 3840x2159,
nested headless KWin:

| arm | presents at 2 / 12 / 60 s | note |
|---|---|---|
| ADR-065 gate, async | 1 / 1 / 2 | |
| gate off, sync 250 ms | 0 / 0 / 1 | |
| async, Home + 80 ms | 0 / 0 / 1 | |
| no post at all | 2 / 150 / 2935 | healthy, but no `ClientRunInfo` / `RbxStorage::init` block |
| post at Home + 20 s | 1 / 148 / 3036 | 5 s pause at 447 frames, then recovered |
| post at `HOME_PAGE_INTERACTIVE` | 1 / 149 / 4496 | post at 24.4 s, then healthy |

The no-post arm proves the UI can reach `HOME_PAGE_INTERACTIVE` without the call,
but the engine log has no `ClientRunInfo` block in it: skipping the post is not a
fix, it is a different client. The later posts recover; the early ones do not.

On an ordinary network the same gate costs almost nothing: warm and cold-cache
launches saw `HOME_PAGE_INTERACTIVE` at 616 and 675 ms and presented 1355 and
1319 frames in the first 30 s.

**Repeated 2026-12-21 on Roblox 2.749.0.1427**, same 12 s delay, cold flag cache,
1920x1080, pointer motion throughout, three launches each. The stall is no longer
permanent there, but it is still long:

| gate | presents fixed at 1-2 until | last `APP_READY Home`, engine clock |
|---|---|---|
| ADR-065 | 24 to 26 s after Home, 3 of 3 | 37.7 to 38.2 s |
| `HOME_PAGE_INTERACTIVE` | no such stall; about 1/s for 9 to 11 s, then about 60/s, 3 of 3 | 26.2 to 29.1 s |

The 5 s pause after the post was not seen in these three.

## Decision

When the engine reported `onFlagsFailed` and a saved identity was restored at
startup:

- wait up to 2 s for `APP_READY Home`;
- if Home arrives, wait for `HOME_PAGE_INTERACTIVE`, up to 30 s
  (`CORDIAL_POST_INTERACTIVE_MS` overrides the cap), then post;
- if Home does not arrive, use ADR-065's first-render-step gate unchanged.

**A launch that carries a link keeps ADR-065's gate.** In state 11 the post makes
the engine start its Lua app again (`initEngine_`, `startLuaApp_`, a second
`APP_READY Home`). Cordial published a held link at the first sign-in (#151), so a
post made after that destroyed the join it started and left the user on Home.
Measured 2026-12-21, Roblox 2.749.0.1427, cold flag cache,
launches where the engine was in state 11 when posted to: with the home-page wait
0 of 2 joined (no delay, and a 3 s delay per connection), with ADR-065's gate 3 of 3
(all at 3 s). A linked launch on a slow network therefore still has the stall above.
Since 2026-12-23 the link waits for the second start's own sign-in
([deep-links.md](https://github.com/luohoa97/cordial/blob/main/docs/analysis/deep-links.md) §6.5), so the join no longer depends on
this exception. It stays because the home-page wait would delay the join, and a
linked launch without it has not been measured.

Signed-out launches and a restored session that still routes to `Landing` never
announce Home, so they keep ADR-065 exactly as it was. The interactive counter is
incremented by the native data-model notification callback Cordial already
handles; no engine memory is touched.

The choice is a trade: on a slow network the post's own block still pauses
rendering for about 5 s before the client recovers. That is visible, but it is a
pause rather than the permanent one-to-two-frame stall.

## What this does not claim

- That every slow network stalls. The proxy is one shape — every connection
  delayed 12 s — and the 30 s cap is a bound, not a measurement of a worse one.
- Anything about a signed-out launch under the same proxy; the step gate is
  unchanged there and was not re-measured.
- That the 5 s pause is avoidable. The post at Home + 20 s paused for the same
  5 s; only skipping the call avoided it, and that loses the block.
- Anything about the swapchain freeze ADR-065 describes. This is the post's
  block racing startup HTTP, not a compositor release.

## Alternatives

**Skip the late post on a slow start.** It renders, but the engine never runs the
`ClientRunInfo`/RbxStorage block; the no-post arm's log has neither. That is a
different client, not a fixed one.

**A fixed longer delay.** Home + 20 s recovered, but the number is arbitrary and
would be wrong on a slower or faster connection; `HOME_PAGE_INTERACTIVE` is the
engine's own statement that the feed is laid out.

**Keep posting at the first render step and retry later.** The early post wedges
the render thread; the later one recovers, but nothing in the first stall
indicates that a second call would land differently, and we did not measure one.

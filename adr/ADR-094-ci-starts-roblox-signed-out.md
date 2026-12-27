---
title: "ADR-094: CI starts the real client, signed out"
---
**Status:** accepted
**Date:** 2026-12-27
**Issue:** #540, #541
**Related:** [ADR-015](/adr/ADR-015-fetching-the-roblox-build), [ADR-025](/adr/ADR-025-fetching-from-a-third-party-mirror), [ADR-061](/adr/ADR-061-vulkan-is-withheld-where-the-compositor-has-no-dmabuf), [ADR-069](/adr/ADR-069-ci-spends-its-runners-on-commits-that-still-matter)

## Context

No workflow loaded Roblox, so a change that broke loading, startup or drawing showed only when somebody ran the client.

## Decision

1. **`client.yml` runs `tools/signed-out-client.py`** on every change to the code: the landing page is reached and drawn, a click opens Sign In, typed text arrives in the box, and `SIGTERM` ends the client with exit 0.
2. **The compositor is headless Weston**, with `--fake-seat`, since the client opens no window without a seat. `tools/headless_compositor.py` (ADR-077) offers sway and KWin, neither of which the runner needs for this.
3. **"Drawn" is the size of a PNG of the screen.** The client's own `screenshot` and present count read the Vulkan swapchain, and Roblox draws with OpenGL ES here. A blank window is 24 KB and the landing page 493 KB, so the limit is 200 KB.
4. **Roblox is downloaded by `cordial --update-roblox` in every run**, with its signature check, and never put into a cache, an artifact or the repository. What a failed run uploads is Cordial's log and the pictures.
5. **A failed download is a warning, not a failure.** The mirror being down says nothing about the change. The check is not a required one for the same reason.
6. **Signed out only.** Pull requests from forks get no secrets, and Roblox asks test accounts for a human check. Joining a game stays a manual test.
7. **Once a day it runs on `main` against the newest build**, because Roblox updates with no change here. A version that passed is remembered in the Actions cache, which holds its number and nothing else, and is not tested again. If the client fails, `.github/scripts/client_report.py` opens one issue, or adds the version to the open one. If the download fails, the run is red and there is no issue.
8. **A second job writes the issue**, so the one that runs Roblox has no permission to.

## Measured

A debug build on a Ryzen 5 7600 limited to 4 threads, software OpenGL, Roblox 2.749.0.1427, 2026-12-27: 3 of 3 runs passed, each in 8 s. With a client that finds no compositor it fails at once and says so.

On a GitHub runner the same day: passed, 10 s in the client, 15 s to download and check Roblox, 2 min 25 s for the job with a warm compiler cache.

## Not verified

The schedule, since GitHub starts one only from `main`, and the reporter creating a real issue. Its steps were run on a pull request with the event name changed: the first run passed, the second stopped at the version check, and one made to fail kept its log and pictures and printed the report.

## Not covered

Vulkan, which Cordial withholds here (ADR-061), sound, aarch64, web views, and anything past the sign-in page. The two clicks are at fixed places on Roblox's pages, so a new layout there fails this test with Cordial unchanged; the uploaded picture shows it.

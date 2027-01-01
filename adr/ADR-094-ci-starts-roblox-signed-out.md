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
6. **Signed out on every change.** Pull requests from forks get no secrets, and Roblox asks test accounts for a human check at sign-in.
7. **Once a day it runs on `main` against the newest build**, because Roblox updates with no change here. A version that passed is remembered in the Actions cache, which holds its number and nothing else, and is not tested again. If the client fails, `.github/scripts/client_report.py` opens one issue, or adds the version to the open one. If the download fails, the run is red and there is no issue.
8. **A second job writes the issue**, so the ones that run Roblox have no permission to.
9. **The daily run also joins a game, if `ROBLOX_CI_COOKIE` is set** to a throwaway account's `.ROBLOSECURITY`, so no sign-in form or check is met on the runner. It runs on `main` from the schedule or by hand, never for a pull request or a push. It passes when the engine's log reports the join and the client is still running half a minute later. The repository is public, so it uploads no artifact, prints only its own step names and opens no issue; a failure is a red run. A cookie Roblox does not accept fails it too, with a message that says so. To find why a join failed, run the script locally with the throwaway account.
10. **The daily run also tries the released Cordial, and both on aarch64** (2026-12-31). People run the release, so a day when `main` has the fix and the release does not used to be green. Twice in November a Roblox update broke every released Cordial. The release is the Fedora package of GitHub's latest release, installed as a player would, and is tested every day, since it needs no build. The test script is `main`'s, so that a change to Roblox's page is fixed without a release; the cost is that a change to a log line the script waits for fails the release until the next one. All failures of a day go into one issue, which names each client that failed. Pull requests and pushes still run `main` on x86-64 only.

## Measured

A debug build on a Ryzen 5 7600 limited to 4 threads, software OpenGL, Roblox 2.749.0.1427, 2026-12-27: 3 of 3 runs passed, each in 8 s. With a client that finds no compositor it fails at once and says so.

On a GitHub runner the same day: passed, 10 s in the client, 15 s to download and check Roblox, 2 min 25 s for the job with a warm compiler cache.

On 2026-12-31, on GitHub runners with Roblox 2.751.0.1608: `main` passed 2 of 2 on each architecture, and 0.37.8 passed 2 of 2 on x86-64 and 1 of 1 on aarch64. Three more release jobs never got past a stalled `dnf`, which is why that step now has test.yml's retry. The control, 0.34.1, failed on both, and the report named `AMediaCodec_createCodecByName`, the symbol it lacks.

## Not verified

The schedule, since GitHub starts one only from `main`, and the reporter creating a real issue. Its steps were run on a pull request with the event name changed: the first run passed, the second stopped at the version check, and one made to fail kept its log and pictures and printed the report.

The signed-in join has never passed, on a runner or anywhere: no account existed when it was written. With a made-up session, on 2.751.0.1608 under KWin's virtual backend, the client started signed in from the seeded profile, held the link for the sign-in and was signed out by Roblox about a second later, which the script reports (3 of 3). Unknown are whether Roblox accepts a cookie made at one address from a GitHub runner (Roblox [advises](https://devforum.roblox.com/t/recent-and-upcoming-changes-to-roblox-web-apis/1834186) using a cookie on the address it was made on, and its [Account Session Protection](https://devforum.roblox.com/t/introducing-account-session-protection/2668306) ties one to a device), whether it then lets the join through, and whether the game loads in software OpenGL.

## Not covered

Vulkan, which Cordial withholds here (ADR-061), sound, web views, signing in through the form, and anything in a game beyond staying connected. The two clicks are at fixed places on Roblox's pages, so a new layout there fails this test with Cordial unchanged; the uploaded picture shows it.

---
title: "ADR-090: A container runs the released .deb under cage, and stops the game before the compositor"
---
**Status:** accepted
**Date:** 2026-12-25
**Issue:** #530
**Related:** [ADR-015](/adr/ADR-015-fetching-the-roblox-build), [ADR-012](/adr/ADR-012-profiles-and-instances), [ADR-058](/adr/ADR-058-partydeck-and-gamescope), [ADR-061](/adr/ADR-061-vulkan-is-withheld-where-the-compositor-has-no-dmabuf)
**User page:** [`docs/container.md`](/container)

## Context

The ask was a container to run games headless and unsupervised. `cordial --play` (ADR-058) already starts a game with nobody at it and reports through its exit status, and `cage` already runs the client with no screen (`cordial-run --headless`). What was missing was a Roblox build: only the launcher's window could download one, and `--play` without one exits 4.

## Decision

1. **`cordial --update-roblox`** is the launcher's Download Roblox with no window: `provider::update_store`, so the same signature check, store and clean-up. A kept build is not downloaded again.
2. **The image is Ubuntu 24.04 with the release's own `.deb`**, not a build of its own. The base is what the `.deb` is built on.
3. **No Roblox build in the image.** The entrypoint downloads it into the user's volume on every start (ADR-015). A failed update is not fatal when a build is there.
4. **`cage -- cordial --play`, not `cordial-run --headless`**, which finds no build and reads no settings.
5. **The login is a file in the volume** (`CORDIAL_SECRET_STORE=file`), ADR-012's fallback where there is no keyring. A keyring in the container would keep its key beside it.
6. **The entrypoint handles `SIGTERM` by signalling the game.** Not cage, see below.
7. **VNC is off unless asked for** and has no password. It exists for signing in. wayvnc's authentication wants a certificate and a config file, and publishing the port to localhost does the job.
8. **CI starts the image with no network and expects exit 4.** That proves cage, GTK and the launcher start, without CI fetching Roblox.

## Measured

Podman 6.2.1 rootless, RX 6800 XT, Cordial 0.37.3, Roblox 2.749.0.1427, signed out unless it says otherwise, 2026-12-25.

- Landing screen about 6 s after the start, with `/dev/dri` (Vulkan, 22% of a core, 605 MB) and without (OpenGL ES in software, 230%, 796 MB). Without a GPU cage has no dmabuf, so ADR-061 applies.
- `SIGTERM` to cage 0.1.5 aborts it (`wl_display_terminate: Assertion`, exit 134) and the game loses its display before it can stop. Signalling `cordial-run` instead: `the client exited cleanly`, exit 0, in 1.1 s.
- With wayvnc started beside `exec cordial`, the game stopped and the container did not: cage waited for wayvnc until the 20 s kill (exit 137). Ending wayvnc with the game: exit 0 in 1.2 s, and a `SIGSEGV` sent to the game exits 1.
- The image built from this change, from an empty volume with `--place-id 1818`: Roblox downloaded, landing screen, the place held for a sign-in. With `--restart unless-stopped`, a `SIGSEGV` to the game brought it back to the landing screen in 4 s, and `stop` ended it with exit 0 and it stayed down.
- Signed in with Quick Sign-in, the held `--place-id 1818` joined 3 s later (1.26 GB in the game, with a GPU). The login survived a crash and a stop and start: in the game again 4 s after each, with no second sign-in.
- Clicks and typing over VNC reach Roblox, although the seat has no devices until a viewer connects.
- WebKitGTK opens an HTTPS page in the container. `bwrap` cannot mount `/proc` there, so WebKit's own sandbox is `INFERRED` to be off, and plugins are `INFERRED` not to start.
- `--update-roblox`: 60 s for the first download, 0.3 s when the build is kept, exit 1 with the kept build untouched when the mirror cannot be used.

## Not verified

- Docker itself outside CI, ARM64 beyond the CI smoke test, NVIDIA, and hosts whose render node is not world-accessible.
- A run longer than about ten minutes, and joining a game without a GPU.

## Rejected

- **A watchdog for a disconnected client.** Telling "kicked" from "playing" needs a signal the client does not give today. The user page says so.
- **Alpine or a distroless base.** Cordial needs glibc, GTK and WebKitGTK, which is most of the size.

---
title: "Status"
description: "What works in Cordial today, what is partly working, and what is broken."
icon: "gauge"
---
Experimental, but playable: sign in, load a game, move around. Install it
expecting rough edges. What changed release by release is on the
[releases page](https://github.com/luohoa97/cordial/releases) and in
[`CHANGELOG.md`](https://github.com/luohoa97/cordial/blob/main/CHANGELOG.md).

This page is about Cordial (android), the default backend. Cordial (rosemary),
which runs Roblox's macOS client, is experimental, x86-64 only and opt-in; see
[Cordial (rosemary)](/cordial-rosemary) and the [roadmap](https://github.com/luohoa97/cordial/blob/main/docs/ROADMAP.md) for where it stands.

## What works

"Works" means it was observed working, not that it is finished.

| Area | State | Notes |
|---|---|---|
| Loading `libroblox.so` natively | Works | The engine is extracted once and reused; only a new Roblox build re-extracts |
| App shell | Works | Reaches `APP_READY (Landing)` |
| Rendering | Works | Vulkan, on both backends |
| Networking and HTTPS | Works | |
| Loading into an experience | Works | World, avatar and UI render, signed in |
| Engine content store | Works | `RbxStorage` is a real SQLite database; cache hits rise across launches, so assets are not refetched every session |
| Clean shutdown | Works | Full pause, stop and destroy sequence, seen in the engine's own log |
| Signing in | Works | Through Quick Sign-in, a code flow that needs no typing. A password followed by a two-step code stalled on the verification window ([#83](https://github.com/luohoa97/cordial/issues/83)); the window now gets the app's native bridge, `INFERRED` to fix it and not yet seen with a real code ([ADR-063](/adr/ADR-063-sign-in-challenge-windows-get-the-native-bridge)) |
| Staying signed in | Works | Cookies and identity are kept in the desktop keyring, not a file. Settings → Roblox → Saved sign-in chooses: Automatic (a private file where there is no usable keyring), Keyring only, or File only, and moves what is saved. Close Roblox first. Cordial (rosemary) keeps its own copy inside the profile, which this does not move |
| Profiles | Works | A menu in the header bar; creates and deletes one, and marks a profile another window holds |
| Two accounts at once | Works | Two profiles, two instances, side by side; budget about 1.5 GB of memory each ([ADR-012](/adr/ADR-012-profiles-and-instances)) |
| Keyboard in an experience | Works | WASD, space, the lot |
| Mouse: navigation, buttons, focus | Works | |
| Mouse: turning the camera | Works | Right-drag, using the compositor's unaccelerated delta, so sensitivity does not depend on your desktop mouse settings. The pointer lock holds the cursor still during the drag; on Hyprland that needs a workaround for the compositor dropping the button ([ADR-060](/adr/ADR-060-hyprland-takes-the-camera-button-when-the-lock-activates)), and `CORDIAL_DRAG_LOCK=0` turns it off |
| Scroll wheel | Works | |
| Pointer capture in first person | Works | The cursor stays in the window |
| Typing into text fields | Works | A GTK overlay draws the focused Android field live, with caret movement and Wayland IME preedit |
| Window | Works | libadwaita header bar, engine as a subsurface |
| Fullscreen | Works | F11 acts on the gameplay window, hides the title bar and persists per profile |
| Audio | Works | Sound in an experience, from real play |
| Voice chat | Works | In a real game on the 0.15.0 binary, joined by deep link and the game's own Connect control; details in [voice-dual-response](https://github.com/luohoa97/cordial/blob/main/docs/analysis/voice-dual-response.md) |
| Feral GameMode | Works | Registered while the client runs |
| Asset overlays | Works | Custom textures, sounds and fonts; non-destructive, remove the file and the original returns ([asset-overrides](/asset-overrides)) |
| Launching from the shell | Works | Finds a build, or explains how to get one |

## What is partly working

| Area | State | What is missing |
|---|---|---|
| Web views (Marketplace, Profile, Communities) | Partly | They render in a signed-in WebKitGTK window and both observed bridge formats reach the engine. More pages need interactive coverage, and a page-specific bridge command can still use engine vocabulary Cordial has not seen |
| Plugins | Partly | Host, broker and per-profile grants enforce every capability. Settings can grant or revoke one, and install or remove a plugin from a local `.tar.zst`. There is no in-app fetch from a remote index, so the marketplace half of the registry is unbuilt ([plugins](/plugins)) |
| Text entry coverage | Partly | The overlay needs testing across more field types and input methods |
| Frame rate | Unsettled | See below |

### Frame rate

A flat 60 is the engine's own frame target, not a display lock. Measured
2026-10-03 on a 240.001 Hz output with input driven the whole run: the engine
was told the real rate and still held 59.9 presents a second until
`DFIntTaskSchedulerTargetFps` was raised past 60. Cordial now holds it at the
display's rate above 60 Hz, and a FastFlag can set it ([fastflags.md](/fastflags)); MAILBOX
and FIFO both clear 60 with it set. What that measurement did not cover, and
the older records it replaces, are in
[ADR-044](/adr/ADR-044-settings-reach-a-running-game).

## What is broken

From the [0.23.2 release notes](/releases/v0.23.2), the newest list:

- **The signed-in startup freeze is not fixed, but Cordial now restarts a stuck
  start by itself** ([#92](https://github.com/luohoa97/cordial/issues/92)). When
  the client's log shows it has stopped part-way through starting, Cordial
  stops it, says "Roblox got stuck starting. Restarting it (2 of 3).", and
  starts it again, at most twice per press of Roblox. If all three freeze, it
  says so instead of showing a spinner; pressing Roblox again usually works.
  `CORDIAL_NO_FREEZE_RESTART=1` turns the restart off. Not yet seen to recover
  a real freeze: it has only been run against a recorded freeze log, not against
  a live one.
- **Movement keys sometimes stop working after joining a game**
  ([#29](https://github.com/luohoa97/cordial/issues/29)). Respawning or re-joining
  brings them back. To report it, start Cordial with
  `CORDIAL_LOG=info,input::keys=trace`, press W in the stuck state, and paste
  the `input::keys` lines from the terminal:
  `flatpak run --env=CORDIAL_LOG=info,input::keys=trace io.github.luohoa97.Cordial`,
  or `CORDIAL_LOG=info,input::keys=trace cordial` for a native install. `result=ok` on
  `path=native` means the key reached the engine; `result=gated` means Cordial
  dropped it because the window had no keyboard focus. Every key is printed,
  including ones typed into a password box, so trim the paste to the W lines.
- **A touchscreen can crash the client**
  ([#36](https://github.com/luohoa97/cordial/issues/36)). Fixed on `main` after
  0.26.0, so it ships in the next release; checked with a touch injected into a
  nested compositor, not yet on a real touchscreen.
- **A Roblox version released only for ARM64 is not shown on x86_64 machines.**
- **Some games show the mobile (touch) interface**, also when a keyboard and
  mouse are in use ([#152](https://github.com/luohoa97/cordial/issues/152)). It
  happens on a machine with a touchscreen, because Roblox is told about the
  screen. Fixed on `main` after 0.36.2: games are no longer told when there is
  also a keyboard and mouse. To play with your fingers on such a machine, set
  **Settings > General > Report touchscreen** to Always, or some
  games show no thumbstick. On 0.36.2 and older, start Cordial with
  `flatpak run --env=CORDIAL_INPUT_TOUCH=0 io.github.luohoa97.Cordial`, or
  `CORDIAL_INPUT_TOUCH=0 cordial`. Checked with a simulated touchscreen, not yet
  on a real one. Why: [ADR-079](/adr/ADR-079-games-are-told-about-a-touchscreen-by-a-setting).

The rest of the list in the
[0.23.0 notes](/releases/v0.23.0) still applies.

## Not tested

- **NVIDIA GPUs.** Two users' reports so far: driver 610.57 in the Flatpak
  (2026-10-01, fullscreen in and out held), and an RTX 4070 on 615.71.09
  (2026-10-03, natively), which booted and rendered and got through one
  resize and fullscreen session, with one SIGSEGV at startup in eight launches.
  MAILBOX presented 59.9 a second on a 240 Hz output at the engine's default
  target. Unverified on hybrid laptops and on 535/550; see
  [NVIDIA graphics](/nvidia).
- **ARM64 by us.** Users have run it on a Raspberry Pi 5 and a Nintendo Switch;
  see [Architectures](/multiarch).
- **The AppImage's web view on a machine without WebKitGTK**, and on anything but
  Fedora. See [Installing Cordial](/install).

<Columns cols={2}>
  <Card title="Installing Cordial" href="/install">
    get it running
  </Card>
  <Card title="Checking this machine" href="/doctor">
    diagnose a machine that will not start
  </Card>
</Columns>

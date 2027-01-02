---
title: "Status"
description: "What works in Cordial today, what is partly working, and what is broken."
icon: "gauge"
---
Experimental, but playable: sign in, load a game, move around. Install it
expecting rough edges. This page is current as of
[0.37.9](/releases/v0.37.9) (2027-01-01); what each version changed is on the
[releases page](https://github.com/luohoa97/cordial/releases).

This page is about Cordial (android), the default backend. Cordial (rosemary),
which runs Roblox's macOS client, is experimental, x86-64 only and opt-in; see
[Cordial (rosemary)](/cordial-rosemary) and the [roadmap](https://github.com/luohoa97/cordial/blob/main/docs/ROADMAP.md) for where it stands.

## What works

"Works" means it was observed working, not that it is finished.

| Area | State | Notes |
|---|---|---|
| Loading `libroblox.so` natively | Works | The engine is extracted once and reused; only a new Roblox build re-extracts |
| App shell | Works | Reaches `APP_READY (Landing)` |
| Rendering | Works | Vulkan, or OpenGL ES where the compositor cannot show Vulkan ([ADR-061](/adr/ADR-061-vulkan-is-withheld-where-the-compositor-has-no-dmabuf)); on Wayland and X11 |
| High-resolution displays | Works | On a scaled Wayland desktop Roblox draws at your screen's full resolution, since 0.37.0. On X11 it follows [`Xft.dpi`](/fastflags#if-the-interface-looks-coarse). If games got slower, lower [Render scale](/settings#render-scale), which helps when your graphics card is the limit |
| Networking and HTTPS | Works | |
| Loading into an experience | Works | World, avatar and UI render, signed in. Also from a game's Servers list and into a private server |
| Search and join from the launcher | Works | By name, game link or place ID, and the last games you played ([Join a game from the launcher](/join-box)) |
| Engine content store | Works | `RbxStorage` is a real SQLite database; cache hits rise across launches, so assets are not refetched every session |
| Clean shutdown | Works | Full pause, stop and destroy sequence, seen in the engine's own log. Closing the window in a game leaves it first, so that Roblox saves what you changed in its menu (not in VR) |
| Signing in | Works | Quick login, or a password. A password with a two-step code works since 0.33.0, confirmed by a user ([#83](https://github.com/luohoa97/cordial/issues/83)). Taking over [your browser's sign-in](/settings#sign-in-with-your-browser) is new, and confirmed with one real account so far. One of Roblox's checks may not let you through, see [What is broken](#what-is-broken) |
| Staying signed in | Works | Your sign-in is kept in the desktop keyring, or in a private file where there is no usable keyring. The Flatpak keeps it in an encrypted file whose key is in the keyring ([ADR-099](/adr/ADR-099-a-flatpak-keeps-sign-ins-in-an-encrypted-file)), so an older Cordial starts signed out. **Settings → Roblox → Saved sign-in** changes that; close Roblox first. Cordial (rosemary) keeps its own copy, which this does not move |
| Profiles | Works | One per account, from the button at the left of the header bar ([Settings and profiles](/settings#profiles)) |
| Two accounts at once | Works | Two profiles, two instances, side by side; budget about 1.5 GB of memory each ([ADR-012](/adr/ADR-012-profiles-and-instances)) |
| Keyboard in an experience | Works | WASD, space, the lot |
| Mouse: navigation, buttons, focus | Works | |
| Mouse: turning the camera | Works | Hold right click; the cursor stays still while you turn, on sway since 0.37.2. Your desktop's mouse acceleration applies to the camera unless you turn on [Raw mouse input](/settings#raw-mouse-input) |
| Scroll wheel | Works | |
| Pointer capture in first person | Works | The cursor stays in the window |
| Typing into text fields | Works | What you type is drawn over the field, with caret movement, on Wayland and X11. Input methods (IME) show their preedit text on Wayland |
| Controllers | Works | Sticks, D-pad and buttons on common pads. There is no rumble ([Controllers](/controllers)) |
| Window | Works | Your desktop's own title bar on KDE Plasma and sway, Cordial's header bar elsewhere ([Game title bar](/title-bar)) |
| Fullscreen | Works | F11 acts on the gameplay window, hides the title bar and persists per profile |
| Audio | Works | Sound in an experience, from real play |
| Voice chat | Works | In a real game, on 0.15.0 |
| Feral GameMode | Works | Registered while the client runs |
| Screen stays on in a game | Wayland only | Released on the home page and when minimised. Seen to hold in a joined game on KWin, without waiting for the screen to turn off ([ADR-091](/adr/ADR-091-the-screen-is-held-by-the-wayland-idle-inhibitor)) |
| Asset overlays | Works | Custom textures, sounds and fonts; non-destructive, remove the file and the original returns ([asset-overrides](/asset-overrides)) |
| Launching from the shell | Works | Finds a build, or explains how to get one |

## What is partly working

| Area | State | What is missing |
|---|---|---|
| Web views (Marketplace, Profile, Communities) | Partly | They render in a signed-in WebKitGTK window and both observed bridge formats reach the engine. More pages need interactive coverage, and a page-specific bridge command can still use engine vocabulary Cordial has not seen |
| Plugins | Partly | Host, broker and per-profile grants enforce every capability. Settings can grant or revoke one, and install or remove a plugin from a local `.tar.zst`. There is no in-app fetch from a remote index, so the marketplace half of the registry is unbuilt ([plugins](/plugins)) |
| Text entry coverage | Partly | The overlay needs testing across more field types and input methods |
| Playing in VR | Partly | Users have played games in a headset. We have none ([Playing in VR](/vr#what-is-broken-or-untested)) |

## Frame rate

The engine aims at 60 by itself whatever your display is, so above 60 Hz Cordial
raises its target to your monitor's rate. **Settings → Graphics → Frame
rate** picks another target, up to 1000
([details](/fastflags#raise-the-frame-rate)). Why, and what was measured:
[ADR-044](/adr/ADR-044-settings-reach-a-running-game).

## What is broken

The bugs you are most likely to meet. The
[0.37.9 notes](/releases/v0.37.9#what-is-still-broken) start the full list, which
continues in the older notes they link.

- **Roblox can crash while starting or when joining a game.** 0.37.1 removed one
  cause. Two reports, [#172](https://github.com/luohoa97/cordial/issues/172) and [#150](https://github.com/luohoa97/cordial/issues/150)
  (NVIDIA, from the Servers list), are from older versions and not confirmed
  fixed. Update and start it again. If it still crashes, open an issue with the
  text from the crash page. A start that freezes is restarted by itself, up to
  twice.
- **The "press and hold" check when signing in may not let you through.** It may
  not respond, mostly on NVIDIA, or it may say "please try again" after a full
  hold, which has been seen on NVIDIA, AMD and Intel. Holding again has not
  helped in any case we have a log of. Use quick login, or sign in on Cordial
  (rosemary). To report it, close the check first, then use **Report a
  Problem → Save logs…** and add the file to an issue. It says how each press
  went and whether the check was completed.
- **On X11, Roblox's web windows open as separate windows**, and inside gamescope
  they cover the game until closed. Finishing a sign-in check there has not been
  tested.
- **Roblox's web windows do not open in the AppImage on Ubuntu 24.04 and newer**,
  because Ubuntu blocks the sandbox they run in. Cordial says so instead of opening
  one; up to 0.37.8 the game closed, and in the `.deb` on 24.04 too. Use the
  [`.deb`](/install) or the Flatpak there, or Quick Sign-in if only a
  sign-in check needs one.
- **A game can become unplayable after going fullscreen a second time**
  ([#126](https://github.com/luohoa97/cordial/issues/126)). One report, from an RTX 3070 on 0.34.0. 0.37.0 changed how
  Cordial draws its window on NVIDIA, and 0.37.7 resizes Roblox once
  instead of dozens of times for each change. Whether either fixes it is not known.
- **Keyboard and mouse can stop responding for a few seconds** while the game
  goes on ([#108](https://github.com/luohoa97/cordial/issues/108)). One report. 0.37.3 removes a likely cause
  (`INFERRED`), a slow battery check, and 0.37.6 another: saving
  your sign-in every 30 seconds held them while the disk was busy. If it still happens, use
  **Report a Problem → Save logs…** and add the file to that issue.
- **Music is missing in some games** while other sounds play
  ([#117](https://github.com/luohoa97/cordial/issues/117)). One report, from an Apple M2. The reporter got it back with
  two [FastFlags](/fastflags): `DFIntMinSoundStreamSizeBytes` and
  `DFIntMinSoundCompressedStreamSizeBytes`, both set to `2147483647`.
  0.37.4 should fix it on ARM (`INFERRED`); if it does, you can remove them.
- **Some games show no thumbstick when you play with your fingers** on a computer
  that also has a keyboard and mouse. Set **Settings → General →
  Touchscreen** to **Always**. The opposite, a phone layout while you use a mouse,
  was changed in 0.37.0; if you still get it, set **Never** and say so in
  [#152](https://github.com/luohoa97/cordial/issues/152).
- **On Wayland, moving the game to a monitor with a higher scale makes it look
  soft**, and a lower one makes it draw more pixels than the screen shows. The
  sizes of Roblox's buttons and text stay. Restart Roblox on that monitor to
  correct it. **INFERRED:** not tried on two monitors.
- **Controllers other than PlayStation ones get Xbox button prompts**, Switch pads
  too. Go by the button's position ([Controllers](/controllers)). An AYN Odin 3
  also pressed its face buttons by itself ([#113](https://github.com/luohoa97/cordial/issues/113)); 0.35.4 should fix
  that, not confirmed yet.
- **VR can have a low frame rate** ([Playing in VR](/vr#what-is-broken-or-untested)). 0.37.3 turns on a fix for one
  eye's picture being higher than the other's
  ([#154](https://github.com/luohoa97/cordial/issues/154)). If you still see that, add your log there.
- **On Cordial (rosemary)**, if the mouse is not held in place on sway or KDE, or
  the cursor is not centred in first person, update Rosemary to 0.5.32 on the
  Version page. A user confirmed this on sway; on KDE it was only tried with a
  simulated mouse ([#413](https://github.com/luohoa97/cordial/issues/413)).

## Not tested

- **NVIDIA GPUs, by us.** Users play on them, and some report crashes; see
  [NVIDIA graphics](/nvidia).
- **ARM64, by us.** Users have played on a Raspberry Pi 5. On a Nintendo Switch
  games crashed; 0.37.3 has a fix that nobody has tried on one yet. See
  [Architectures](/multiarch).
- **The launcher's new layout and 3D logo** on NVIDIA, Intel or slow graphics
  cards, and the layout on touchscreens and scaled displays. If the launcher
  misbehaves, turn off **Settings → General → Appearance → 3D logo**.
- The **Touchscreen** setting on a real touchscreen. It was tried with a simulated one
  ([ADR-079](/adr/ADR-079-games-are-told-about-a-touchscreen-by-a-setting)).
- **Full-resolution drawing on GNOME**, and third-person camera speed on a scaled
  display.
- **A keyboard or mouse plugged in after the start, on GNOME.**
- **Sound coming back after PulseAudio itself restarts**, in a real game. With PipeWire it does.
- **The Saved sign-in setting with KWallet or KeePassXC.**

<Columns cols={2}>
  <Card title="Installing Cordial" href="/install">
    get it running
  </Card>
  <Card title="Checking this machine" href="/doctor">
    diagnose a machine that will not start
  </Card>
  <Card title="Settings and profiles" href="/settings">
    mouse, background and accounts
  </Card>
</Columns>

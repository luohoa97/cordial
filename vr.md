---
title: "Playing in VR"
description: "Run Roblox's Meta Quest build on your PC and play it in a headset through an OpenXR runtime."
icon: "vr-cardboard"
---
Play in VR runs Roblox's Meta Quest build on your PC and shows it in your headset through an OpenXR runtime. The headset is a display; the game runs on the computer.

<Warning>

**Experimental.** Use an alt account. This is new, and an account you care about is not something to test it with.

This runs Roblox's Quest client on hardware it was not made for. You are responsible for your account under [Roblox's Terms of Use](https://en.help.roblox.com/hc/en-us/articles/115004647846-Roblox-Terms-of-Use) and [Meta's Quest terms](https://www.meta.com/legal/supplemental-terms-of-service/).

</Warning>

## What you need

- An **x86-64 PC**. The button does not appear on other computers, or in a build from source without the `vr` feature ([From source](/install#from-source)).
- **Your own Quest with Roblox installed** from the Meta Horizon Store. Cordial copies Roblox from it. It never downloads a Quest build from anywhere, and it refuses an APK that Roblox did not sign.
- An **OpenXR runtime**. [WiVRn](https://github.com/WiVRn/WiVRn) streams to a Quest over Wi-Fi or USB; SteamVR and Monado also work. Cordial uses one and does not install one.
- For copying Roblox off the headset: a USB-C cable that carries data (a charge-only cable is the commonest reason nothing shows up) and `adb`.

## Get Roblox off your Quest

**Settings → VR → Get it from your Quest** walks through this and checks each step before the next. Nothing on the headset is changed: Cordial only lists packages and copies the installed APK.

<Steps>
<Step title="Install adb">


`adb` is Android's tool for talking to the headset. If it is missing, the page names the command for your distribution:

| Distribution | Command |
|---|---|
| Fedora | `sudo dnf install android-tools` |
| Debian, Ubuntu | `sudo apt install adb` |
| Arch | `sudo pacman -S android-tools` |

Cordial's Flatpak cannot run `adb`; see [In Cordial's Flatpak](#in-cordials-flatpak).


</Step>
<Step title="Turn on developer mode">


In the Meta Horizon app on your phone: Devices, your headset, Headset settings, Developer mode, on. Meta only shows that switch to accounts in a developer organisation, which is free to create; see [Meta's guide](https://developers.meta.com/horizon/documentation/native/android/mobile-device-setup/). Restart the headset if the setting does not seem to take.


</Step>
<Step title="Connect the headset">


Plug it in and put it on. Choose **Allow** on "Allow USB debugging?" and tick **Always allow from this computer**. The page updates by itself.


</Step>
<Step title="Copy Roblox">


Cordial shows the version on the headset and compares it with the one it already has. Copying is about 150 MB. Cordial checks Roblox's signature and keeps the build with its other Roblox builds. When it says done, you can unplug the headset.


</Step>
</Steps>

<Accordion title="The headset is not showing up">


- Press **Restart adb** on the page.
- Unplug and replug.
- Revoke USB debugging authorisations in the headset (Settings, System, Developer) and replug.
- Check developer mode is still on.
- Use a port on the computer itself rather than a hub.


</Accordion>

If you already have a Quest build of Roblox copied off your own headset, **I have the APK file** takes it. `cordial --import-quest-apk FILE` does the same from a terminal.

## Play

<Steps>
<Step title="Start your OpenXR runtime">


With WiVRn, its server must be running before you press Play in VR; the VR page says when it is not. To run it without WiVRn changing your system's active runtime:

```text
flatpak run --command=wivrn-server io.github.wivrn.wivrn --no-manage-active-runtime
```


</Step>
<Step title="Choose the runtime">


**Settings → VR → Runtime** lists your system's active runtime, WiVRn's Flatpak, SteamVR and anything in `share/openxr/1/`, or **Another runtime** for a manifest file. The choice is given to the game for that launch only. Cordial never changes your system's active runtime.


</Step>
<Step title="Or choose Android VR as the runtime">


**Settings → Version → Game runtime → Android VR** makes the ordinary Play button start the VR session, and **Settings → Version** lists the imported Quest builds under the same name, with the import steps as the last row. It is the same launch as Play in VR, so it needs the same Quest build and OpenXR runtime. Not tried on a headset yet: the row, the picker and the launch mapping have been compiled by CI and nothing more.


</Step>
<Step title="Press Play in VR">


**Settings → VR → Play in VR**, at the top of the page. If it is greyed, the line under it says what is missing: no Quest build imported yet, no OpenXR runtime found, or WiVRn's server not running. The launcher has no VR button of its own: its Play starts a VR session only with the runtime chosen as above. Why: [ADR-053](/adr/ADR-053-vr-is-a-mode-of-the-android-runtime).


</Step>
</Steps>

A profile is shared between the normal game and VR: you sign in once, and the same profile lock stops both running at once. Each keeps its own game settings and caches, because the two Roblox versions store different things there.

## Typing

Select a text box with a controller, and a keyboard appears in front of you, below eye level. Point either controller at a key and pull the trigger. It has letters, digits and, under **#+=**, symbols. **Shift** is for one letter, **Enter** sends a chat message or search, and **Close** puts the keyboard away until you select a box again. The strip along the top shows what the box holds; a password shows as dots.

The keyboard is US QWERTY only and has not been tried on a headset or in Roblox. `CORDIAL_NO_XR_KEYBOARD=1` turns it off. Why it is Cordial's own: [ADR-092](/adr/ADR-092-the-vr-keyboard-is-a-layer-cordial-draws).

## When Roblox updates

Roblox stops accepting old versions after an update, and the Quest build goes stale with every one.

1. Update Roblox on your Quest from the Meta Horizon Store.
2. Open **Settings → VR → Get it from your Quest** again. Once your computer is allowed, it goes straight to the Roblox step and copying is one click.

If the headset still has the version Cordial already has, the page says so and asks you to update it on the headset first. The old build stays until the new one is in, so a failed copy loses nothing.

Cordial cannot tell you in advance that your build is too old, and no "too old" signal from the Quest build has been seen yet. A VR session that stops working after a Roblox update gets a note on the crash page pointing here. Why: [ADR-053](/adr/ADR-053-vr-is-a-mode-of-the-android-runtime).

## In Cordial's Flatpak

<Accordion title="WiVRn, adb and other runtimes under Flatpak">


VR in the Flatpak is meant for **WiVRn installed as a Flatpak** and needs nothing from you. Cordial's Flatpak can read WiVRn's install and reach its server, and brings its own OpenXR loader. Checked so far: it finds WiVRn, sees its server running and loads its runtime library. Nobody here has run a whole session from the Flatpak, but one user reports ([#111](https://github.com/luohoa97/cordial/issues/111)) playing Roblox in VR from it on Gentoo with a Pico 4 over WiVRn and an NVIDIA GTX 1650 on Cordial 0.27.0, with no stutter or audio trouble they noticed. They did not measure the frame rate.

**Getting Roblox off your Quest.** The Flatpak has no `adb`. With the headset connected and allowed, run these in a terminal, then choose **I have the APK file** with the file it copied:

```bash
adb shell pm path com.roblox.client
adb pull /data/app/…/base.apk quest-roblox.apk
```

Use the path the first command printed.

**Other runtimes.** A Monado installed on your system does not load inside a Flatpak, because its library is built against your system's libraries, not the Flatpak's. Use Cordial installed another way for Monado.

SteamVR's runtime needs SteamVR already running and shared memory. To try it, grant it yourself. This has not been tested:

```bash
flatpak override --user io.github.luohoa97.Cordial \
  --filesystem=~/.local/share/Steam/steamapps/common/SteamVR:ro \
  --filesystem=xdg-config/openvr:ro --device=shm --share=ipc
```


</Accordion>

## What is broken or untested

- **Sound** goes to the same audio output as the normal game. It has been checked with Cordial's own counters, and one user reports it sounding fine in a game ([#111](https://github.com/luohoa97/cordial/issues/111)). The microphone in VR has not been tried.
- **Typing** with the [on-screen keyboard](#typing) has not been tried on a headset or in Roblox. It has been checked against Monado's simulated headset with a stand-in for the game. Typing on a real keyboard while in VR has not been checked.
- **Controller vibration** can buzz on and on with WiVRn 26.9. That is a bug in WiVRn's headset app, fixed in WiVRn 26.11 (pull request #1131). Update WiVRn on the computer and its app on the headset.
- **Quitting from the headset's own menu** closes Cordial, as closing its window does. Not tried on a headset.
- **Leaving a game** from the Roblox menu brings the menu back on Monado. The in-game Leave button has been exercised only partly.
- **Joining a second game** after leaving one crashes when the runtime is Monado with its default in-process compositor, inside the graphics driver. It has not been tried on WiVRn, whose compositor runs in its own process.
- **Headsets whose lenses are angled apart**, such as the Valve Index, have not been tried. If you see a double image, start Cordial with `CORDIAL_XR_PARALLEL_VIEWS=0` and [report](#reporting-a-problem) whether it changes.
- **Frame rate in game** is below the headset's refresh rate: 44 to 65 frames a second on Monado's simulated headset. On a Steam Frame set to 90 Hz, with a Ryzen 5 7600 and an RX 9070 XT, one game averaged 59 and 75 in two runs. On a Quest 3 over WiVRn, in a game made for VR, it looked mostly above 60 with occasional slight stutters; that was watched, not measured.
- **No warning when your Quest build is too old.** See [When Roblox updates](#when-roblox-updates).
- A session that stopped with MangoHud's overlay loaded into Monado was seen once. If VR crashes with `MANGOHUD=1` set, try without it.

## Reporting a problem

`cordial --diagnostics` has a VR line and `cordial --doctor` has VR checks; paste both into a report. The switches for investigating a VR run are in [`vr/env.md`](https://github.com/luohoa97/cordial/blob/main/docs/vr/env.md).

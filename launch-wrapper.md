---
title: "Launch wrapper and environment variables"
description: "Start the game behind a program such as prime-run or obs-gamecapture, and set your own environment variables."
icon: "terminal"
---
**Settings → General → Advanced** has two text rows. Type, then press Enter or the apply button. Both apply at the next launch, to Cordial (android) and Cordial (rosemary) alike.

- **Launch wrapper** is a program put in front of the game, for example `prime-run`, `gamemoderun` or `obs-gamecapture`. Arguments are allowed: `obs-gamecapture --verbose`.
- **Environment variables** are `NAME=value` words separated by spaces, for example `__GL_SHADER_DISK_CACHE=1 DXVK_HUD=fps`.

The line under **Advanced** shows what will be started, or why it will not be.

## What it does with your text

The text is split into words the way a shell splits a line (spaces separate, `'single'` and `"double"` quotes keep spaces together, a backslash escapes one character). Nothing is expanded and no shell runs, so `;`, `&&`, `$VAR` and `$(...)` are ordinary characters.

- A wrapper that is not installed stops the launch and is named in the message. Cordial does not play without it, because a game that quietly ran on the wrong GPU is harder to notice than a message.
- The wrapper should start the game with `exec`, as the three above do. A wrapper that keeps the game as a child of its own can hold the profile open after the game ends, and Cordial's force quit for a frozen start will not signal it (INFERRED). Logging out or stopping Cordial still stops the game behind such a wrapper.
- On Cordial (rosemary) the wrapper goes around the Rosemary runtime inside Cordial's session process. It does not go around the session process, which hosts your plugins. Your variables are set on the session process and reach Rosemary through it, so a `LD_PRELOAD` you set there is loaded by both.
- Your variables are applied last, so they can replace ones Cordial sets for a Settings switch, such as `MANGOHUD_CONFIG`.
- A wrapper has to be inside the sandbox in the Flatpak build, where the host's `prime-run` is not visible. Use variables there instead, for example `__NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia`.

## More processor time for the game

If games stutter while something else keeps the processor busy, such as a compile or a video export, put this in **Launch wrapper**:

```bash
systemd-run --user --scope --quiet --expand-environment=no -p CPUWeight=300 --
```

It needs no root. Another wrapper goes after the `--`. Where processor time runs short, the game then gets up to three times the share of any other program (100 is the usual share). Running the other program under `nice` does not do this: a desktop that gives each app its own systemd scope, as KDE and GNOME do, shares the time between the apps first, whatever their `nice` values.

- **It helps** when other programs of yours use every core, most of all on a processor with few cores. It changes nothing when there is time to spare.
- **It hurts** those other programs while the game is busy: the compile or export takes longer, and a recorder or voice chat can stutter. Use a smaller number if it does, or clear the row.
- It does nothing against programs that run as system services, such as Docker.
- It needs systemd, and does not work in the Flatpak build, which has no `systemd-run` inside the sandbox. With a systemd older than 254, leave out `--expand-environment=no`.

Measured with a stand-in for a game's busiest thread (4 ms of work, 180 times a second) on one core, with two `nice 19` loops in another scope: 124 frames a second without it, 173 with 300 and 178 with 1000. With 2 ms of work it kept 180 either way. Not yet tried with Roblox itself.

## Variables that are refused

These are set by Cordial for correctness, so a setting that names one is rejected, in the row and again at launch if `shell.json` was edited by hand:

- every name starting with `CORDIAL_` (the profile lock, secret store, session directory and each Settings switch), except `CORDIAL_BRAND`
- `HOME`, `PATH`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME` and `XDG_RUNTIME_DIR`

`LD_PRELOAD` and the driver switches are not refused.

## Frostbite

From 21 to 25 December and on 1 April, Cordial calls itself Frostbite, changes its colours and shows a sleigh on the launcher's logo with your character in it. It is empty when nobody is signed in. Your character is in 3D, as [on other days](/join-box#your-character-on-the-logo). With **3D logo** off, or where 3D does not work, it is a flat picture, which the launcher asks Roblox for by your user ID, without signing in. Snow lies on the logo and falls behind the page, and settles on the row of games while the launcher stays open. It stops falling while a game runs, in power saver mode and when your desktop's animations are off. To have Frostbite on any day, put `CORDIAL_BRAND=frostbite` in **Environment variables** and restart the launcher. `CORDIAL_BRAND=cordial` turns it off on those days. For one run, start Cordial with `CORDIAL_BRAND=frostbite cordial` or `cordial --set launch_env=CORDIAL_BRAND=frostbite`; the second replaces your other variables for that run.

## GameMode needs no wrapper

Feral GameMode is already requested by the client itself and is on by default, so do not add `gamemoderun`. Turn it off under **Session → Feral GameMode**.

On some CPUs, such as Intel chips with P and E cores and the Ryzen 7900X3D and 7950X3D, GameMode keeps the game on only some of the cores. The log then says `GameMode limits Roblox to ... CPU threads`. To stop that, set `pin_cores=no` under `[cpu]` in `gamemode.ini`.

<Note>

There is no list of known wrappers to pick from. Type the program's name.

</Note>

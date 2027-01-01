---
title: "Steam Deck"
description: "Untested steps for playing Roblox with Cordial on a Steam Deck, in Desktop Mode and Gaming Mode."
icon: "gamepad"
---
<Warning>

**Nobody has tested this.** These steps are put together from how Cordial and SteamOS work, and any of them may fail. Please [tell us how it goes](https://github.com/luohoa97/cordial/issues), also if it just works.

</Warning>

## Set it up in Desktop Mode

Do this part first: signing in and the first download should be easier on the desktop.

<Steps>
<Step title="Switch to Desktop Mode">


Press the **STEAM** button, then **Power → Switch to Desktop**.


</Step>
<Step title="Install the Flatpak">


Open Konsole and install Cordial as the [install page](/install#flatpak) says. SteamOS keeps its system files read-only, so do not use the Arch package.


</Step>
<Step title="Sign in">


Open Cordial, press **Download Roblox**, then **Play**, and sign in. Join a game once to see whether it runs, then close Roblox and Cordial.


</Step>
</Steps>

## Add it to Gaming Mode

<Steps>
<Step title="Add Cordial to Steam">


In Desktop Mode, open Steam and choose **Games → Add a Non-Steam Game to My Library**. Tick **Cordial** and add it.


</Step>
<Step title="Make it start the game directly">


Right-click Cordial in your library and open **Properties → Shortcut**. Set **Target** to:

```text
/usr/bin/flatpak
```

and **Launch Options** to:

```text
run io.github.luohoa97.Cordial --play --fullscreen
```

`--play` starts Roblox without the launcher. **INFERRED:** the launcher does not read a controller, though the touchscreen and the trackpads may work in it. To go straight to one game, put `--place-id` and the number from the game's web address after it. The other options are in [Start a game from the command line](/partydeck#start-a-game-from-the-command-line).


</Step>
<Step title="Start it">


Go back to Gaming Mode. Cordial is in your library under **Non-Steam**.


</Step>
</Steps>

## What may go wrong

All of this is **INFERRED** from how Cordial works, not seen on a Deck.

- **You are signed out in Gaming Mode.** The Flatpak keeps the key to your sign-in in the desktop's keyring, which Gaming Mode may not open. If so, in Desktop Mode set **Settings → Roblox → Saved sign-in** to **File only** and sign in again. Your sign-in is then in a file that is not encrypted, and anyone who can read it can use your account.
- **Roblox closes at once, or the screen stays black.** Try it in Desktop Mode. If it works there, the problem is with Gaming Mode: say so in your report.
- **The sticks or buttons do nothing.** Cordial reads the controller that Steam provides, so choose a **Gamepad** layout in Steam's controller settings for Cordial. If one is on the wrong axis, see [Controllers](/controllers#if-a-stick-or-button-does-the-wrong-thing). There is no rumble.
- **You cannot type in chat.** Open Steam's keyboard with **STEAM + X**. Whether its keys reach Roblox's text boxes is unknown.
- **The game does not come back after sleep.** Roblox may have disconnected you. Close it from the **STEAM** menu and start it again.

## Report how it went

[Open an issue](https://github.com/luohoa97/cordial/issues/new/choose), whether it worked or not, with your Deck model (LCD or OLED), your SteamOS version, and whether it was Desktop or Gaming Mode. If it failed, add what this prints in Konsole:

```bash
flatpak run io.github.luohoa97.Cordial --diagnostics
```

What is known about running under gamescope, which Gaming Mode uses: [PartyDeck and gamescope](/partydeck).

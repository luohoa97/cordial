---
title: "ADR-102: On X11 a web window is a window of its own, over the game's"
---
**Status:** proposed, 2026-12-30.
**Related:** [ADR-011](/adr/ADR-011-wayland-and-libadwaita), [ADR-024](/adr/ADR-024-x11-is-supported-again), [ADR-058](/adr/ADR-058-partydeck-and-gamescope), [ADR-062](/adr/ADR-062-the-x11-editor-is-an-override-redirect-window)

## Context

A web window is a libadwaita dialog attached to the game's GTK window. On X11 the
game's window is a bare Xlib one, so there was nothing to attach to and every
`openWindow` was dropped. Roblox puts some sign-in checks there. A person whose
account was asked for one could not sign in on X11 at all: Roblox waited a minute
and reported a failed login.

ADR-062 already runs GTK on X11 for the text editor, in the game's process and on
the thread that opens web windows.

## Decision

- The same dialog is presented with no parent, which gives it a window of its own.
  It keeps the policy, bridge, cookies and pop-up handling Wayland has.
- `WM_TRANSIENT_FOR` names the game's window, set when GTK creates the web window
  and before its first map. A window manager decides then whether to float it and
  what to keep it above.
- It has a close button and no minimise button. gamescope hides a minimised window
  with no way back, and the engine would wait for it.
- It is an ordinary managed window, not override-redirect like the editor. A person
  has to move it, close it, and see that it is separate from the game.
- While one is open the looper sleeps 8 ms at most, because GTK draws from a timer
  on X11 and no descriptor announces that. GLib's wakeups are watched as on Wayland.
- If the game was fullscreen when the window opened, fullscreen is asked for again
  when it closes. i3 ends the game's fullscreen when another window takes the focus.
- F11 reads the fullscreen state from the server instead of remembering it, since a
  window manager can change it.

`CORDIAL_X11_EDITOR=off`, or GTK failing to start, still means no web windows. The
log says so at startup.

## Measured

Signed out, on private X servers, with dummy text. The 0.37.7 control opens nothing
and logs `presenter ran with no Wayland host window open`.

| Window manager | Result |
|---|---|
| i3 | Floats over the game with focus. Clicks, typing and closing work, and the game takes input again |
| openbox | The same, placed at the bottom right and partly off the game |
| none | The same, at the top left |
| gamescope 3.17.4, headless | Clicks, typing, closing and going back to the game work. The page replaces the game on screen until it is closed. At 960x540 it is cut at the bottom and scrolls |

- Fullscreen under i3: 3 of 3 runs came back to fullscreen after closing, and F11
  worked on the first press. Before those two changes the game stayed windowed and
  F11 needed two presses.
- An animated page ran at 60 Hz on a 60 Hz screen, as on Wayland.
- That page cost about 31% of one core, against 5% on Wayland. ADR-062 makes GTK draw
  on the CPU here, so that it opens no GL context beside the engine's. With
  `GSK_RENDERER=ngl` it was 5%; whether that is stable beside the engine was not
  tested. A still page cost nothing measurable.

## Not verified

- A real Roblox security check. Signed-out runs reach the check window but not a
  check, so that a person can finish one on X11 is `INFERRED` from the page taking
  clicks and typing.
- KWin and Mutter on X11, and HiDPI.
- gamescope on a real screen or in a SteamOS session, and PartyDeck itself.

## Known limits

- Under i3 the window sometimes opens in the top left corner instead of the middle.
  i3 centres it, then GTK resizes it and can send an old position. It can be moved.
- The window has a fixed size, 900x700 for most pages.

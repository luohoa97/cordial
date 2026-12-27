---
title: "ADR-091: The screen is held during a game by the Wayland idle inhibitor"
---
**Status:** accepted, 2026-12-26.
**Related:** [#533](https://github.com/luohoa97/cordial/issues/533), [ADR-011](/adr/ADR-011-wayland-and-libadwaita), [ADR-024](/adr/ADR-024-x11-is-supported-again)

## Decision

While an experience is running and the window can be seen, Cordial holds a
`zwp_idle_inhibitor_v1` on the engine's canvas surface
(`android/wayland/idle.rs`). The engine's `onExperienceStart` and
`onExperienceStop` say when; teleports within an experience announce neither.
Roblox's home page holds nothing. There is no setting.

## Why

Desktops may not count controller input as activity (`INFERRED`, not reproduced).
GameMode inhibits the screensaver as a side effect (gamemoded's default), only
where it is installed, and for the whole run, home page included.

The protocol needs no D-Bus name or Flatpak permission, and the compositor drops
the hold with the process. It is on the canvas rather than the toplevel because
Mutter ignores an inhibitor on an obscured surface, and in fullscreen the canvas
covers the toplevel (`INFERRED` from its source).

Logs of earlier sessions show `experience stop` on every return to the home page,
and neither a start nor a stop on a teleport between places.

## Measured

2026-12-26, a private `kwin_wayland --virtual` (KWin 6.8.4), a signed-out client,
and a watcher on `ext_idle_notifier_v1` with a 3 s timeout, given 9 s a step. A
signed-out client cannot join a game, so gdb called
`cordial_note_experience_start` and `cordial_note_experience_stop` in place of
the engine.

| Step | Seat went idle |
|---|---|
| Landing page, no inhibitor requested | yes |
| In an experience | no |
| Fullscreen | no |
| Minimised, inhibitor destroyed | yes |
| Restored | no |
| Experience stopped | yes |
| In an experience again | no |
| Client killed with `SIGKILL` | yes |

KWin ignores a minimised window's inhibitor by itself, so the client log, not the
watcher, shows that Cordial destroyed it.

The same day, on a headless Mutter 51.2 with a private bus and a stand-in
`org.freedesktop.ScreenSaver` (`Cordial 0.37.4 (b465ae5c4)`, the same gdb
calls), Mutter called `Inhibit('mutter', 'idle-inhibit')` when the experience
started, kept it through fullscreen and back, and called `UnInhibit` about 4 s
after the minimise, when the window was reported suspended. The client's own
unminimise left it suspended there, so restoring was not tested. GNOME Shell
has not been run.

## What is not covered

- **X11.** There is no protocol, so it needs D-Bus (`org.freedesktop.ScreenSaver`,
  not allowed by the Flatpak, or the Inhibit portal) and the X11 window learning
  when it is minimised, which it does not know today.
- **VR.** The `--app-bridge` pump does not call it.
- **A failed join or a disconnect dialog** may not be followed by a stop, which
  would keep the screen on until the dialog or Cordial is closed (`INFERRED`,
  not seen).
- **GameMode's own hold** probably still covers the home page where it is on
  (`INFERRED`, not run).

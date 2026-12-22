---
title: "ADR-079: Games are told about a touchscreen by a setting"
---
**Status:** proposed, 2026-12-22.
**Related:** [ADR-011](/adr/ADR-011-wayland-and-libadwaita) (the Wayland seat this reads), [ADR-044](/adr/ADR-044-settings-reach-a-running-game) (why the row says "Applies at next launch")

## Decision

**Settings > General > Report touchscreen** has three positions.
It decides `PlatformParams.isTouchDevice` and nothing else: taps reach the game
whichever is chosen.

| Position | Roblox is told there is a touchscreen |
|---|---|
| Never | no |
| Automatic (default) | when there is one, and the seat does not also have both a keyboard and a pointer |
| Always | when there is one |

The launcher sends `CORDIAL_TOUCHSCREEN=never` or `always`, and nothing for
Automatic. `CORDIAL_NO_TOUCH` and `CORDIAL_INPUT_TOUCH` still win, in that order.

## Why not one fixed answer

Both were measured in games and both are wrong for somebody
([platform-identity, section 2g](https://github.com/luohoa97/cordial/blob/main/docs/analysis/platform-identity.md#2g-what-istouchdevice-does-inside-a-game)):

- **Told**, Doomspire Brickbattle and Innovation Arctic Base kept touch layouts
  with a mouse in use. That is
  [#152](https://github.com/luohoa97/cordial/issues/152).
- **Not told**, Bee Swarm Simulator showed no thumbstick or jump button after a
  tap, so somebody playing with their fingers cannot walk.

Nothing on the seat separates the two people. A phone docked to a keyboard and
mouse, which is #152, advertises the same three capabilities as a touchscreen
laptop.

## What Automatic costs

Nearly every touchscreen laptop has a keyboard and a pointer, so Automatic does
not mention its touchscreen, and before this it did. Its owner gets desktop
layouts, and has to choose Always to play by touch. That was preferred because
those machines are mostly played with the keyboard, which is `INFERRED`.

## Limits

- It is decided once, when the window opens, because the engine reads the field
  during startup and nothing amends it. A mouse connected later changes nothing
  until the next launch.
- The X11 backend never reports a touchscreen, so there the setting does nothing.
- A real touchscreen and aarch64 are untested.

## Rejected

- **Following the last device used.** The engine already does that, and the games
  in #152 do not look at it.
- **`CORDIAL_INPUT_TOUCH=1` for Always.** It also turns scripted input into a
  finger and claims a screen on a machine without one.

---
title: "ADR-103: Web pages open inside the game window where the compositor draws its bar"
---
**Status:** proposed, 2026-12-30.
**Related:** [ADR-047](/adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame), [ADR-056](/adr/ADR-056-the-host-window-keeps-one-pixel-the-engine-does-not-cover), [ADR-074](/adr/ADR-074-the-compositor-draws-the-game-windows-title-bar) (amended by this), [ADR-102](/adr/ADR-102-web-windows-open-on-x11-over-the-game), issue #672

## Context

A web page is an `AdwDialog`. It floats inside an `adw::Window`, and opens a window
of its own over a plain `gtk::Window`. On KWin and sway the game window is a plain
one, so that the compositor draws the title bar (ADR-074).

libadwaita does the floating in a widget, `AdwDialogHost`, which every `adw::Window`
holds and which a dialog finds by walking up from the widget it is presented on. The
type is private: no header names it.

## Decision

- The plain window's content sits in an `AdwDialogHost` too, made by type name.
- Without that type, or without its `child` property, the content is used alone and a
  page opens in its own window as before. The log says so.
- Pages are presented on the toolbar view inside the window and not on the window,
  which is above the host.
- A page's pop-ups close with it. Closing the page raises the game, which would cover
  a pop-up left in the same window.

So the page is the one GNOME gets: the same size, dimming, close button, focus and
behaviour in a small window, and the runtime needs no second path.

## Alternatives

- **A panel of Cordial's own in the window's `gtk::Overlay`.** No private type, but it
  has to repeat the focus, stacking, small-window layout and closing rules that
  `AdwDialog` has, and GNOME and KDE would then differ.
- **An `adw::Window` without its decoration.** libadwaita does not support replacing
  its title bar, and says that doing so crashes.

## Risk

The type is not part of libadwaita's promises. Its source is the same in 1.5.0 and
1.10.0 as far as this uses it: the name, the `child` property and the walk.
`a_closed_web_window_is_freed` fails in CI, on each distribution's libadwaita, if a
page stops opening inside such a window.
`the_compositor_draws_the_game_windows_bar_where_it_can` checks the real game window,
and needs KWin or sway, which CI does not have.

## Measured

Hidden KWin and sway 1.12, real pointer and key events, signed out, Roblox
2.749.0.1427, the page Roblox opens for Forgot Password. A cycle opens it, types in
it, closes it with the button or Escape, and types in the game.

| | This change | Before |
|---|---|---|
| KWin, windowed | 10 of 10, one window | 3 of 3, two windows |
| KWin, fullscreen | 10 of 10, one window | 3 of 3, two windows |
| sway, windowed | 10 of 10, one window | 3 of 3, two windows |
| sway, fullscreen | 10 of 10, one window | 2 of 3, two windows; once Roblox served an error page |

In all 40 the page was on screen, nothing typed in it reached the game, Roblox was
told of the close, and the game took clicks and typing again.

GTK never missed ADR-047's 750 ms in 57 openings. The canvas was lowered within
392 ms of the page being presented on KWin and 14 ms on sway. Before, on KWin with its title bar showing, GTK
presented nothing in time while the page's own window covered the game.

## What changes for the person

- **Closing the game window with a page open closes the page first**, and the game on
  the second try. libadwaita does this for any window with a dialog. Before, the
  close was ignored for as long as the page was open.
- F11 with a page open takes the game to fullscreen and back, and the page stays.
  Before, it did nothing.
- In a very small window the page is small too. At 360x300 the Forgot Password page
  looks empty until it is scrolled.

## Not known

- A real monitor, where KWin may scan the game out directly.
- A real sign-in check, and a signed-in page.

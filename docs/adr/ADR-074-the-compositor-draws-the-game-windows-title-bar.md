# ADR-074: The compositor draws the game window's title bar where it can

**Status:** proposed, 2026-12-19.
**Related:** [ADR-011](ADR-011-wayland-and-libadwaita.md) (amended by this), [ADR-044](ADR-044-settings-reach-a-running-game.md), [ADR-056](ADR-056-the-host-window-keeps-one-pixel-the-engine-does-not-cover.md)

## Decision

A header bar earns its height by holding controls. The launcher's does: profile,
menu, update. The game window's holds a title and three buttons, so where the
compositor offers to draw that, it does, in the user's own theme. The launcher
is unchanged.

The game window is then a `gtk::Window` and not an `adw::Window`, because the
latter always decorates itself. "Offers" means the compositor advertises
`org_kde_kwin_server_decoration_manager`. GTK 4.24 binds that protocol and not
`zxdg_decoration_manager_v1`, so a compositor with only the latter keeps
Cordial's bar. Elsewhere nothing changes.

| Title bar setting | Compositor draws the bar | It does not |
|---|---|---|
| Default | The compositor's bar | Cordial's header bar |
| Compact | The same as Default: the height is not ours | Cordial's, shorter |
| Hidden, from launch | An `adw::Window` with its bar not revealed | The same |
| Hidden, chosen while running | `set_decorated(false)` | The header bar is not revealed |

`CORDIAL_SERVER_DECORATIONS=off` restores the old window, and is the control.

## What was measured

Nested `kwin_wayland --virtual` 6.8.4, GTK 4.24.2, libadwaita 1.10.0, signed
out, Roblox 2.749.0.1427, one binary for both arms.

- KWin's Breeze bar is 28 px. Cordial's is 46 px, and 40 px on Compact.
- Default, Hidden, Default, fullscreen and back, live in one window: KWin's bar
  goes and returns each time.
  With the control set the same test fails at its first assertion.
- In a real client, one run per arm, a synthetic text box was placed on the
  engine's box before and after fullscreen in both arms, and the engine was told
  1600x999 in fullscreen and its windowed size again afterwards.

## What it costs

- **A web page is a separate window.** An `AdwDialog` floats inside an
  `adw::Window` and opens its own window over anything else. Its `closed`
  signal still fires, which is what raises the canvas again.
- **Switching to Hidden while running loses resizing by the edge on KWin**, until
  the next launch. GTK gives an undecorated plain window no resize edges and
  KWin gives a window without a bar none. Dragging the right edge by 80 px
  widened a decorated plain window and an `adw::Window` by 80, and an
  undecorated plain window by 0. So a game that starts Hidden is still an
  `adw::Window`, and shows Cordial's bar if switched back.

## ADR-056's uncovered row

With the bar outside the surface the engine covers all of the surface, so the
row would be there in an ordinary window too. It is not, on KWin with its bar
showing: with `CORDIAL_VISIBILITY_ANCHOR=off` GTK went on presenting and the
text editor appeared, 2 of 2 windowed and 2 of 2 fullscreen focuses, where sway
and Mutter fail (ADR-056). The row stays in fullscreen and Hidden, where KWin
may scan the game out directly, which a virtual output cannot show, and it stays
on every other compositor.

## Not known

- sway and Hyprland advertise the same protocol, so they take this path, with
  whatever bar or border they draw. Not run on either. Hyprland draws no title
  bar, so Default there has no close button.
- GNOME does not advertise it and keeps the header bar. `INFERRED` from the
  fallback measured with the control; not run on Mutter for this change.
- The in-app web view itself over a lowered canvas. The dialog was tested with a
  label in it.
- X11 is untouched: that runtime has its own native window.

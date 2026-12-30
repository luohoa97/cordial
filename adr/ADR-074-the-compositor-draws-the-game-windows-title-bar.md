---
title: "ADR-074: The compositor draws the game window's title bar where it can"
---
**Status:** proposed, 2026-12-19.
**Related:** [ADR-103](/adr/ADR-103-web-pages-open-inside-the-plain-game-window) (amends this), [ADR-011](/adr/ADR-011-wayland-and-libadwaita) (amended by this), [ADR-044](/adr/ADR-044-settings-reach-a-running-game), [ADR-056](/adr/ADR-056-the-host-window-keeps-one-pixel-the-engine-does-not-cover)

## Decision

A header bar earns its height by holding controls. The launcher's does: profile,
menu, update. The game window's holds a title and three buttons, so where the
compositor offers to draw that, it does, in the user's own theme. The launcher
is unchanged.

The game window is then a `gtk::Window` and not an `adw::Window`, because the
latter always decorates itself. "Offers" means the compositor advertises
`org_kde_kwin_server_decoration_manager` and GTK would not draw its own bar on a
plain window, which is how the compositor's default mode shows. GTK 4.24 binds
that protocol and not `zxdg_decoration_manager_v1`, so a compositor with only the
latter keeps Cordial's bar. So does one that drops the KDE protocol, which is
deprecated. So does Hyprland, which offers and then draws nothing (amended
2026-12-21, below). Elsewhere nothing changes.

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

- KWin's Breeze bar is 28 px. Cordial's is 46 px, and was 40 px on Compact (30 since
  2026-12-21).
- Default, Hidden, Default, fullscreen and back, live in one window: KWin's bar
  goes and returns each time.
  With the control set the same test fails at its first assertion.
- In a real client, one run per arm, a synthetic text box was placed on the
  engine's box before and after fullscreen in both arms, and the engine was told
  1600x999 in fullscreen and its windowed size again afterwards.

The same binary on sway 1.12, Hyprland 0.57.2 (in a window on a virtual KWin)
and Mutter 51.2, headless. `title_bar_window.rs` passes on KWin, sway (tiled and
floating) and Hyprland, and with the control set fails on sway at its first
assertion.

| | Change on | Change off |
|---|---|---|
| sway | sway's bar only, game 1596x970 | sway's bar over Cordial's, 1596x925 |
| Hyprland | no bar, Hyprland's border, 1558x957 | Cordial's bar, 1558x912 |
| Mutter | does not advertise the protocol: Cordial's bar, size back after fullscreen | not run |

- On sway the old window lost Cordial's bar on leaving fullscreen, 2 of 2 runs
  (the game came back 971 high and not 925). With the change it came back the
  size it left, 2 of 2.
- The text editor was on screen windowed, fullscreen and windowed again on sway
  and Hyprland. On Mutter, which grim cannot photograph, only its reported
  position was read.

A signed-in client on the nested KWin opened a real page (Report history) in its
own window over the dimmed game, windowed and fullscreen, one run each. Closing it
told the engine, raised the canvas, and the game took clicks again. Windowed, GTK
presented no frame within 750 ms, so the canvas was not lowered at first. That
did no harm then, because the page was not drawn in the window the canvas covers.
Since ADR-103 it is.

labwc 0.20.3 offers the protocol and can be set to prefer clients' own bars.
Asking only whether it was offered gave the game GTK's bar there, which the
Title bar setting cannot reach. Asking GTK gives Cordial's bar, and labwc's when
it is set to draw one (`the_game_window_never_gets_gtks_own_bar`).

So the change is not limited to KWin: sway stops drawing two bars.

## What it costs

- **sway keeps its bar on a tiled window set to Hidden.** It did before this
  change too. On a floating window Hidden removes it (29 px).
- **A web page was a separate window** until
  [ADR-103](/adr/ADR-103-web-pages-open-inside-the-plain-game-window), because an
  `AdwDialog` opens its own window over a plain one.
- **Switching to Hidden while running loses resizing by the edge on KWin**, until
  the next launch. GTK gives an undecorated plain window no resize edges and
  KWin gives a window without a bar none. Dragging the right edge by 80 px
  widened a decorated plain window and an `adw::Window` by 80, and an
  undecorated plain window by 0. So a game that starts Hidden is still an
  `adw::Window`, and shows Cordial's bar if switched back.

## Hyprland keeps Cordial's bar (2026-12-21)

This first left Hyprland with no bar, on the grounds that other windows there
have none, and 0.36.2 shipped that way. It was wrong. Default, Compact and Hidden
all came out the same, so there was no close button and no setting that gave one
back, only an environment variable. Hidden already serves whoever wants no bar.

Hyprland is recognised by `hyprland_toplevel_export_manager_v1`, not by its
environment variables, which a compositor nested inside it inherits. The
Hyprland rows measured above are of the old behaviour.

Nested Hyprland 0.57.2 and 0.56.2, `hyprland_gets_cordials_bar`: fails without
this 3 of 3 on each, passes with it 3 of 3, with a 46 px bar and a close button.
Live, Hidden gives 0 px, Compact 30 and Default 46 again. KWin still draws its
own. The bar puts the canvas 46 px lower, which the pointer lock has to allow
for. `tools/hyprland-drag-e2e.py` in a signed-out client passed on 0.57.2, once
with each bar. On 0.56.2 it fails about as often with the bar as without: 3 of 5
runs of this and 3 of 5 of 0.36.2, always from one of five quick right clicks
losing its release. That is an older fault, and its cause is not known.

Compact went from 40 px to 30 in the same change, so that whoever wants the
buttons and not the height has that choice. Default stays at the platform's size:
a short bar for everybody was tried and put back (f3431d2).

A compositor that offers, draws nothing and is not Hyprland still gets no bar.
Nothing in the protocol tells the two apart. `CORDIAL_SERVER_DECORATIONS=off` is
the way out there.

## ADR-056's uncovered row

With the bar outside the surface the engine covers all of the surface, so the
row would be there in an ordinary window too. It is not, on KWin with its bar
showing: with `CORDIAL_VISIBILITY_ANCHOR=off` GTK went on presenting and the
text editor appeared, 2 of 2 windowed and 2 of 2 fullscreen focuses, where sway
and Mutter fail (ADR-056). The row stays in fullscreen and Hidden, where KWin
may scan the game out directly, which a virtual output cannot show, and it stays
on every other compositor. Since 2026-12-25 it is uncovered only while GTK has to
paint, there as everywhere (ADR-056).

## Not known

- GNOME Shell itself. Mutter was run alone; that the Shell behaves the same is
  `INFERRED`.
- X11 is untouched: that runtime has its own native window.

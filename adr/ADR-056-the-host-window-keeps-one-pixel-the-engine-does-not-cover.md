---
title: "ADR-056: The host window keeps one pixel the engine does not cover"
---
**Status:** accepted. Amended 2026-12-25: the pixel is uncovered on demand and not
all the time, see [the last section](#on-demand-2026-12-25).
**Date:** 2026-10-08
**Related:** [ADR-011](/adr/ADR-011-wayland-and-libadwaita), [ADR-047](/adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame), issues #39, #53, #99

## Context

The engine draws into an opaque subsurface above the GTK window. With the
header bar showing, the window is partly uncovered, because the bar sits
outside the engine's rectangle. With no header bar -- fullscreen, or the Title
bar setting on Hidden -- the engine's rectangle is the whole window, and a
compositor that works out visibility from what is on top of what sees the GTK
surface as completely hidden.

A hidden surface gets no frame callbacks and no presentation feedback.
wlroots says so with `wl_surface.leave` and then silence; the engine's buffers
are `XRGB8888`, which a compositor treats as fully opaque whatever opaque
region is declared. GDK's frame clock will not paint again until the last
frame's callback arrives, so GTK stops painting: nothing in the window is laid
out, drawn or committed again until something uncovers it.

Three reported symptoms are that one state:

- **A text box takes focus in fullscreen and no editor appears** (#53, and
  Sober #1026 for the same shape on that client). ADR-047's gate waits for GTK
  to present a frame before lowering the canvas, GTK cannot present one, so the
  gate times out every second for as long as the box has focus and the editor
  never shows. Before the gate this was the lowering going ahead on a stale
  buffer.
- **Leaving fullscreen leaves the window half restored** (#39, and "the title
  bar is missing after leaving fullscreen" in #53). The header bar comes back
  by a relayout, a relayout is a frame-clock phase, and the clock is stopped.
  The engine goes on rendering at the fullscreen size, 46 px taller than the
  window's content area.
- **Title bar Hidden gives the first symptom in a tiled or maximised window**,
  with no fullscreen involved.

## What was measured

Nested headless sway 1.11 and nested headless Mutter 50.5 (the GNOME the
reporters run), 1280x800 output, signed out, Roblox 2.738.0.1397, the same
binary for both arms. A synthetic text box focused with the `fakefocus` verb
(ADR-019); `grim` photographs the composited output; "extent" is the surface
size the engine was last told. **The control is `CORDIAL_VISIBILITY_ANCHOR=off`**,
which removes the pixel from the binary being tested.

Sway, three runs of fullscreen, tiled, fullscreen, tiled:

| Arm | Fullscreen, text box focused | Tiled after leaving fullscreen |
|---|---|---|
| pixel on | canvas lowered 3 of 3 runs, 6 of 6 fullscreen focuses; editor visible in the photograph; extent 1280x799 | extent 1280x754 (header bar back, engine resized); lowered 6 of 6 |
| pixel off (control) | never lowered, 6 of 6 focuses; "no frame within 750 ms" logged on the first of each run (the log prints attempt 1 only); no editor in the photographs inspected | extent stays 1280x800 (bar not back), 6 of 6; never lowered |

Title bar Hidden on sway, tiled and exactly the output size: pixel off, no
frame within 750 ms; pixel on, lowered. A floating window with a drop-shadow
margin was lowered in both arms, because the shadow is uncovered surface.

Mutter 50.5, fullscreen, tiled, fullscreen, tiled: pixel off, no frame within
750 ms on both fullscreens, extent 1280x800 after leaving fullscreen (bar
not back), second tiled attempt also fails; pixel on, all four lowered,
extent 1280x754 after each exit.

The protocol trace (`WAYLAND_DEBUG=1`, sway, fullscreen, pixel off) shows GTK
did attach and commit a 1280x800 buffer after being asked, so the gate's
verdict -- no frame -- was about feedback, not about GTK. The surface had left
its output before the request.

**What this did not reproduce.** The freeze in #99: with input driven for three
seconds (294 moves) the engine presented 176 to 179 frames in fullscreen with
the pixel off, against 173 to 178 windowed. Whatever freezes #99's game is not
this.

**KWin does not need it (added 2026-12-24).** KWin 6.8.4, virtual 1280x800 output,
Roblox 2.749.0.1427, signed out, three launches per arm with two fullscreen and
windowed cycles in each; KWin's own window list confirmed fullscreen every time.

| Compositor, pixel off | Extent | Editor visible | After leaving fullscreen |
|---|---|---|---|
| KWin, its own title bar | 1280x800 | 6 of 6 | bar back, engine resized, 6 of 6 |
| KWin, Cordial's header bar | 1280x800 | 6 of 6 | bar back, engine resized, 6 of 6 |
| KWin, Hidden, maximised | 1280x800 | 6 of 6 | editor visible, 6 of 6 |
| sway, same script | 1280x800 | 0 of 6 | bar missing, 6 of 6 |

With the pixel on, KWin gave the same counts at 1280x799. Its source agrees: it
sends frame callbacks without asking whether something covers the surface. The
pixel stays there anyway, because a virtual output cannot show what happens once
KWin scans the game out directly.

## What it costs

Read from source, not measured (issue #446): on GNOME (Mutter 50.7) a window that
is not wholly covered gets neither direct scanout nor variable refresh rate, on
sway (wlroots 0.20.3) no direct scanout, and on Hyprland 0.57.2 no direct scanout
or tearing.

So since 2026-12-25 the pixel is uncovered only while GTK needs it, see
[the last section](#on-demand-2026-12-25).

## Decision

1. While no header bar is revealed, `HostWindow` shows a one-pixel black
   strip at the foot of the window (`visibility_anchor_height`, a bottom bar on
   the toolbar view). The engine's rectangle is read from the content area, so
   it is one row shorter -- 1920x1079 in fullscreen at 1080p -- and there is no
   second source of truth. The strip is hidden whenever the bar is revealed, by
   one notify on the reveal property, which every writer already goes through.
2. A window that opens with the bar hidden asks for one extra row of height,
   so the content comes out the size the caller asked for.
3. `CORDIAL_VISIBILITY_ANCHOR=off` removes the strip. It is the control for a
   before-and-after on one binary, as `CORDIAL_STACKING_GATE=off` is for ADR-047.

The strip is black rather than the window colour because the window colour is
near white under a light theme.

## Alternatives

- **Leave the gate to time out, and lower anyway when the surface is hidden.**
  Spends GTK's one painted frame on the guess that it was the transparent one,
  and a clock already waiting on an earlier callback paints nothing at all; a
  state that depends on what happened before the focus.
- **Nudge the engine subsurface by a pixel while arming.** No lasting cost, but
  the subsurface is placed from `android/wayland.rs`, which another change owns,
  and it moves the whole picture for the length of the wait. Superseded: the
  viewport, which is newer than this ADR, shortens the surface without moving it.
- **Declare a hole in the engine surface's opaque region.** A compositor
  ignores the region for a format with no alpha channel; the engine's is
  `XRGB8888`.
- **Ask for an alpha swapchain.** The engine's alpha channel is not guaranteed
  to be 1, and a hole in the picture is a worse failure than a missing row.
- **Keep the window permanently transparent over the canvas, stacked below.**
  Rejected in ADR-047; unchanged.

## Not fixed, and not known

- The game loses one row of pixels in fullscreen and with the bar hidden while the
  pixel is uncovered. At the common sizes that is a black line at the bottom edge.
- `INFERRED`: that Hyprland behaves like sway and Mutter here. #53's
  Hyprland report did not say whether the window was fullscreen or had its
  title bar hidden. KWin's grey screen in the same issue was a different cause
  (GTK's GL renderer in a process whose engine is on GLES), which ADR-047
  already handles.
- `INFERRED`: that this is not what freezes #99. It reproduces the editor and
  the exit-from-fullscreen failures, not a stalled engine, and nothing here ran
  NVIDIA 580 on Mutter.
- The crash on leaving fullscreen in #39 (a SIGSEGV on the first swapchain
  recreation of the exit transition) is unrelated and unexplained.
- Not measured: a real game with a real focused TextBox. The box was
  synthetic, so the measurement shows GTK can present and the canvas is
  lowered, not what a particular game's box looks like.

## On demand (2026-12-25)

1. The strip lies under the engine's surface and takes no room, so the engine is
   sized to the whole window. While GTK needs frames the surface is *shown* one row
   shorter, through its `wp_viewport` destination. The engine is not told, or every
   text box would resize it. The picture is squeezed by one row for that time.
2. The row is uncovered while a text box or dialog wants the engine lowered, and
   from any paint of GTK's until 250 ms after the compositor has answered the last
   one. `rows_to_uncover` is the decision and `watch_painting` the second signal.
3. That second signal is why there is no list of what needs a frame. A GTK that has
   gone quiet can still paint one frame while covered. Leaving fullscreen, a notice
   or a new scale paints it, that uncovers the row, and the rest follows. The end of
   a fullscreen the compositor starts takes the same way, and GDK applies a
   configure at once when its frame clock is stopped. The question whether GTK was
   answered is put 16 ms after a paint, not from inside it. Asked inside (0.37.7),
   GTK 4.14.5 ran its clock without a pause while a web page or text box waited for
   its frame. In the 0.37.7 AppImage a web page then stood still for about 0.75 s of
   every 1.77 s; 0.37.5, with the same GTK and WebKit files, did not.
4. Without `wp_viewporter`, or with `CORDIAL_NO_CANVAS_CLAMP`, the row is permanent
   as before. `CORDIAL_VISIBILITY_ANCHOR=always` asks for that, `off` still removes
   the row altogether.
5. The commit that applies the height goes through the gate that already keeps
   Cordial's commits out of the driver's present
   ([ADR-011](/adr/ADR-011-wayland-and-libadwaita)).

**Measured**, signed out, Roblox 2.749.0.1427, synthetic text box, hidden 1280x800
screens, the same binary in every row. Three launches per arm, two fullscreen
visits in each.

| Compositor | `CORDIAL_VISIBILITY_ANCHOR` | Fullscreen extent | Editor visible, fullscreen | Bar back after fullscreen |
|---|---|---|---|---|
| sway 1.12 | unset | 1280x800 | 6 of 6 | 6 of 6 |
| sway 1.12 | `always` | 1280x799 | 6 of 6 | 0 of 6 |
| sway 1.12 | `off` | 1280x800 | 0 of 6 | 0 of 6 |
| Mutter 51.2 | unset | 1280x800 | 6 of 6 | 6 of 6 |
| Mutter 51.2 | `always` | 1280x799 | 6 of 6 | 6 of 6 |
| Mutter 51.2 | `off` | 1280x800 | 0 of 6 | 0 of 6 |
| Hyprland 0.57.2, nested in KWin | unset | 1280x800 | 6 of 6 | 6 of 6 |

- **Mutter no longer refuses the window.** Over 60 s of pointer motion in
  fullscreen, three launches per arm, it logged "No fullscreen candidate" for every
  frame with the permanent row (about 3,600 a launch) and for none by default.
- **Pointer motion does not uncover the row.** Not in those frames, and on sway not
  in 180 s, one run in fullscreen and one with the bar Hidden.
- **The extra commits stay out of the driver's present.** gdb held the render thread
  between the sync points and the buffer while boxes opened and closed: 200 boxes
  on sway and 300 on Mutter, no error, one run each. Builds without the gate died of
  "no buffer attached" under the same hold, before the first box opened.

The permanent row no longer brings the bar back on sway; 0.37.2 fails the same way,
4 of 4. The strip goes when the bar is asked for, before GTK has painted one. That
is still so wherever the row is permanent.

**Repeated 2026-12-28**, after the header bar stopped sliding (#598), without
Roblox: an opaque shared-memory subsurface stood in for the engine, and the probe
went through this gate. Three launches per arm and six fullscreen visits each, on
hidden sway, Mutter and KWin. It got a presented frame in fullscreen 18 of 18
times on each, by default and with `always`, and 0 of 18 with `off`. The bar came
back in every visit of every arm, `always` on sway included, and also with the
sliding bar restored (one launch per arm). So this stand-in does not show the sway
bar failure above, and whether a real client still has it is not known. KWin
failing with `off` here, unlike in ADR-074, is not explained.

**Not known**

- `INFERRED`: that this gives GNOME variable refresh rate and direct scanout back.
  Not being refused is necessary for it, and a hidden screen cannot show the rest.
- `INFERRED`: that the gate holds on NVIDIA's driver; only Mesa on AMD was run.
- `INFERRED`: notices and web dialogs, which take the same two signals and were not
  opened in a run.
- Whether Hyprland needs the row at all: one launch with it off passed.

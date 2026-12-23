---
title: "ADR-080: The engine asks for the pointer lock and the compositor grants it"
---
**Status:** accepted, 2026-12-22. Records decisions already in the code, which until now were explained only in its comments.
**Related:** [ADR-011](/adr/ADR-011-wayland-and-libadwaita), [ADR-047](/adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame), [ADR-060](/adr/ADR-060-hyprland-takes-the-camera-button-when-the-lock-activates)

## Who decides

Two things ask for the lock, and either is enough:

- **The engine**, through `nativeGetMainWindowIsMouseLockedCenter`, which Cordial
  polls. This covers first person and shift lock.
- **A right or middle button held over the canvas.** This is Cordial's own
  policy, because a camera drag otherwise ends at the edge of the window. The
  left button is left out: it drags sliders and scrollbars in Roblox's own
  interface, and a locked cursor would freeze them.

While the window has focus the engine's answer is final, unless a dialog or the
text editor of Cordial's is in front of the canvas. There is no way out on
Escape. There was one, and it duplicated what the engine does: Escape opens
Roblox's menu, and that drops the request.

Measured on 2026-09-04, engine 2.736.0.1408, signed in, in a joined game under a
nested sway: the answer went to true on scrolling into first person and back on
scrolling out, to false on Escape and to true again on the second Escape.

While the window does not have focus Cordial decides nothing. The lock is
requested `persistent`, so the compositor pauses it on focus loss and restores
it afterwards. Alt-tab also makes the engine stop asking, and releasing the lock
then would destroy the object the compositor is about to restore.

## The answer left over from a right drag

mocktail's `src/window/window_pointer_capture_owner.cc` (Apache-2.0) records that
the engine starts answering true as soon as it sees the right button go down. If
so, the answer is still true when the button comes up, and Cordial would take an
ordinary camera drag for first person and keep the cursor. Cordial adapts
mocktail's state machine: after a drag that was only a drag, the answer is
disregarded until it reads false once, or for one second.

In the same session of 2026-09-04 this was not seen: holding the right button in
third person left the answer false for the whole drag. That is one build, one
game and one camera state, so it does not refute mocktail. The latch is kept
because it does nothing when the engine does not behave that way, it left a right
drag inside first person alone, and if it is ever wrong it costs a second and a
line in the log. That the engine does this stays `INFERRED`.

## What is constrained, and with whose pointer

The lock is requested with **GDK's** `wl_pointer`. One requested with Cordial's
own can be acknowledged while the real cursor, which GDK owns, stays free.

The surface depends on the compositor:

| Compositor | Surface | Why |
|---|---|---|
| KWin | toplevel | it activates a lock on a subsurface and still lets the cursor leave it (KDE bug 463088) |
| sway | toplevel | it activates a lock only on the surface with keyboard focus, and never answers for the canvas (#413, sway 1.12) |
| Hyprland up to 0.56 | toplevel | it never answers for a subsurface |
| Hyprland 0.57 | canvas | it never answers for the toplevel (ADR-060) |
| others | canvas | that surface has the pointer |

KWin activates a toplevel lock only while the pointer is inside the toplevel's
input region, and Cordial cuts the canvas out of that region so that clicks reach
the engine. On this path the canvas stays in it.

`CORDIAL_POINTER_LOCK_SURFACE=toplevel|canvas` overrules the choice.

A toplevel lock takes pointer focus off the canvas. Every pointer handler
therefore treats a confirmed lock as proof that the event is the engine's.

## A refused or dead lock

A compositor may decline a lock and has no way to say so, so a request with no
`locked` within a second is reported once. A lock that was deactivated and not
restored within a second, with the pointer over the canvas, is dropped and asked
for again. Without that the camera would stay dead. The second case is `INFERRED`
from the protocol and from user reports; it has not been observed.

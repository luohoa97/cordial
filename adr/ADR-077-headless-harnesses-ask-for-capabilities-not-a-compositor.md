---
title: "ADR-077: Headless harnesses ask for capabilities, not a compositor"
---
**Status:** accepted
**Date:** 2026-11-09, revised 2026-12-21
**Related:** [ADR-011](/adr/ADR-011-wayland-and-libadwaita), [ADR-019](/adr/ADR-019-development-control-surface)

## Context

Every harness under `tools/` that needed a display had its own copy of the same
setup: a sway config, `WLR_BACKENDS=headless`, a stamp file and a
`distrobox enter cordial` wrapper. A KDE machine with `kwin_wayland` and no sway
could not run any of them, although the client itself runs under KWin's virtual
backend.

The harnesses do not need the same things. Some need only a display, one needs a
photograph of the composited output, and the input tests need a virtual keyboard
and pointer held open, which are wlroots protocols KWin does not have.

## Decision

`tools/headless_compositor.py` starts the compositor. A harness names the
capabilities it needs and gets the first backend that has them all, or an error
naming the one that is missing. It never gets a weaker experiment.

| Capability | Meaning | sway | KWin |
|---|---|---|---|
| `launch` | a private display | yes | yes |
| `ipc` | list windows; move, resize and fullscreen them | yes | yes |
| `screenshot` | photograph the composited output | yes | yes |
| `virtual_input` | hold a virtual keyboard and pointer open | yes | no |
| `output_resize` | change the output mode while running | yes | no |
| `no_focus` | refuse the client the focus | no | yes |

| Harness | Asks for | Run under KWin |
|---|---|---|
| `frame-pacing-check.py` | `launch` | yes |
| `startup-freeze-survey.sh` | `launch`, `virtual_input` for `NUDGE=1`, `no_focus` for `NOFOCUS=1` | yes, with `NOFOCUS=1` |
| `text-entry-check.sh` | `screenshot` | up to the search box, see below |
| `pointer-lock-e2e.py`, `touch-e2e.py` | `virtual_input` | cannot |
| `text-input-e2e.py` | all but `no_focus` | cannot |

`text-input-e2e.py --x11` and `hyprland-drag-e2e.py` still start their own: the
nesting is what they test.

- **sway comes first.** The rates written in `startup-freeze-survey.sh` were
  measured on it, and installing KWin should not change what a rerun is compared
  with. `CORDIAL_HEADLESS_COMPOSITOR` or `--backend` chooses.
- **Commands run in the `cordial` distrobox where distrobox is installed**, and
  on this host otherwise, or if the box has no compositor that will do.
  `CORDIAL_HARNESS_BOX=none` or `--direct` chooses the host.
- **The private `XDG_RUNTIME_DIR` is set inside the box, never on
  `distrobox enter`.** Rootless podman finds its containers through that variable.
- **KWin gets a private bus that can start nothing.** On the real one it would
  take the name `org.kde.KWin`. With the stock configuration, a private bus
  started the accessibility bus and the document portal with their sockets in
  the developer's own runtime directory, over the ones already there.
- **The client stays on the real session bus**, because that is where the keyring
  is. A signed-in profile started without one comes up signed out, writes that to
  a file, and the next ordinary launch moves the file into the keyring over the
  saved login.
- **`--no-focus` needs KWin**, which gets a forced `acceptfocus=false` window rule on
  the client's app id. sway's `no_focus` has no effect on the first window in a
  workspace (sway(5)), so `NOFOCUS=1` rows taken on sway measured a focused client,
  and it is now refused there.
- **`stop` kills by a marker in the argv of what this session started**, not by
  the pids in a state file, which may belong to something else by then.

## What was measured

KWin 6.8.4, 2026-12-21, in a PID namespace with a stand-in for the outer session:

- `frame-pacing-check.py --backend kwin`, signed out, real engine: 1,357 presents,
  877 moves accepted, p50 16.7 ms.
- `startup-freeze-survey.sh` with `NOFOCUS=1 COMPOSITOR=kwin`: `Landing`, 741 then
  781 presents, `HEALTHY`. One run each, so these say the harness works under KWin
  and nothing about pacing or the freeze.
- `text-entry-check.sh`: the client read its login from the keyring and the
  composited screenshots were taken. It got no further, because the account had
  been signed out by the run that found the point about the bus above.
- No-focus, a GTK and a Qt client, twice each: focus refused 4 of 4 with the rule
  on the client, and taken 4 of 4 with it on another name. The first version
  (`FocusStealingPreventionLevel=4` and a window holding the focus) let the client
  take it every time it could be tested. It had been checked with alacritty only.
- Move, resize, fullscreen and restore read back exactly on a resizable client. A
  fixed-size one raises after five seconds rather than being taken as resized.
- ScreenShot2 writes R, G, B, X (QImage format 16), and its call deadlocks unless
  the pipe is drained while it is in flight.

sway 1.12, 2026-12-21, real engine, signed out, one run each:

- `text-input-e2e.py --visibility` in all four window modes: 48 of 48, the same as
  the harness it replaces. `touch-e2e.py` passes on both as well.
- `pointer-lock-e2e.py` passes. `frame-pacing-check.py`: p50 16.8 ms, 60 fps.
  `startup-freeze-survey.sh`: `Landing`, `HEALTHY`.
- sway's `no_focus` with one KWrite window: it took the focus with the rule on it, with
  the rule on another name, and with no rule.

**`INFERRED`:**

- `text-input-e2e.py` without `--visibility`, and typing in `text-entry-check.sh`,
  need a signed-in profile and have not been run since they moved to the runner.
- The distrobox path was run against a stand-in that refuses a changed
  `XDG_RUNTIME_DIR`, not against podman.

## Alternatives

**cage.** One client, and a seat that never gains a keyboard. It would start, look
green and switch off the input paths under test.

**`mutter --headless`.** Dies within a second of the engine presenting
(`examples/pointer_capture_probe.rs`).

**weston.** Has only `launch`, and nobody has run a client under it here. Add it
with the run that shows it works.

**Input into KWin through uinput.** The device is visible to the developer's own
session, which is the accident a nested compositor exists to prevent.

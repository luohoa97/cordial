# The pointer lock's shared state

Every static behind the pointer lock and the held camera drag, taken on
2026-12-22 from `60fcdcef`, just before they became fields of two structs.
Why the lock behaves as it does is
[ADR-080](../adr/ADR-080-the-engine-asks-for-the-pointer-lock-and-the-compositor-grants-it.md)
and, for Hyprland, [ADR-060](../adr/ADR-060-hyprland-takes-the-camera-button-when-the-lock-activates.md).

## The short answer

**One thread writes all of them, and no ordering is relied on anywhere.** The
second thread that reads some of them is the control socket's, for the
`pointerlock` report, and it only prints them. They are atomics because a Rust
`static` has to be `Sync`, not because threads coordinate through them.

## Threads

- **pump**: the main thread, in `looper::pump` -> `pump_input_events` ->
  `WaylandWindow::pump_window`. `open`, every Wayland listener and every key and
  button handler run on it. The listeners also run inside GTK's turn of the loop
  (`host.0.pump()`), because GDK dispatches the same queue.
- **devctl**: `cordial-devctl`, the control socket's thread, in
  `pointer_lock_report`.

How that was established: by reading the call paths, and by running a build that
printed the thread at each kind of access. It was driven through the pointer-lock
cases in KWin and in Hyprland 0.56.2, which between them reach every field. Every
access came from the main thread except the report's, which came from
`cordial-devctl`.

X11 has its own lock (`X11PointerLock`) and shares only the second table, from
its own pump on the same main thread (read, not run).

## The lock and the drag: `wayland/lock_state.rs`, `LOCK`

Orderings are store / load / read-modify-write. A dash under "Relied on by" means
nothing relies on it.

| Old static | Field | Type | Written by (all pump) | Read by | Orderings | Relied on by |
|---|---|---|---|---|---|---|
| `POINTER_LOCK_ACTIVE` | `active` | `AtomicBool` | `locked`, `unlocked`, `release_pointer` | pump: the lock decision, the pointer handlers, the stale-motion flush; devctl | Release / Acquire | - |
| `POINTER_LOCK_REQUESTED` | `requested` | `AtomicBool` | `lock_pointer`, `release_pointer` | pump: the stale-motion flush; devctl | Release / Acquire | - |
| `POINTER_ON_CANVAS` | `on_canvas` | `AtomicBool` | `wl_pointer` `enter`, `leave` | pump: the pointer handlers and the lock decision; devctl | Release / Acquire | - |
| `ENGINE_OWNS_LOCK` | `engine_owns` | `AtomicBool` | `sync_pointer_lock_inner`, `release_pointer` | pump: `locked` | Release / Acquire / AcqRel swap | - |
| `LOCK_SURFACE_SWITCHED` | `surface_switched` | `AtomicBool` | `sync_pointer_lock_inner` (Hyprland only) | pump: `constrain_toplevel` | - / Acquire / AcqRel xor | - |
| `LOCK_SURFACE_PROVEN` | `surface_proven` | `AtomicBool` | `locked` | pump: `lock_wants_the_other_surface` | Release / Acquire | - |
| `LAST_POINTER_BUTTONS` | `buttons` | `AtomicI32` | `dispatch_pointer_button` | devctl only | Relaxed / Relaxed | - |
| `LOCK_WANTED_BEFORE_RIGHT_DRAG` | `wanted_before_drag` | `AtomicBool` | right button down, up | pump: right button up, the lock decision | Release / Acquire | - |
| `SHIFT_DURING_RIGHT_DRAG` | `shift_in_drag` | `AtomicBool` | right button down, up; shift down | pump: as above; devctl | Release / Acquire | - |
| `AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG` | `awaiting_engine_unlock` | `AtomicBool` | right button up, `sync_pointer_lock_inner` | pump: right button down, the lock decision; devctl | Release / Acquire / AcqRel swap | - |
| `RIGHT_DRAG_LATCH_SINCE` | `latch_since_ms` | `AtomicI64` | right button up, `sync_pointer_lock_inner` | pump: the lock decision | Relaxed / Relaxed | - |
| `DRAG_HOLD` | `hold` | `Mutex<DragHold>` | button, `leave`, frame, `unlocked`, end of batch | pump: the lock decision; devctl | mutex | the report never sees half an update |
| `FRAME_WATCH_ACTIVE` | `frame_watch` | `AtomicBool` | `open`, once | pump: `drag_lock_usable`, a button coming up; devctl | Release / Acquire | - |
| `EVENTS_SINCE_FRAME` | `events_since_frame` | `AtomicU32` | the frame-watching pointer, relative motion | pump: the frame | AcqRel add, AcqRel swap | - |
| `LAST_COUNTED_EVENT_MS` | `last_counted_event_ms` | `AtomicI64` | the same two | pump: end of batch | Relaxed / Relaxed | - |

## Movement between two reports: `input/mouse.rs`, `MOUSE_MOTION`

| Old static | Field | Type | Written by (all pump) | Read by (all pump) | Orderings | Relied on by |
|---|---|---|---|---|---|---|
| `MOUSE_LAST` | `last` | `AtomicU64`, two `f32` | every absolute report; reset on enter, leave, lock and unlock | the next report, the idle keep-alive | Release / Acquire / AcqRel swap | - |
| `PENDING_UNLOCKED_DELTA` | `pending` | `AtomicU64`, two `f32` | relative motion; the same resets; a dialog opening or closing | the next report, the stale flush | Release / Acquire / AcqRel swap | - |
| `PENDING_UNLOCKED_DELTA_SINCE_MS` | `pending_since_ms` | `AtomicU64` | with `pending` | the stale flush, relative motion | Release / Acquire | - |
| `LAST_POINTER_MOTION_MS` | `last_motion_ms` | `AtomicU64` | `wl_pointer.motion` | relative motion | Relaxed / Relaxed | - |

## Where the line was drawn

A static belongs here if the lock decision or the camera's movement writes or
reads it and nothing outside does. The five files held 39; 19 moved. What stayed:

- Four listener tables and eight values read once from the environment. They do
  not change.
- Three that only stop a line being logged twice, each used in one function.
- `FAKE_ENGINE_LOCK` and `FAILED`: whether and how the engine is asked, which X11
  uses too. devctl *writes* `FAKE_ENGINE_LOCK` (Relaxed; it is a single flag, so
  nothing more is needed).
- The camera's acceleration setting. It is a setting, changed by the live-settings
  socket.
- `POINTER_SEEN_AT` and `LAST_MOUSE_MOVE_MS`: the join seed and the idle throttle
  read them, and the second is read on the render thread.

**Not every piece of lock state was a static.** `WaylandWindow` holds
`locked_pointer`, `lock_requested_at`, `lock_inactive_since`, `engine_lock_poll`,
`pointer_buttons` and `pointer_pos`. They were left alone, so the state is now in
two places and not one.

## Values that change together, and are not changed together

None of these can go wrong today except where it says so, because one thread does
all the writing. They are what would break if a second thread ever wrote.

1. **`requested` and `active`.** `release_pointer` clears `requested` first and
   `active` last, with the protocol calls between. The report can land between
   them and say `requested=false confirmed=true`. This one can happen; it is
   cosmetic.
2. **`requested` and `locked_pointer`.** `lock_pointer` sets `requested` before it
   knows whether a lock was created. If libwayland returns null, `requested` stays
   true with nothing requested, until the next release. Wrong on one thread, but
   needs an allocation failure.
3. **`on_canvas` and `active` when a toplevel lock activates.** The compositor
   sends `leave` and then `locked`. If a batch of events ends between them, both
   read false, and `reconcile_pointer_buttons` releases a held left button.
   Camera buttons are covered by `DragHold`. `INFERRED`: read from the code, not
   seen.
4. **`awaiting_engine_unlock` and `latch_since_ms`.** Two stores. A reader between
   them sees the latch set with no start time, so its one-second limit does not
   apply.
5. **`pending` and `pending_since_ms`.** `accumulate` loads, adds and stores. A
   report taking the value between the load and the store would have it added back,
   and that movement would be sent twice.
6. **`events_since_frame` and `last_counted_event_ms`.** Counted, then timed.
   Harmless either way round: the time only ends a hold after twenty seconds.
7. **`buttons` and `WaylandWindow::pointer_buttons`.** A copy, stored after the
   original. The report could read the original and the copy could go.

## Found while reading, and not fixed

- **`pointer_lock_report` calls GTK and the engine from the devctl thread**
  (`host.0.focused()` and the JNI getter). GTK is main-thread only, and the
  `SAFETY` comment on `HostWindowCell` says it is only touched there.
- **On KWin an unlocked cursor report carries the movement before it.** KWin sends
  `wl_pointer.motion` first and `relative_motion` second, so the relative sample is
  handed to the next report. Moving the pointer by 1, 2, 3 ... 12 gave reports
  whose `x` moved by the right amount and whose `dx` was 0, 1, 2 ... 11.
  `log-platform.md` left open whether a real compositor does this. The total stays
  right and one report late. The engine's cursor uses `x`, so nothing visible is
  known to follow from it.
- **A quick right click on Hyprland 0.56 is sometimes left held.** The real release
  and the `leave` caused by the lock can arrive in one pump, and `DragHold` then
  takes the release for one Hyprland invented. The camera stays held until the next
  click. In `tools/hyprland-drag-e2e.py`, "a quick right click, five times" failed
  in 2 of 13 runs before the state moved and 3 of 13 after. That GTK's dispatch and
  `read_display` in the same pump supply the two halves is `INFERRED`. Hyprland 0.57
  locks the canvas, sends no `leave`, and passed 6 of 6.
- **`CORDIAL_FORCE_POINTER_LOCK` logs that Escape releases the lock.** It does not
  any more.

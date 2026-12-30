# NEXT.md archive: Window, graphics and frame rate

Moved verbatim from `docs/NEXT.md` (only relative links changed). A record of what was
measured and ruled out at the time, not a statement of what is true now.
Section numbers such as §0 or §1d may point at another of these files;
[NEXT.md](../NEXT.md#the-record) says which.

## #63 reproduced on demand: the engine records a failed Vulkan call before its device exists, 2026-10-15

The `SIGSEGV` at `libroblox.so+0x29b4349`, fault address `0x5a0`, "seen 2/11,
not reproduced since" (#63), reproduced unaided twice in 65 launches under gdb
and once in 10 without it, always on a headless sway using the pixman renderer,
and then in both attempts once the cause below was forced.

What the crashing function is: in 2.738.0.1397 it is the recorder behind the
engine's `VULKAN ERROR: %s returned %d` path. It keeps a short history
(`Call`, `Error`, `PrevError`, `FrameIndex`, `History`) and reads a global
pointer to the graphics device, `+0x5a0`, to do it. That pointer is stored
once the Vulkan device is created and zeroed when it is torn down. The
recorder runs only in processes whose per-process sampling draw (a value
computed once and cached, `% 10000`) comes up under a threshold, which is why
it is an intermittent crash and not a constant one.

What triggers it here: the first `vkGetPhysicalDeviceSurfaceCapabilitiesKHR` of
every launch returns `VK_ERROR_SURFACE_LOST_KHR` when the compositor
advertises no `zwp_linux_dmabuf` (sway and cage on pixman, weston headless).
`VULKAN ERROR ... -1000000000` is in 77 of 77 engine logs from that
configuration and in none from KWin or from sway with the GLES renderer. The
engine goes on and the next query works; only a sampled process falls over,
in the recorder, because the device pointer is still null at that moment.

Control: the draw was forced to zero in the loaded library's data (gdb, at the
linker's `mcpelauncher_linker_notifylldb`, which is the only way this was
touched and only to reproduce). Software-rendered sway: crashed at the same
address on the first run, both times. Sway on `WLR_RENDERER=gles2`, which does
advertise dmabuf: 3 of 3 clean and Landing reached.

**What did not work, so nobody repeats it:** retrying the failed query in the
Vulkan interposer. Forty retries ten milliseconds apart (400 ms) still got
`SURFACE_LOST` and the forced-draw run still crashed. Whatever makes the first
query fail is not gone after 400 ms. The engine creates its Vulkan device twice
per launch, and the first query comes before "surface handed to the engine" in
Cordial's own log (INFERRED that this ordering is why it fails). Nothing was
committed for it.

**Not established:** that this is what the original 2/11 was. Those runs were
on X11 (`CORDIAL_X11=1`) on a machine with dmabuf, so some other first Vulkan
call may have failed there; the crash site is the same. Not established either
that any user outside a software-rendered compositor can meet it. And the two
Vulkan results (`SURFACE_LOST` on dmabuf-less compositors, the recorder's null
read) are measurements on 2.738; 2.742 was not checked for the second.

**#35's `DeviceUtils` is corrected the same day.** The class is in none of the
three dex files of 2.742.0.1059, and a gdb log of every `FindClass` and
`GetMethodID` the engine makes in a run never contains it, though the engine
logs `Failed to find class 'DeviceUtils'` three times. It is not an unanswered
Android expectation; see the comment on `DeviceUtils` in `native/init_params.cpp`.

**Not true of 2.749.0.1427 (2026-12-21, #279).** Its dex declares the class, and
a `CORDIAL_JNI_TRACE=1` build shows the engine calling the getter with a
`Context`. It is answered now. 2.742 was not rechecked.

## #63: why the surface is lost, and what Cordial does about it, 2026-10-15

Corrections to the section above, from reading Mesa's WSI and a bare Vulkan
probe with no Roblox in the process. The query does not fail "first" and the
ordering against "surface handed to the engine" is not the cause (that line was
labelled INFERRED and is wrong): a hardware Vulkan device cannot present to a
Wayland compositor with no `zwp_linux_dmabuf_v1`, because Mesa binds `wl_shm`
only for software devices (`wsi_common_wayland.c`, `registry_handle_global`
and the `!wl_dmabuf && !wl_shm` test in `wsi_wl_display_init`). The engine
fails on both of its two device creations per launch (2 `VULKAN ERROR` lines
in every engine log, not 1). Cordial now withholds Vulkan there; see
[ADR-061](../adr/ADR-061-vulkan-is-withheld-where-the-compositor-has-no-dmabuf.md).

Measured on the 2.738 engine, unsigned, nested headless sway, `cordial-run`
from a clean tree, 10 launches an arm:

| arm | compositor | `VULKAN ERROR ... -1000000000` per launch | SIGSEGV |
|---|---|---|---|
| before | sway pixman | 2 (1 where it crashed) | 3 of 10, then 0 of 10; 1 of 4 in a screenshot run |
| after | sway pixman | 0 | 0 of 10 |
| after, `CORDIAL_FORCE_VULKAN_WITHOUT_DMABUF=1` | sway pixman | 2 | 0 of 10 |
| after | sway gles2 | 0 | 0 of 10 |

The three crashes in the first run were all `libroblox.so+0x29b4349`, fault
address `0x5a0`, with no gdb and nothing forced. The crash is a random draw per
process, so a clean arm is weak evidence by itself; the evidence is the error
line going from 2 a launch to 0 while the forced control puts it back.
On pixman sway the client now draws the landing screen on OpenGL ES; on Vulkan
it drew nothing.

**Not established:** that the 2 of 11 on X11 were this (they were on a machine
with dmabuf); behaviour on a compositor that advertises dmabuf but whose
hardware device cannot import it; GTK's own renderer, which also reports
`VK_ERROR_SURFACE_LOST_KHR` on pixman sway (four `Gdk-WARNING` lines a launch)
before falling back, and which the shell's renderer choice does not account for.

## The launcher says what it was doing when its window does not appear, 2026-10-15

For #38 and #88: a launcher that "starts, uses a core and never shows a window"
printed nothing, and the one WAYLAND_DEBUG trace from COSMIC stops right after
GTK binds `xdg_wm_base`, which is also where a healthy run is about to do its
portal and accessibility-bus calls. Nested sway, KWin (`--virtual`), weston
(headless), cage and Hyprland all mapped the launcher, so it is not those
compositors' protocol sets. KWin and Hyprland advertised dmabuf in those
runs; sway (pixman), weston headless and cage did not.

`startup_watch` records the step `start()` has reached and, if no window has
mapped after 20 s, prints one paragraph: that step, whether the main thread was
spinning or waiting, and the variables that choose a backend and renderer.
Provoked by stopping the compositor after GTK bound `xdg_wm_base`: it printed
once, naming "built the window; waiting for GTK to map it" and "0% busy". With
the compositor running it printed nothing. **Not observed:** the spinning case,
which is what the reporters describe and which this machine cannot produce.

## The stall report now carries the main thread's stack, 2026-10-15

For #38 and #88. Nested cosmic-comp 1.10, labwc 0.9.6, river 0.3.17, Wayfire
0.10.1 and Mango 0.18.1 (built from its main branch) each mapped the 0.30.0
launcher (`get_toplevel` once, configure acked, a buffer attached), in
addition to the five compositors measured earlier. So no compositor named in
those reports reproduces it here. What cannot be ruled out from here is the
machine: the reporters' Mesa, driver and Flatpak sandbox.

The stall paragraph said the main thread was spinning or waiting but not
where. It now adds the stack, taken by signalling the main thread, so a
Flatpak user with no gdb in the sandbox can paste it. Provoked by stopping a
nested labwc (SIGSTOP) after GTK bound `xdg_wm_base`: the paragraph named
`wl_display_dispatch_queue` under `libVkLayer_MESA_device_select` under
`vkEnumeratePhysicalDevices`, i.e. GTK's Vulkan device enumeration waiting on
the compositor. **That is what a stopped compositor does, not what the
reporters have;** it shows the capture works and that Vulkan enumeration on
Wayland is a place the launcher can wait before it creates a toplevel.
**INFERRED**, not measured on a reporter's machine: that this is where theirs
stops. `NODEVICE_SELECT=1` is Mesa's switch for that layer and is untried.

## Cordial picks GTK's cairo renderer itself when Vulkan is not working, 2026-10-01

The remaining half of #53. `cordial_shell::gtk_renderer` decides from the Vulkan
probe, started in `cordial-run`'s `main` and collected in `wayland::open` before
GTK realises the window, so a healthy machine waits 0-10 ms (the probe is about
60 ms and runs while the engine loads). No loader, `vkCreateInstance` failing, no
devices or only a CPU renderer sets `GSK_RENDERER=cairo`; a user's own value is
never touched or probed; a probe that hangs or crashes changes nothing.
`CORDIAL_GRAPHICS=gles` with working Vulkan is deliberately **not** a trigger:
GTK stayed on Vulkan and presented. On the #53 reproduction (nested KWin, no
Vulkan, `fakefocus` x3) the user-set `ngl` control lowered 0 of 3 and the
automatic choice 3 of 3 under presented frames. **Not observed**: the editor
being drawn, which no capture here can see; and anything on the reporter's own
machine. See ADR-047.

## Fixed in part: the grey screen of #53 reproduces with no Vulkan, and the restack is now gated, 2026-09-30

Nested KWin, `VK_ICD_FILENAMES=/nonexistent`, signed out, `fakefocus`: the engine
falls back to GLES3, GTK to its GL renderer, and GTK then never attaches a buffer
to the window surface again (`gdk_gl_context_make_current() failed` every 15 s,
`repaint_now: no GTK frame landed within 40ms`). The old ordering lowered the
canvas regardless, three times out of three, over the last opaque buffer. With
Vulkan present, or with `GSK_RENDERER=cairo`, GTK presents and nothing is wrong.
The restack now waits for a presented GTK frame and otherwise keeps the canvas
above; see ADR-047. **The editor was still invisible in that configuration**;
choosing cairo automatically was done on 2026-10-01 (entry above). This also
corrects the 2026-09-23 note that forcing `repaint_now`'s miss did not reproduce
it: that forced the timeout on a GTK that then painted late,
which is not the same as a GTK that never presents. `after-paint` is not
evidence of a commit; it fired on a frame with no attach behind it.

## Open: `docs/adr/ADR-019`'s nested-weston fullscreen claim did not reproduce headless, 2026-09-28

**Closed 2026-12-28:** ADR-019 holds no such claim, and fullscreen has since been
checked on headless sway, KWin and Mutter
([ADR-056](../adr/ADR-056-the-host-window-keeps-one-pixel-the-engine-does-not-cover.md)).
Weston was not run again.

Told that nested sway does not engage GTK fullscreen but nested weston does,
a `weston -B headless --renderer=gl -S <name> --fake-seat` instance was built
to re-run the multi-line editor's fullscreen checks away from the
maintainer's own session (`wayland-0`, in active use). `devctl fullscreen`
against a CordialTest client on that display reported the command accepted
(`info`'s `accepted` counter incremented) but the canvas extent, read back
from `devctl info`, never changed from the windowed `960x754`, and no new
`vkCreateSwapchainKHR` line appeared in the client log — `window.fullscreen()`
was called (`host_window::HostWindow::set_fullscreen`) but weston's
`desktop-shell` never sent a bigger configure. Both `weston-screenshooter`
(hangs indefinitely, no output file, protocol most likely not enabled by
`desktop-shell`) and `grim` (`"compositor doesn't support the screen capture
protocol"`, expected — weston is not wlroots) failed to capture the
compositor's own composited frame either, leaving no way to see the GTK
chrome and confirm or refute the grey-screen bug from that side; only
`cordial_screenshot` (the engine's own swapchain) was available, which cannot
see the GTK overlay at all. **Real-GNOME-session verification of the
fullscreen grey bug and the windowed/fullscreen editor-sizing checks is still
outstanding** — this session's launch budget (5, spent partly on two repeats
of the existing startup freeze) did not stretch to diagnosing the headless
weston setup further. What *did* verify live, via `devctl fakefocus 1 ...`
and `settext` on a signed-in CordialTest client (not a real game's box):
`multiline=1` in the spec draws the `gtk::TextView` overlay, and multi-line
text (three lines, a wrapped line) is visible and correctly placed while
"typing" via `settext` — `grim` on the *sway* nested compositor (which does
composite the window, unlike headless weston here) confirms this
screenshot-side. A single Esc releasing the editor could not be tested at
all: `fakefocus`'s synthetic handle is not a box the engine itself ever
focused, so the engine has nothing to blur on Escape, and a real evdev key
delivered through `devctl key`/`tap` goes straight to `nativePassKeyEvent`
(the engine path), not through GDK to the widget — a real in-game multi-line
`TextBox`, focused by a real click, is needed to exercise this.

## Open: the corners bleed through, and it is the opaque region again, 2026-08-28

Reported with a screenshot: at the four corners of the window, **the desktop
behind Cordial is visible** -- the actual terminal underneath, not a white or
grey fill -- against a sharp-cornered Roblox rectangle inside a rounded window.
Described first as "white stuff bleeding out, like forming a sharp corner, like
it fades in and out like roblox is getting layered as we go".

**This is the third instance of one defect, and the first two are already
fixed.** `b8ae6f7` stopped claiming the CSD drop-shadow margin was opaque --
measured under sway as `surface 1636x911` against `window 1596x871`, forty
translucent pixels per axis, all declared solid -- which presented as the window
dragging a stale halo around with it. `6e5e5a6` fixed the same mechanism for the
lowered canvas on a different compositor, where a falsely-opaque region left the
subsurface uncomposited and the window was "a flat sheet of Adwaita grey" while
the engine presented at sixty frames a second.

`refresh_opaque_region` (`crates/cordial-window/src/host_window.rs:970-1013`) is
the one place Cordial tells the compositor which toplevel pixels are solid. In
the ordinary state it is exactly two calls: `create_rectangle` over the window's
bounds, then `subtract_rectangle` of the canvas cutout. **Nothing anywhere in
this tree computes, reads or references a corner radius** -- the only
`border-radius` in the file is 8px on `.cordial-text-fallback`, an unrelated
chrome bubble for text entry. So libadwaita clips the toplevel to a rounded
rect, those corner pixels genuinely carry alpha < 1, and Cordial declares them
opaque anyway. A compositor that trusts the hint stops repainting what is behind
them, and what stays there is whatever was on screen before Cordial mapped --
which is why it is the terminal, and why it fades as damage tracking catches up.

The rectangle is now correctly *sized* and its corners are still lying.

**The awkward part of the fix, and why it is not a one-liner.**
`gtk::cairo::Region` is `cairo_region_t`, a union of axis-aligned integer
rectangles. There is no way to subtract an arc from it, so a corner-aware
version can only approximate the curve with a staircase of small rectangles, or
inset the whole declared region by the radius and accept a slightly smaller
opaque area than is true. The second is duller and safer: an under-declared
opaque region costs a little compositing work and can never produce a stale
pixel, which is the direction this bug wants erring in.

The radius itself is the theme's, not Cordial's, so it has to be read rather
than hardcoded -- and it is zero when the window is maximised or tiled, which is
worth handling because that is how a lot of people run this.

**Not attempted here**, deliberately: the change is easy to get subtly wrong,
and the only instrument that can see it is a photograph of the window.
`cordial_screenshot` reads the engine's own swapchain and therefore cannot see
the GTK surface or anything behind the window at all -- it would show a perfect
frame while the corners were still wrong.

**Sober has nothing on this**, searched per AGENTS.md: five titles match
corner/transparency terms and the only one with matching content, #1460
"transparent/glitched window", is a broken D-Bus session under a custom window
manager. That is expected -- Sober does not put the engine in a subsurface
inside a libadwaita toplevel, so this whole class of bug is Cordial's own
(ADR-011).

**One thing ruled out on the way.** The first guess here was that
`.cordial-engine-host drawingarea { background-color: transparent; }` was making
the window see-through. It is not: the toplevel is deliberately kept opaque and
only becomes transparent under the `.cordial-canvas-below` class, while the
engine is lowered behind a dialog. The comment above that CSS says so and is
correct. Changing it would have been a fix to something that was not broken.

## Frame pacing, measured properly, 2026-08-26

A user reported *"can't play fps games and low fps randomly"*. **On the app
shell, with input flowing, there is no such thing** -- and the way that number
was got is the point.

`tools/frame-pacing-check.py` drives the pointer for the whole measurement and
then reads the percentiles out of `frame_pacing.rs`'s ring, which holds the last
1024 inter-present intervals. Two runs, same session, same build:

    input at 59/s   p50 4.7ms   p95  15.7ms   p99   16.7ms   max   19.4ms
    idle (control)  p50 4.4ms   p95 999.9ms   p99 1001.0ms   max 1004.6ms

Nothing above 20ms in 1024 consecutive frames with input flowing. The idle run's
tail is the throttle -- 1.0 a second, exactly, which is what this file's own
warning about present counts has said since 2026-08-02 -- and note that **the
medians are identical**. An average would have shown almost no difference
between a healthy client and a client presenting one frame a second, which is
why `cordial_fps` dividing presents by wall time cannot answer this question and
the percentiles can.

**Every `p99` near 1000ms recorded during the startup-freeze surveys is that
throttle**, not a stall. Those surveys drove no input by design.

What this does not cover is the report itself, which is about being in a game.
The app shell is not a game, and reproducing "can't play fps games" means
joining one.

## 1a. The Wayland backend was blank — two independent bugs, both fixed

`CORDIAL_WAYLAND=1` produced a window present in the dock and alt-tab, titled
correctly, completely blank on screen, for the entire time this project has
had a Wayland backend. Two unrelated bugs, both real, both now fixed in
`crates/cordial-runtime/src/android/vulkan.rs` and
`crates/cordial-runtime/src/android/wayland.rs`. Neither was found by reading
FLog — see the note in §2a above about why FLog is not useful for this
question — both were found by instrumenting the actual Vulkan/Wayland calls
and comparing X11 (works) against Wayland (did not) with real numbers.

**Bug 1: `vkGetPhysicalDeviceSurfaceCapabilitiesKHR`'s `currentExtent` was
never patched for Wayland, and the engine cannot handle the value Wayland
sends.** `VK_KHR_wayland_surface` reports `currentExtent` as
`(0xFFFFFFFF, 0xFFFFFFFF)` — the spec's own "the client picks the size, not
the platform" sentinel, because unlike an X11 window or a real Android
`ANativeWindow`, a Wayland surface has no size of its own until a buffer is
attached. Confirmed directly: `vkGetPhysicalDeviceSurfaceCapabilitiesKHR ->
0, ... currentExtent=4294967295x4294967295` on Wayland,
`currentExtent=1280x720` on X11, for the identical call. The engine's own
FLog explains what it does with that: `Vulkan: skipping framebuffer creation,
invalid currentExtent -1x-1`, repeated every frame, forever — its surface
code was written against Android's always-a-real-size `VkSurfaceKHR` and has
no path for "you choose". Confirmed with a second, independent counter:
`vkCreateSwapchainKHR` and `vkAcquireNextImageKHR` were called **zero** times
on Wayland for a whole run that reached `APP_READY (Landing)`, against one
`vkCreateSwapchainKHR` and 653 `vkAcquireNextImageKHR` calls on X11 in the
same window — the engine never even attempted to create a swapchain.

The `Invalid currentExtent -1x-1` line is a trap worth naming explicitly: it
also fires continuously on X11, which renders correctly, from an unrelated,
harmless periodic check elsewhere in the engine. Trusting that line alone
without comparing the two backends' actual `vkCreateSwapchainKHR`/
`vkQueuePresentKHR` call counts would have (and briefly did) point at the
wrong conclusion.

Fix: `vk_get_physical_device_surface_capabilities_khr` in `vulkan.rs`
intercepts the call on the Wayland backend only and, when `currentExtent` is
the undefined sentinel, replaces it with the Wayland window's own current
size — the same "report what an Android surface would report" substitution
this file already makes for the surface identity itself
(`vkCreateAndroidSurfaceKHR -> vkCreateWaylandSurfaceKHR`).

**Bug 2: a second `wl_proxy_add_listener` call on `xdg_surface` silently
failed, leaving a dangling stack pointer registered, which segfaulted the
moment the fixed Vulkan path tried to resize.** Once bug 1 was fixed and the
engine started really presenting, the process reliably segfaulted a few
frames later — `wl_closure_invoke` (inside `libwayland-client`) jumping to
address `0xe0` via `libffi`'s `ffi_call`, i.e. calling through a garbage
function pointer. `open()` in `wayland.rs` used to register a temporary,
stack-local `XdgSurfaceListener` for the *first* `xdg_surface.configure`
(before `WaylandWindow` exists for a steady-state listener to reach via
`current()`), then called `wl_proxy_add_listener` a second time to swap in
the real, `'static` listener once construction finished. Logging that second
call's return value directly showed `-1` — `wl_proxy_add_listener` refuses a
second registration on a proxy that already has one and changes nothing —
so the dangling stack listener (a local in `open()`, which had long since
returned and had its stack frame reused many times over) stayed registered
for the whole session. The *first* subsequent `xdg_surface.configure` — which
never arrived before bug 1 was fixed, because nothing had ever made the
window worth reconfiguring — read whatever unrelated bytes now occupied that
stack slot as a function pointer and jumped to them.

Fix: one `XdgSurfaceListener`, registered once, for the proxy's whole
lifetime. It writes the initial serial into a small static
(`INITIAL_XDG_SURFACE_SERIAL`) when `current()` is still `None`, instead of a
second listener swap. See `xdg_surface_configure`'s own comment in
`wayland.rs` for the full trace that found this.

**While debugging bug 2, two more listener structs were found undersized the
same way** — `PointerListener` was missing `frame`/`axis_source`/
`axis_stop`/`axis_discrete`/`axis_value120`/`axis_relative_direction`
(`wl_pointer` v5/v5/v5/v5/v8/v9) and `KeyboardListener` was missing
`repeat_info` (`wl_keyboard` v4). Both fixed with no-op handlers for the same
reason `XDG_TOPLEVEL_EVENTS` needed `configure_bounds`/`wm_capabilities`
added: `wl_pointer_interface`/`wl_keyboard_interface` are `dlsym`'d from the
host's real `libwayland-client.so`, so their `event_count` is whatever the
host's library version actually declares, not whatever this file happens to
have a listener field for, and a wire event past the end of a too-short
listener array is exactly this crash. Neither has actually been observed to
fire in a captured run yet — they are defensive, following the same
protocol-version-vs-listener-size reasoning that explained bug 2, not each
individually confirmed the way bug 2 was.

**Verified, not inferred:** `vkQueuePresentKHR` went from 0 to 663 calls on
Wayland (668 on X11, same window, same run length), `vkCreateSwapchainKHR`
now succeeds, and the process completes a full run and reaches
`APP_READY (Landing)` repeatedly with no crash — checked across several
consecutive launches, not once. **Not yet verified with a screenshot.** The
desktop session locked partway through this work (screen-idle timeout, not
caused by anything here) and did not unlock again before this session ended.
Everything above is measured through the engine's and Mesa's own return
values and call counts, which is real evidence that frames are being
produced and handed to the compositor — it is not the same claim as "a
screenshot shows Roblox on screen", and the two should not be conflated. Take
that screenshot (`docs/NEXT.md`'s own note on GNOME's `org.gnome.Shell.
Screenshot`/portal screenshot mechanisms working where X11 tools cannot
capture a native Wayland surface still applies) before treating this as
fully closed rather than "presentation demonstrably works; pixels on screen
not yet independently confirmed".

**Do not re-run:** blaming `Invalid currentExtent -1x-1` in FLog by itself —
see above, it is not diagnostic on its own. Do not re-add the "swap listener
after `WINDOW` exists" pattern for `xdg_surface` — see bug 2.

### 1a (cont.) The window is a libadwaita window now, and the engine sits inside it

Landed 2026-08-02. The engine's `wl_surface` was its own `xdg_toplevel`, which
is why there was no titlebar: the canvas *was* the window. It is now a
`wl_subsurface` of a GTK4/libadwaita toplevel built by
`cordial_shell::host_window` — the same definition the shell binary uses — and
positioned over that window's content area.

**Verified by running:** three consecutive 25-second launches reach
`APP_READY (Landing)` with 547, 548 and 550 `vkQueuePresentKHR` calls, no crash;
a screenshot shows the libadwaita header bar above Roblox's landing page, which
the same session's pre-change binary does not have. `WAYLAND_DEBUG=1` shows
`wl_subcompositor.get_subsurface`, `wl_subsurface.set_desync`,
`set_position(25, 71)` and `xdg_toplevel.set_app_id("Cordial")` on the wire —
the app_id had previously only ever been checked by a unit test against the
desktop entry, never observed.

**Resize was verified, and not by dragging.** A temporary local patch (not
committed) called `gtk_window_set_default_size` from a timer at 10s and 16s into
a run, 1280x721 -> 700x460 -> 1500x900. Both took effect with the engine live:
screenshots show Roblox's landing page re-laid out at each size under the header
bar, the run reached `Landing` and presented 553 frames, and nothing crashed.
That exercises the same path a compositor-driven resize takes — content
allocation changes, `sync_canvas_geometry` moves and resizes the subsurface,
`surface_resized` reaches the engine, and the engine rebuilds the swapchain
itself — with a
different trigger. **Not Mesa**, as this sentence said until 2026-08-25: nothing
in Cordial creates or destroys a swapchain. The engine polls
`vkGetPhysicalDeviceSurfaceCapabilitiesKHR`, Cordial substitutes the extent
`apply_resize` has just published for Mesa's `0xFFFFFFFF` sentinel, and the
engine calls `vkCreateSwapchainKHR` on its own. The distinction matters because
"the swapchain was recreated" reads like something done *to* the engine, and a
whole afternoon went on looking for the object Cordial had pulled out from under
it. There is no such object. Dragging the window edge by hand is still untested,
because there is no Wayland-safe way to do it from automation.

**Experiment 1 below is answered — no, it does not — and it did not need a
human after all.** `CORDIAL_SCRIPT` clicks and types now, through Cordial's own
input path and nowhere near a compositor; §1's 2026-08-03 correction has the
measurement and the command. What is left here needs a click only in the sense
that somebody has to be watching a Wayland session while it happens.

```bash
# 1. ANSWERED, 2026-08-03: no. See §1. Kept for the shape of the command.
#    Add CORDIAL_SCRIPT=…click:…,…type:… and it runs itself.
CORDIAL_KEYBOARD_REPORT=1 CORDIAL_TRACE_TEXT=1 CORDIAL_WAYLAND=1 \
  ./target/release/cordial-run --lib-dir <lib> --apk <apk> \
  --host-libc --game-activity --run 120

# 2. Does the zwp_text_input_v3 "has no event 8" freeze still happen, and on
#    which object? Click into a field; WAYLAND_DEBUG prints every event with
#    its object id, so the id that receives opcode 8 can be matched against
#    what created it earlier in the same log.
WAYLAND_DEBUG=1 CORDIAL_WAYLAND=1 ./target/release/cordial-run ... 2>&1 \
  | tee ~/.cache/ti.log; grep -n "text_input\|no event" ~/.cache/ti.log
```

**Experiment 2 is answered, and the answer did not need a click** — see
§1c below. Event 8 is `preedit_hint`, added in `zwp_text_input_v3` **version
2**, which this file's own `bind` had always asked for while the hand-written
table beside it described version 1. The table is fixed. The experiment is
still worth running once as confirmation, because nobody has yet seen mutter
send opcode 6, 7 or 8 to Cordial — but it is no longer the only way to
diagnose it.

**Three things worth knowing before touching this code.**

`wl_subsurface.set_desync` is mandatory — a subsurface starts synchronised and
its commits then wait for the parent's, and GTK only commits when it draws, so
an idle window would show one engine frame per accidental repaint.

GTK will not open a Wayland display if `GDK_BACKEND` names something else, even
after `gdk_set_allowed_backends("wayland")`; the two are separate filters and
their intersection was empty. It fails silently — `gtk_init_check` returns false
and prints nothing. This session's GNOME desktop exports `GDK_BACKEND=x11`, so
this is not a hypothetical.

Cordial's `wl_pointer` is now a second pointer object on the same seat as GDK's,
so it sees enters and clicks aimed at the header bar. `POINTER_ON_CANVAS` filters
them; without it the engine reacts to a click on the close button and the cursor
vanishes over the titlebar.

**`wl_keyboard` focus is unchanged in effect and stricter in code.** The fix that
stopped Cordial seeing keystrokes typed into other windows — `KEYBOARD_FOCUSED`,
set on `enter` and cleared on `leave`, checked before any key is processed —
still gates every key. `keyboard_enter` now additionally requires the entered
surface to be *this window's* toplevel rather than any surface of the client,
which only narrows what counts as focus. The behaviour was not re-tested against
a real keystroke, because that needs a human; the code path is a strict subset of
the one that was tested.

**Now that Wayland presents frames, [ADR-011](../adr/ADR-011-wayland-and-libadwaita.md)'s
removal trigger is close but not met.** The ADR is explicit that `window.rs`
and the X11 backend are deleted "when the Wayland backend can reach sign-in",
not when it renders — and sign-in is still blocked on §2 below, unrelated to
anything in this section. X11 stays in the tree, and stays load-bearing as
the control, until that condition is actually met.

## 1b. The canvas lags the window for a frame after a resize

Reported and reproduced visually: for a split second during a resize the GTK
window is already the new size while the engine's canvas is still the old one,
leaving a black band where nothing has been drawn.

The cause is `wl_subsurface.set_desync` at `wayland.rs:895`, and it is not a
mistake — a subsurface starts *synchronised*, and desync is what lets the engine
present at its own rate instead of waiting for GTK to commit. The cost is that a
resize stops being atomic: GTK resizes the toplevel and commits immediately,
while the canvas keeps its old buffer until the engine happens to render again.

The fix is not to abandon desync. It is to be **synchronised only while
resizing** — `set_sync` on the `xdg_toplevel` configure, `set_desync` once the
engine has presented at the new size — so a resize commits atomically and normal
rendering stays independent. `INFERRED`: this is the standard remedy for a
toolkit window hosting an independently-driven surface and has not been tried
here.

Two things not to reach for. Delaying `ack_configure` until the engine has a
matching buffer makes GTK stall on the engine's frame rate. `wp_viewporter`
scaling the stale buffer hides the seam by showing a stretched old frame, which
is a different wrong picture rather than none.

## 1c. A Wayland protocol error killed a signed-in session. Reproduced logged out, and the timer turns out to be Mesa's

Reported once, on a real signed-in session, minutes after reaching the home
page:

```text
[roblox] datamodel notification: LUA_HOME_PAGE_LOADED
[roblox] datamodel notification: HOME_PAGE_INTERACTIVE
[cookies] periodic: saved 4 domain(s), 5032 bytes
Gdk-Message: 14:10:43.968: Error 71 (Protocol error) dispatching to Wayland display.
```

**Correction: it does happen logged out, and the unmuting worked.** The
paragraph that used to stand here said reproducing it needed a signed-in
account. It does not. One run in eight, logged out, 22-second runs on this
compositor, immediately after `app ready: Landing`:

```text
[roblox] datamodel notification: APP_READY Landing
[roblox] app ready: Landing
[stub] ZSTD_trace_compress_begin
[wayland] wp_commit_timer_v1#105: error 1: Commit already has timestamp

Gdk-Message: 16:04:10.242: Error 71 (Protocol error) dispatching to Wayland display.
```

So the object and the reason are now on the record: `wp_commit_timer_v1`
error 1, which is `commit_timer_v1.error.timestamp_exists` — a second
`set_timestamp` on a surface that already had one before its next commit.

Five earlier logged-out runs (two at 120s and 180s before any change, three at
180s after) reached `APP_READY (Landing)` with no protocol error, which is
consistent with roughly one in eight rather than with "does not happen".

### The timer is Mesa's, on Cordial's own canvas. It is not GTK's, and `queue_commit` is not a commit

**Correction, and this paragraph replaces the one it grew out of.** What used to
stand here read the error as "Cordial commits the *parent* toplevel itself
(`host.queue_commit`), and GTK also drives that same surface through its frame
clock. Two clients of one surface." It also called `wp_commit_timing_v1` "GTK's
frame-timing protocol, on a surface GTK owns". **Every clause of that is wrong.**
`WAYLAND_DEBUG=1` on a run that reproduced the error says so by object id — one
run in thirteen, 20-second runs, logged out. The log is the whole answer.

The surfaces, from that log:

```text
-> wl_compositor#4.create_surface(new id wl_surface#47)      GTK's toplevel
-> wl_compositor#108.create_surface(new id wl_surface#76)    the engine's canvas
-> wl_subcompositor#104.get_subsurface(new id wl_subsurface#75, wl_surface#76, wl_surface#47)
```

and the object the compositor killed the connection over:

```text
{mesa vk display queue} -> wp_commit_timing_manager_v1#63.get_timer(new id wp_commit_timer_v1#105, wl_surface#76)
{mesa vk display queue} -> wp_commit_timer_v1#105.set_timestamp(0, 197598, 391623000)
wl_display#1.error(wp_commit_timer_v1#105, 1, "Commit already has timestamp")
```

The timer belongs to **Mesa's Vulkan WSI**, and it is attached to
**`wl_surface#76` — the engine's own canvas subsurface**, not to GTK's toplevel.
GDK creates no `wp_commit_timer_v1` anywhere in the log; every `set_timestamp`
on #105 is Mesa's, one per present.

`HostWindow::queue_commit` is `gtk_widget_queue_draw`. It does not emit
`wl_surface.commit` and never did — it asks GTK to repaint, and GTK's own commit
is what latches `set_position`. Cordial sends no request whatever on GTK's
surface. Counted over a 45-second run: `wl_subsurface.set_position` fired **0**
times and `queue_commit` **0** times after startup, because `sync_canvas_geometry`
acts only when the content rectangle moves and on an untouched window it never
does.

What the wire does show is Mesa issuing, for every present of #76:

```text
-> wl_surface#76.attach(wl_buffer#122, 0, 0)
-> wl_surface#76.damage(0, 0, 2147483647, 2147483647)
-> wp_commit_timer_v1#105.set_timestamp(0, 197598, 391623000)
-> wp_fifo_v1#106.set_barrier()
-> wp_fifo_v1#106.wait_barrier()
-> wl_surface#76.commit()
-> wp_fifo_v1#106.wait_barrier()
-> wl_surface#76.commit()
```

two commits per present, driven from two of Mesa's event queues at once —
`{mesa vk display queue}` and `{mesa vk surface 76 swapchain 1 queue}` interleave
throughout the trace. Immediately before the error a present was issued **1 ms**
after the previous one against an otherwise steady 20 ms cadence, and
`wl_buffer#122` was re-attached before its `release` had been dispatched. Two
threads inside one swapchain's present path is what that looks like, and a second
`set_timestamp` before the intervening commit is what the compositor refused.

**Not established: whether Cordial provokes it.** The one thing Cordial does that
an ordinary Vulkan client does not is hand Mesa a `wl_display` that GDK also owns
— and there are *two* Vulkan swapchains on that connection, because GTK renders
through Mesa's WSI too and took commit timers on `wl_surface#47` earlier in the
same log. Nothing was measured either way.

**A rate to plan against, so nobody reads a clean run as a fix.** Sixteen
25-second baseline runs gave one occurrence; thirteen 20-second `WAYLAND_DEBUG`
runs gave one. In the reproducing log the error fired ~3.6 s into a presenting
burst, so the exposure that counts is **frames presented, not seconds elapsed** —
on the order of one in ten thousand presents. A 240-second run with continuous
input (~6,000 presents) came back clean, and that is **not** evidence of
anything.

**Do not re-run:** the "two committers on one surface" theory, or a control with
`queue_commit` suppressed. Both are answered above, by object id.

### Why that line was the whole of the evidence, and why it will not be again

Errno 71 is `EPROTO`, and **only** a compositor-sent `wl_display.error`
produces it. Measured, by asking mutter to bind a global it never advertised:

```text
wl_registry#2: error 0: global wl_compositor (999999) is unavailable
roundtrip=-1 wl_display_get_error=71 (Protocol error) errno=71 (Protocol error)
```

So the compositor did name the object and the reason. **GDK then threw it
away.** GTK4 calls `wl_log_set_handler_client` with a handler that logs at
`G_LOG_LEVEL_DEBUG`, and debug is dropped unless `G_MESSAGES_DEBUG` names the
domain — so libwayland's one useful line is discarded about 50ms before GDK
prints its errno and calls `_exit(1)`. Confirmed by planting the same
deliberate bad `bind` inside `open()` and launching the real client: the entire
output was one `Gdk-Message` line, byte-for-byte the shape of the report above.
With `G_MESSAGES_DEBUG=all`, the same run also printed

```text
(Cordial:96812): Gdk-DEBUG: wl_registry#107: error 0: global wl_compositor (999999) is unavailable
```

`cordial_shell::host_window::unmute_waylands_own_errors` now installs a
`Gdk`-domain handler that re-emits those lines as `[wayland] ...` regardless of
`G_MESSAGES_DEBUG`, filtered so the ~122 portal-settings debug lines GDK also
emits per launch stay out of the way. Verified with the deliberate error, three
consecutive launches, against the same three launches of the pre-change binary
that printed nothing.

**So the next occurrence is self-diagnosing.** Whoever hits it again should
paste the `[wayland] <interface>#<id>: error <code>: <reason>` line — that
single line names the offending object and the compositor's own words for what
was wrong with it, which is the whole answer.

### What was found instead, and it is a real bug: the text-input table described the wrong protocol version

Chasing the above through `WAYLAND_DEBUG=1` turned up a different, definite
defect, and **corrects what §1a's module doc said about it.**

`wayland.rs` binds `zwp_text_input_manager_v3` at version 2 — measured on the
wire, `wl_registry#107.bind(26, "zwp_text_input_manager_v3", 2, ...)`, because
GNOME 50's mutter advertises 2. A `zwp_text_input_v3` created by a v2 manager
**is** a v2 object; the version a client passes to `wl_proxy_marshal_flags`
does not change what the compositor believes it may send. And version 2 adds
three events to version 1's six: `action` (6), `language` (7) and
`preedit_hint` (8).

The hand-written table in `wayland.rs` declared six. **Event 8 is
`preedit_hint`** — checked against `wayland-scanner`'s own generated table for
the shipped XML, which matches the corrected table name-for-name and
signature-for-signature. The old comment's explanation, that "event 8 exists in
`zwp_text_input_v2`", named a different protocol and was wrong.

**This is not the EPROTO above, and conflating them would send the next person
the wrong way.** An opcode past the end of a client's own table is refused
*inside libwayland*, not by the compositor; it leaves `errno` at whatever it
happened to be. Reproduced standalone against this compositor by binding
`wl_seat` at version 8 behind deliberately short and complete tables, five
times each in one session:

```text
SHORT  bound wl_seat v8, table declares 1 event(s): roundtrip=-1  wl_display_get_error=11 (Resource temporarily unavailable)
FULL   bound wl_seat v8, table declares 2 event(s): roundtrip= 4  wl_display_get_error=0 (none)

5/5 SHORT runs killed the display; 5/5 FULL runs were clean.
```

11, not 71 — and the whole display dies, every client on the connection
included, which is the freeze §1a recorded rather than a crash.

The fix is the complete v2 table, three no-op listener slots, and `bind` taking
its version from `TEXT_INPUT_MANAGER_INTERFACE.version` so the request and the
table cannot drift apart again. Two unit tests pin it.

**Still unverified:** that mutter ever actually sends opcode 6, 7 or 8 to
Cordial. Those need an input method composing into a focused field, which needs
a click. What *is* established is that the object is live all session — the
trace shows `zwp_text_input_v3#71.enter(wl_surface#47)` arriving as soon as the
toplevel takes keyboard focus, with no `enable` sent and no field clicked — so
there is no window in a session where a v2 event would be harmless.

### Ruled out as the cause of the EPROTO, so nobody re-runs them

- **Short listener arrays on `wl_pointer`/`wl_keyboard`/`wl_registry`.** Dumped
  the host `libwayland-client.so`'s own tables directly: `wl_pointer` declares
  11 events, `wl_keyboard` 6, `wl_registry` 2, and the structs in `wayland.rs`
  have exactly 11, 6 and 2 fields. §1a's defensive padding was correct.
- **§1a's padding being load-bearing.** It is not, on this compositor:
  `wl_seat` is bound at version 1, so mutter never sends `frame` or the axis
  events at all — zero `wl_pointer#70.frame` in a full 120s run. Keep the
  slots; do not cite them as tested.
- **Anything reachable without signing in.** Five runs, no error.

### One thing fixed on the way, of the same family and never observed to fire

`open()` registered the `wl_registry` listener with a pointer to a
`Globals` **local**, and the registry proxy is never destroyed. Any global
appearing later in the session — a monitor hotplug, a seat — would run
`registry_global` against `open()`'s long-dead stack frame. That is §1a bug 2
with a write instead of a call. Now `Box::leak`ed. Not observed to fire; fixed
because it is one of the two shapes this file has already been bitten by.

## 1d. The frame rate. `vkQueuePresentKHR` over a fixed window measures the engine's idle throttle, not the frame rate

**This corrects the metric the rest of this file uses**, including §1a's own
"547, 548 and 550 over three consecutive 25-second runs" and the 1286-1625 over
120-180 s recorded elsewhere. Those numbers are real and they are not frame
rates. Sampled per second instead of totalled, the curve is:

```text
[instr] t=  4.0s presents/s=  59.5
[instr] t= 13.1s presents/s=  60.0
[instr] t= 16.3s presents/s=   1.0
[instr] t= 31.5s presents/s=   1.0     ... and 1.0 for the rest of the run
```

About 60 per second for roughly the first thirteen seconds, and then **exactly
1.0 per second**, for as long as the run lasts. Every historical total is that
curve integrated: 60x13 + 1x12 is 792, 50x11 + 1x14 is 564, and the 526-658
spread across sixteen 25-second baseline runs is the burst ending a second or
two earlier or later.

**The cause is that nothing is happening.** Deliver pointer motion through
Cordial's own input path — `input::deliver_touch` plus `input::pass_mouse_move`,
which "Debugging facts that cost real time" below already permits because no
compositor is involved — and the rate holds at 50-60 per second for a whole
240-second run with no collapse at all. Turn the motion off mid-run and it drops
to 1.0 within two seconds; turn it back on and it is at 50 within one. Both
directions, twice, in one run.

**The control that matters: it is not the Wayland backend.** The identical
binary on X11, no input, same session, shows the same 60-then-1.0 collapse at the
same point in the run — three times on each backend. So this is the engine's own
idle behaviour on the app shell, not `wayland.rs`, not the subsurface, and not
anything about commits.

**Ruled out:** that the engine thinks it lost the window.
`onWindowFocusChangedNative(true)` re-sent 25 s into a run, after the collapse,
returns `Ok(Some(()))` and changes nothing — still 1.0 per second. Do not spend
another session on the focus native; `native/game_activity.cpp` already sends it
once at surface handoff and that call is doing its job.

**Only `nativePassMouseMove` holds it off.** Tried one at a time with
`CORDIAL_SCRIPT` on the landing page, signed out: a held key (`key-on`), the
same key resent every tick (`keyrepeat-on`) and AGDK touch events (`touch-on`)
all collapse at about 15 s, as with no input. A zero-delta `pass_mouse_move` at
a fixed position every tick (`ping-on`) holds 60.0/s, and the rate falls within
about a second of stopping. This is why `input::idle_keepalive` sends a hover
while a key is held.

**What this does and does not say about 45 fps against Sober's 70.** Measured
here, with continuous input:

| | presents/s |
|---|---|
| windowed, 1280x721 | 49-60 |
| fullscreen, 3440x1394 | 49.4 mean over 26 samples |
| idle, any size | 1.0 |

**The rate is the refresh rate of the output the window is on**, and quadrupling
the pixel count does not move it: this desk has a 1920x1200@60.002 panel and a
3440x1440@49.998 monitor, and the numbers above are those two refresh rates. So
the engine is not GPU-bound here at all — it is hard vsync-locked, because Mesa
is using `wp_fifo_v1` on this surface, visible on the wire as
`set_barrier`/`wait_barrier` around every commit.

A reported 70 is *above* both of these refresh rates, so whatever Sober is doing
is not FIFO-throttled. That is a swapchain present-mode difference; it lives in
`vulkan.rs`, which this work did not touch. **Nothing here reproduces or explains
a 45.** With input the engine sits exactly on refresh at both sizes tried. The
owner's 45 is presumably inside an experience, where there is real scene load and
the answer may be entirely different; that was never measured.

**How to measure it next time.** Per-second deltas of
`android::glcount::QUEUE_PRESENT`, with input being delivered, and say which
resolution. A total over a fixed window with an idle app shell answers a
different question than the one being asked.

**Unexplained and left alone:** `ALooper_pollOnce` is called about **9.5 million
times per second**, constantly, on both backends. Cordial's own pump loop
accounts for 20-60 of those per second, counted separately in the same runs, so
the rest is an engine thread spinning. It costs a core and it was not
investigated.

## 1d(ii). The present mode was the ceiling. Asking for MAILBOX takes the landing page from ~36 to a flat 60

§1d ended by saying the difference against Sober "is a swapchain present-mode
difference; it lives in `vulkan.rs`, which this work did not touch". It does, and
this is that work.

**Cordial never requested a present mode at all.** Nothing in the tree mentioned
one, so `VkSwapchainCreateInfoKHR::presentMode` was whatever the engine put
there, and the engine puts `VK_PRESENT_MODE_FIFO_KHR` — the only mode the
specification guarantees exists, and a vsync lock.
`vulkan.rs` now interposes `vkCreateSwapchainKHR` and substitutes
`VK_PRESENT_MODE_MAILBOX_KHR` when the driver advertises it, falling back to
whatever the engine asked for when it does not.

**Measured, with pointer motion delivered in-process at 100 Hz for the whole of
every run**, `--run 120`, windowed at 1280x721 on Wayland, engine at the logged-out
landing page, GameMode registered in all four runs. Build
`v0.2.0-3-g1e1318a-dirty`. Outputs on this desk: eDP-1 1920x1200 at **59.88 Hz**
and HDMI-1 3440x1440 at **49.96 Hz** (`xrandr`). Per-10-second present rate, the
last 60 s of each run once it had settled:

```text
                          per-10s samples from t=30s on            120s total
run 1  off  (FIFO)    41.1 37.4 37.5 37.5 37.5 37.5 35.3 35.0 35.0 36.1   4678
run 3  off  (FIFO)    49.9 49.8 49.7 49.8 49.6 49.9 49.9 49.8 49.8 49.9   5886
run 2  auto (MAILBOX) 60.0 60.0 60.0 60.0 60.0 60.0 60.0 60.0 60.0 60.0   7091
run 4  auto (MAILBOX) 60.0 60.0 60.0 60.1 60.0 60.0 60.0 60.0 60.0 60.0   7091
```

The two MAILBOX runs returned the same 120-second total to the present: 7091.

The control is the same binary in the same session with the substitution turned
off, which is the only thing that makes this a result rather than a number. Both
conditions were run twice, alternating, and GameMode was registered in all four.

**FIFO is variable, MAILBOX is not.** The two controls disagree with each other —
one settled on the 49.96 Hz refresh, the other on 35-37.5, and nothing was
deliberately changed between them. Both are at or below refresh, which is what
FIFO enforces. Every MAILBOX sample in two runs is 60.0 or 60.1. So the honest
statement is a range against a constant: **FIFO 35-50, MAILBOX a flat 60**, and
the floor moved further than the ceiling did.

**This rules out "the engine simply cannot go faster."** The same engine, same
1280x721, same session, goes from 35 to 60.0 on nothing but the present mode. The
FIFO figure was never the engine running out of work.

**One correction to §1d above.** It says the windowed rate "is the refresh rate of
the output the window is on" and gives 49-60 for 1280x721. Run 3 reproduces that
exactly; run 1 does not, sitting at 35-37.5 for six consecutive samples, below
both of this desk's refresh rates. So the claim holds sometimes and is not the
whole story. What produces 37.5 on a 49.96 Hz output was not chased, and the fix
does not depend on the answer.

**The 60.0 is almost certainly the engine's own cap and not a new ceiling.** It
is 600 presents per 10 s, repeated, to the sample. Do not read it as "MAILBOX
gives 60"; read it as "MAILBOX stops the display holding the engine below what it
was already willing to do". A machine whose engine target is higher, or an
experience with real scene load, will not necessarily see this shape.

**The driver here advertises MAILBOX and FIFO and *not* IMMEDIATE**, printed by
the substitution itself. That is the argument for asking rather than assuming:
a client that had been written to force IMMEDIATE would have had to fall back on
this very common Intel/Mesa configuration.

`CORDIAL_PRESENT_MODE=off` is the documented control and stays supported.
`auto` (the default) prefers MAILBOX only — not IMMEDIATE, which also uncaps the
rate but tears.

### Reproducing this

The 100 Hz pointer motion came from a probe thread calling
`input::pass_mouse_move` directly, added to `load.rs` for the measurement and
**removed again before this landed** — `grep -rn perf_probe` finds nothing. It is
half a screen of code to put back and nothing here depends on it being in the
tree. Without it, keep a real pointer moving over the canvas for the whole run,
which drives the same path:

```bash
XDG_DATA_HOME=~/.cache/cordial-perf CORDIAL_COUNT_GL=1 \
  CORDIAL_PRESENT_MODE=off  just client --run 120     # control
XDG_DATA_HOME=~/.cache/cordial-perf CORDIAL_COUNT_GL=1 \
  CORDIAL_PRESENT_MODE=auto just client --run 120     # MAILBOX
```

`vkQueuePresentKHR` in the report at the end, divided by 120, is the rate — but
**only if the pointer was moving the whole time**. Stop moving it and you are
measuring the idle throttle again, which is the trap §1d exists to describe.

## 1d(iii). GameMode is requested, and MangoHUD is a setting that knows when it is absent

Two smaller pieces landed with the present mode.

**Feral GameMode**, in `load.rs`. A D-Bus request rather than a wrapper: nothing
is linked and `gamemoderun` is not involved. `RegisterGame(i pid)` on
`com.feralinteractive.GameMode` before the engine loads,
`UnregisterGame` before `_exit`. On by default, which is what Sober does;
`CORDIAL_GAMEMODE=0` is the off switch and the control. All three paths were run
on this machine and printed:

```text
[gamemode] registered pid 605422: performance governor, raised priority, ...
[gamemode] off (CORDIAL_GAMEMODE=0)
[gamemode] not available, continuing without it: no session bus
```

The third is the one that matters, and it was produced by pointing
`DBUS_SESSION_BUS_ADDRESS` at a path that does not exist. **A missing gamemoded
must never fail a launch** — most machines have none — and the run that produced
that line went on to build its symbol table and load the engine exactly as the
other two did.

**MangoHUD**, in `launch.rs` and the Settings window. `MANGOHUD=1` on the client
process is the whole mechanism, because MangoHUD is a Vulkan implicit layer. The
work is not the switch, it is `launch::mangohud_layer`: **MangoHUD is not
installed on this machine**, and `MANGOHUD=1` with no layer present is not an
error — the client starts, no overlay appears, and nothing says why. So the
layer is looked for across the Vulkan loader's own implicit-layer search path
plus the Flatpak extension mount point, and when it is absent the Settings row
is insensitive and names the packages to install instead of being a switch that
appears to work. That defect has shipped on this page twice; this is the check
that stops a third.

## 1d(iv). What was considered from Lutris's list and rejected

The request behind §1d(ii) and §1d(iii) was to look at what Lutris does. Most of
it does not apply here, and recording that is half the value of this file:

- **DXVK, VKD3D, esync, fsync, every `WINE*` variable** — there is no Wine and no
  Direct3D anywhere in this project. Not applicable, not a judgement call.
- **`DRI_PRIME`, `__NV_PRIME_RENDER_OFFLOAD`, ICD selection** — hybrid-graphics
  selection is a real feature for a two-GPU laptop. This machine has one GPU, an
  Intel UHD (Raptor Lake-P), so **it cannot be tested here and must not ship
  untested**. Worth a later task on hardware that has two.
- **`mesa_glthread`** — GL only. The engine renders through Vulkan on this path
  (the GLES counters read zero in every run above while `vkQueuePresentKHR` read
  thousands), so it would do nothing. Rejected.
- **Shader cache location and size** — genuinely plausible and *not done here*.
  The engine already writes `shadercachevk.bin` into the profile, so the cache
  exists and is per-profile; what is unmeasured is whether it is being evicted or
  is too small, and a cache setting added without that measurement would be a
  knob nobody could tell was working. Left as a real candidate with a real first
  step: instrument whether the file is being rewritten between launches.

## 1e. Fullscreen moves the canvas through two wrong (position, size) pairings

Driven in-process with `gtk_window_fullscreen` from a scripted timer — allowed,
and not input injection — twice per direction in one 240-second run. What Cordial
actually sends, logged at the call:

```text
script: fullscreen
  set_position(0, 46) size=1280x721      <- fullscreen position, windowed size
  surface_resized -> 3440x1394
script: windowed
  set_position(12, 58) size=3440x1394    <- an intermediate inset, fullscreen size
  surface_resized -> 1280x721
  set_position(25, 71) size=1280x721     <- settled, about three seconds later
```

`sync_canvas_geometry` reads one `content_rect()` and applies its position and
its size together, so these are not Cordial tearing them apart — GTK reports the
rectangle in that order as the transition settles, and each intermediate is
faithfully forwarded. Exactly **one** `surface_resized` per transition, so there
is no swapchain-rebuild storm; the cost is that the canvas is visibly out of
register with the window for the seconds in between.

**Corrected 2026-12-27: not one resize but dozens.** The header bar slid in and
out, the canvas gets the bar's room, and each step of the slide resized the
engine: 1582 resizes in 60 changes on headless Mutter 51.2 at 180 Hz, and 60
now that the bar moves in one step (`reveal_at_once` in `host_window.rs`).

**Which size the intermediate `set_position(12, 58)` carries is a race.** Across
four leave-fullscreen transitions in two runs it was `3440x1394` twice and
`1280x721` twice — GTK had applied the position half of the transition and the
size half in either order by the time the pump sampled it. That is the same
non-atomicity §1b is about, arriving through the allocation rather than through
the buffer, and §1b's `set_sync`-while-resizing remedy is still the untried
candidate for both.

**Why it looks permanent.** At 1.0 present per second (§1d) the wrong frame stays
on screen until the engine draws again, and the engine draws again when the user
moves the mouse — which is exactly what dragging the window edge does. With input
flowing the same transition corrects itself in about three seconds and the rate
never leaves 50/s.

**Not reproduced: a state that stays broken.** The report is of a canvas that
stays wrong until the window is dragged. What is reproducible from a timer is a
transient. `gtk_window_fullscreen` may not exercise the same path as a
compositor-driven fullscreen, and the owner's case may involve a different size
or monitor. Anyone with a keyboard should check it by hand before this is called
closed.

### 1e (cont.) The swapchain *is* rebuilt at the fullscreen size. Measured 2026-08-03

The standing lead was that the extent never changes: on Wayland the swapchain
size does not come from the compositor at all —
`vk_get_physical_device_surface_capabilities_khr` substitutes
`wayland::current().geometry()` when Mesa reports the documented `0xFFFFFFFF`
"you choose" — and that geometry is written only by `apply_resize`, which
early-returns when the size is unchanged. If `apply_resize` never fired with the
fullscreen size, every swapchain after the transition would be the old size,
which is exactly the reported symptom.

**It fires, every time.** Eight transitions across two 150-second runs, build
`0.3.0-21-gf70ee23-dirty`, `--profile agent-text`, no `WAYLAND_DEBUG`:

```text
[instr] t= 40.0s script: fullscreen
[instr] set_position(0, 46) size=1920x1154
[instr] surface_resized -> 1920x1154
[android] vulkan: reporting surface extent 1920x1154 to the engine
[android] vulkan: vkCreateSwapchainKHR extent 1920x1154 (old swapchain recreated)
```

and the mirror image on the way back, `1280x721` in all four places. The
per-second geometry line moves in the same tick — `rect=Some((0, 46, 1920,
1154)) placed=(0, 46)` — so the content rectangle, the position, the engine's
`surface_resized`, the extent Cordial reports to Vulkan and the extent the
swapchain is built at are five numbers that all agree, in both directions,
twice per run, in two runs.

**It is not the idle throttle either.** One of the two runs fullscreens with
input off: presents are at exactly 1.0/s going in, the transition itself draws a
burst (4.9/s in that second), and the sequence above is identical. The engine
does redraw at the new size without a mouse; it simply redraws once a second.

**Nothing swallows `VK_ERROR_OUT_OF_DATE_KHR` or `VK_SUBOPTIMAL_KHR`, and the
driver never sent one.** `vk_queue_present_khr` forwards the return value
untouched and now also reports any non-success code, at the first of each and
then at each power of ten. Across both runs and every transition: not one line.
So "the engine ignored a suboptimal swapchain" and "Cordial ate the error" are
both off the table — there was no error to ignore or eat.

**Superseded for RADV, 2026-10-01 (PR #72).** That reading was taken on Intel
and was right of it: no suboptimal code was ever seen to *present*. On RADV the
status arrives at *acquire*, which this section never instrumented, and the
engine answers it with a `PRESENT_SRC_KHR` barrier on `VK_NULL_HANDLE` that the
driver crashes on (#39). The PR's control, one variable, was returning
`VK_SUCCESS` for the same acquire. `vkAcquireNextImageKHR` is therefore now
interposed, only for that one code; see `vk_acquire_next_image_khr` in
`vulkan.rs`. Not reproduced on Intel, which does not return the status.

**So the three named suspects are all disproved and the bug is not reproducible
from `gtk_window_fullscreen`.** What is left is the difference between that call
and however the reporter fullscreens — and the one candidate with a mechanism is
the 0x0 configure: `content_rect()` returns `None` for a zero allocation and
`sync_canvas_geometry` used to return silently on it, which would leave the
canvas at its old size in a new-sized slot and correct itself the moment a
workspace switch forced a fresh allocation. That case now prints
`wayland: no content rectangle to place the canvas by`, once per run of them,
and the size it comes back with. **If the symptom is real, that line is the
first thing to look for in the log**, and if it is absent the geometry path is
not where the bug is.

**Reproducing all of the above:**

```bash
CORDIAL_INSTR=1 CORDIAL_SCRIPT=20:motion-on,35:motion-off,40:fullscreen,\
60:motion-on,75:motion-off,80:windowed,100:fullscreen,130:windowed \
  just client --run 150
```

**New, and a real bug: the X11 backend segfaults on a fullscreen transition.**
`backend_set_fullscreen` was Wayland-only, so nobody had ever driven one there;
it now sends `_NET_WM_STATE_FULLSCREEN` on X11 too, purely so that a fullscreen
transition can be *photographed* (see below). Two runs out of two, the client
dies within a second of the transition, immediately after
`vkCreateSwapchainKHR extent 1920x1163 (old swapchain recreated)`. The kernel
names an engine thread and the same faulting offset both times:

```text
Main[538171]: segfault at 44 ip 0x7fbb4e9af4c1 ... +0x13a4c1 (a ~10 MB mapping, not libroblox)
Main[546315]: segfault at 44 ip 0x7fc8cc90c4c1 ... +0x13a4c1
```

Deterministic, and inside a library about the size of a Mesa driver rather than
inside the 115 MB engine. **`INFERRED`:** that this is the resize rather than
fullscreen as such — nothing has ever resized an X11 Cordial window from
automation either, so "X11 cannot survive a swapchain rebuild at a new size" and
"X11 cannot survive fullscreen" are not yet distinguishable. Wayland does the
same transition eight times without complaint.

**Why X11 was dragged into this at all: you cannot photograph a Wayland surface
on this desktop.** `org.gnome.Shell.Screenshot.Screenshot` and
`ScreenshotWindow` both answer `AccessDenied`, `grim` is wlroots-only, and
`import` cannot see a native Wayland surface — so on Wayland every claim in this
section is a claim about numbers, not about pixels, and it is stated that way
deliberately. `import -window` does work against the X11 backend, which is why
this session's text-entry screenshots (§1) are all X11.

**Tried and it did not help: `onSurfaceRedrawNeededNative` on a geometry
change.** `window.rs` drives that native from the final X11 `Expose` and this
backend drove it from nowhere at all, so the argument was that an idle engine has
nothing telling it the canvas moved. Two otherwise identical 240-second runs,
minutes apart in one session, over the idle fullscreen cycle: **~75 presents
without the call and ~74 with it**, and the per-second shape is the same either
way. The engine already repaints on `surface_resized` by itself. The call was
removed again rather than left in looking like a fix; `sync_canvas_geometry`
carries a comment saying so, so that the next person reaches for something else.

**How both of the above were driven, since it needs no human.** `CORDIAL_INSTR=1`
plus `CORDIAL_SCRIPT=20:motion-on,70:fullscreen,100:windowed,130:motion-off,
160:fullscreen,190:windowed,220:motion-on` runs the whole timeline from
`looper::pump` in one launch — `gtk_window_fullscreen` for the transitions and
Cordial's own `input::deliver_touch`/`pass_mouse_move` for the pointer, so no
compositor is involved and nothing can reach the developer's session. One launch
covers both fullscreen directions twice, with and without input, and prints
presents, looper polls, pump iterations and the content rectangle every second.
Use it instead of a handful of short runs; every launch is a window on somebody's
desktop.

**Three readings from a `WAYLAND_DEBUG=1` run that are wrong, retracted here
before they mislead anyone.** That run showed (a) the pump thread emitting no
tick for 12.6 s after leaving fullscreen, (b) presents at 0-3/s for a further
twelve seconds with input still flowing, and (c) fullscreen running at 20-25/s.
All three looked like findings. All three are artefacts of the tracer: the same
script without `WAYLAND_DEBUG`, minutes later in the same session, has **no tick
gap over two seconds anywhere in the run**, holds 50/s straight through both
transitions, and averages 49.4/s in fullscreen. `WAYLAND_DEBUG` writes a line per
request on a connection three parties share. **Do not measure timing under it** —
use it for object identity and request order, which is what it is good for and
what settled §1c.

## 2a. `CORDIAL_COUNT_GL=1`: not broken, just answering "is GLES running?" — and the
answer to that is always no

**Correction to what this section used to say.** It reported zero for
`eglCreateWindowSurface`, `eglSwapBuffers` and `glClear` on *both* backends and
concluded the instrument was broken. It is not. `vkQueuePresentKHR` on the
*same* counter reads real numbers on both backends now (668 on X11, 663 on
Wayland, for comparable runs) — checked directly with `CORDIAL_ANDROID_TRACE=1
CORDIAL_COUNT_GL=1`. The EGL counters read zero because **the engine renders
through Vulkan on both backends in this build, not GLES**, confirmed the same
way: `CORDIAL_ANDROID_TRACE=1` alone shows `vkCreateInstance`/
`vkCreateAndroidSurfaceKHR -> vkCreate{Xlib,Wayland}SurfaceKHR` on every launch,
X11 or Wayland, with no `eglCreateWindowSurface` ever appearing in the same
trace. A GLES counter reading zero is not a broken instrument here, it is a
correct answer to a question ("is the GLES path active") whose answer is no on
this hardware/driver combination. The earlier entry conflated "this counter
reads zero" with "this counter is unreliable" without checking which renderer
was actually live — exactly the control this file's own "Measuring anything"
section asks for, skipped.

The specific "suspected, not confirmed" theory this section used to carry —
that `android::mod::overrides()` appending `glcount::overrides()` *after* the
backend's own list lets the counting wrapper silently replace `window.rs`/
`wayland.rs`'s `eglCreateWindowSurface` — is **confirmed false**, by reading
`glcount::overrides()` directly rather than running anything: it registers
`eglMakeCurrent`, `glClear`, `glDrawElements`, `glDrawArrays`,
`glCompileShader`, `glTexImage2D` and `eglSwapBuffers` (or `swap_buffers_timed`
under `CORDIAL_SWAP_TIMES=1`) — no `eglCreateWindowSurface` entry at all, so
there is no key for it to collide with in the `BTreeMap` `symtab::build`
collects overrides into. It cannot be replacing something it never names.

**Still true and still the right instinct:** do not use `CORDIAL_COUNT_GL=1`'s
*EGL* counters to decide whether a backend renders, because on a Vulkan build
they will read zero regardless. `vkQueuePresentKHR` under the same flag is
reliable and is what actually answered "does Wayland ever present a frame" —
see §1a above. The engine's own FLog is close to useless for this specific
question: `SurfaceController`/`RenderJob` log at startup and then go silent for
the rest of the session on both backends, identically, so there is no
per-frame signal to read there either. What works is the Vulkan call counter,
or looking at the window.

## The launch size is clamped to the smallest monitor

Measured with a 3440x1440 monitor beside a 1920x1200 one, asking for
5000x1300: with `smallest_monitor`'s clamp the window is 1824x1058, without it
3440x1301, and the build before the clamp's commit gave 5000x1300 (each clamp
reading taken twice). The default 1280x720 is unaffected. A second, tighter
clamp after mapping was tried and dropped, since the build-time bound already
fits every monitor.

## The GLES fallback's 1 fps was Mesa's vblank wait on Xwayland

The engine calls `eglSwapInterval(1)`. Timing the real `eglSwapBuffers` call, every
swap blocked for 0.97 to 1.00 s, with or without input focus. `vblank_mode=0`
made swaps return in under a millisecond, which puts the block in Mesa's
DRI3/Present vblank wait. `INFERRED`: the X server was rootless Xwayland under
Mutter, which owns no CRTC and cannot answer `GetMSC`, so `loader_dri3` paced
swaps on a synthetic 1 Hz interval. Vulkan's WSI does not take that path and the
same host presented at about 27 fps. `egl_swap_interval` in `android/window.rs`
forces the interval to 0.

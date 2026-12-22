# NEXT.md archive: How to work on this, as first written

Moved verbatim from `docs/NEXT.md` (only relative links changed). A record of what was
measured and ruled out at the time, not a statement of what is true now.
Section numbers such as §0 or §1d may point at another of these files;
[NEXT.md](../NEXT.md#the-record) says which.

## The original introduction


**You can sign in, and this paragraph said you could not for about a week after
it stopped being true.** It is corrected here on 2026-08-26 rather than quietly
edited, because "the sentence outlived the fix" is a failure this file warns
about further down and had itself committed at the top.

Cordial signs in — the Quick Sign-in code flow and typed credentials both,
the second verified by composited screenshot on 2026-08-25 — reaches the Home
page as a signed-in user, plays, takes mouse and keyboard, opens the
in-experience web view with its JS bridge round-tripping, and puts sound out
through PipeWire or PulseAudio. Wayland is the backend; X11 is supported again
under [ADR-024](../adr/ADR-024-x11-is-supported-again.md) and, since 2026-10-16,
has an editor of its own ([ADR-062](../adr/ADR-062-the-x11-editor-is-an-override-redirect-window.md)),
so typing there is drawn.

What is actually blocking is further down and is much narrower than "sign-in":
a startup freeze on roughly a third of launches, and the canvas going black
when a TextBox focuses inside an experience.

This file is the handover. It says what is blocking, how to work on it, and —
the part worth reading even if you are in a hurry — **what has already been
ruled out**.

## The one rule

**Grep the capture before disassembling anything.**

`docs/traces/waydroid-roblox-startup.log.gz` is a logcat capture of this exact
APK running on real Android. When a question comes up about what the engine
expects, that is a lookup rather than an investigation.

Over one long session, **nine consecutive conclusions drawn from reading the
stripped binary were wrong**, and every conclusion drawn from running something
held up. That record is why this rule is first.

## Read the engine's own log, always, before theorising

Roblox narrates itself to:

```
<files>/appData/logs/<version>_<timestamp>_Player_*.log
```

By default `~/.local/share/cordial/instances/default/data/files/appData/logs/`.
It names subsystems, stages, file paths and exceptions in Roblox's own words. It
is the best diagnostic in the project and it answers most questions. Two comments
in this repository once claimed FLog was unrouted; both were wrong, and nobody
had looked in `appData/`.

---

# What is blocking

## Debugging facts that cost real time

- **Reach for `tools/cordial-mcp.py` first.** `just dev --play` starts a client
  and `just mcp` attaches; it screenshots out of the swapchain (unaffected by
  occlusion, and the only thing on this host that can photograph a Wayland
  window -- five other routes were tried and every one was refused), drives
  Cordial's own input, and attaches lldb with the process CPU quoted beside the
  stacks. `cordial_info` twice is the wedged-or-throttled test. Written up in
  [ADR-019](../adr/ADR-019-development-control-surface.md).
- **lldb is installed through Homebrew, not `dnf` or a container.** This host is
  immutable ostree, so `dnf` needs `rpm-ostree` and a reboot; a containerised
  debugger installs cleanly and then cannot attach at all, because rootless
  podman puts the tracer in a user namespace that is not an ancestor of the
  tracee's and no combination of `--privileged`, `--pid=host` and `SYS_PTRACE`
  repairs that. `yama/ptrace_scope` is already 0 here, so that is not it either.
  `brew install llvm` needs neither root nor a reboot.
- **lldb breakpoints inside `libroblox.so` do not work and fail silently.**
  Cordial `mmap`s it outside the system linker, so lldb never lists the image and
  every breakpoint stays unresolved with hit count 0. Use `memory write` of
  `0xCC`, then rewind `$pc` and restore the byte on trap. Crash-stop backtraces
  and breakpoints in Cordial's own code work normally.
- **Read syscall arguments from `/proc/<pid>/task/<tid>/syscall`** while lldb has
  the process stopped, not from registers. Number plus all six arguments, no
  guesswork about the libc wrapper's register shuffling. That is how the futex
  was identified without disassembling anything.
- **There are three threads named `Main`.** Use `thread backtrace all`.
- **`CORDIAL_TRACE_PATHS=1` is safe** and logs every path-taking libc call with a
  thread id. **`CORDIAL_TRACE=1` is not** — it wraps variadic functions with
  fixed-arity declarations and aborts the engine.
- **`CORDIAL_SKIP_AGDK=1` skips the flag and app-bridge calls entirely.** Several
  historical results were measured on a path that never ran the code under test.
- With ASLR disabled `libroblox` loads at `0x7fffefec0000`.
- lldb is at `/home/linuxbrew/.linuxbrew/bin/lldb`. No gdb, no strace.
- **Never inject input with `XTestFake*`** — it takes over the real cursor on the
  machine you are using.
- **The `XSendEvent` advice that used to sit here is dead.** It said to target the
  window by `WM_CLASS` `cordial`. Since [ADR-011](../adr/ADR-011-wayland-and-libadwaita.md)
  there is no X11 window to target, and an agent following it lost most of a
  session discovering that — Sober is native Wayland too, and forcing
  `XDG_SESSION_TYPE=x11` only makes SDL fail outright because the X11 socket is
  not forwarded into the flatpak on a Wayland session. **Wayland has no
  window-targeted input injection at all**, by design: `wlr-virtual-keyboard` and
  the `RemoteDesktop` portal both inject at the compositor and land on whatever
  has focus, which is the category the rule above forbids.
  - **For Cordial's own window, do not synthesise at the protocol level.** Cordial
    *is* the Wayland client, so call the path directly — `input::pass_key_event`
    and `input::pass_text` are `pub`, and `wayland/keyboard.rs`'s `dispatch_key` exercises
    the keysym translation above them. No compositor is involved and nothing can
    reach the developer's session.
    - **There is now a seam for exactly this and it needs no code:**
      `CORDIAL_INSTR=1 CORDIAL_SCRIPT=32:click:640x308,34:type:abc` clicks and
      types on a timeline, through `input::script_click`/`script_type`, which
      call the same natives with the same arguments as a real click and a real
      keystroke. It answered the text-drawing question in §1 that four earlier
      investigations recorded as unanswerable. Coordinates are separated by `x`,
      because a comma already separates timeline entries.
    - **Beware what else has focus.** A run under X11 owns the keyboard focus of
      the developer's session while its window is up, so anything they type
      lands in the field under test. One run here picked up a stray `5` that was
      not in the script and it is visible in the screenshot — read the
      `CORDIAL_TRACE_TEXT` log, not only the pixels.
  - **For another application, nest a compositor.** Run it under a headless
    `cage`/`weston` on its own `WAYLAND_DISPLAY`; a virtual-keyboard client bound
    to *that* compositor is global only within a compositor containing one
    window. Neither is installed on this machine as of 2026-08-02. `INFERRED` —
    the nesting approach is standard practice but has not been tried here.

## Measuring anything

- Use a **control**. The flag mechanism was only established by showing a log
  line vanishes with the flag set and is present without it, in the same session.
- **Repeat.** One bug here reproduced on roughly one launch in three and its rate
  moved with machine load, so before/after samples taken under different load are
  meaningless.
- Label anything you could not test **`INFERRED`**.
- **Know what your instrument costs.** `WAYLAND_DEBUG=1` produced three separate
  timing "findings" in one session that all evaporated when the same script was
  run without it (§1e). It is excellent for object identity and request order and
  worthless for anything with a clock in it.
- **A total is not a rate.** `vkQueuePresentKHR` counted over a fixed window on
  the landing page measures the engine's idle throttle far more than its frame
  rate — §1d has the curve. Sample per second, and say whether input was being
  delivered.
- **Prefer one long run to many short ones.** A launch puts a window on the
  owner's desktop. `CORDIAL_SCRIPT` (§1e) exists so that one `--run 240` can
  carry a whole matrix of conditions with its own controls inside it.

## A limit on the capture, stated honestly

Cordial runs natively on the host; the capture came from Waydroid. It is
trustworthy for **call order, names and contract** — which is what it was taken
for — and **not** for timing or render behaviour. Roblox under Waydroid burns CPU
with little GPU utilisation. Do not read its rendering path as a model of a
healthy one.

## On observing other binaries, including Sober

**Decompilation reconstructs expression.** You end up reading a reconstruction of
someone's source and writing code from it, which is where derivative-work risk
lives. That is why decompiled material is off limits (§16.1,
[ADR-001](../adr/ADR-001-in-process-hooking.md)).

**A debugger on a running process yields behaviour** — which libraries load, which
natives are called, in what order, with what arguments. Facts and interfaces, not
expression.

So the line is not the tool, it is **what you take away**:

- Fine: call sequence, load order, argument shapes, resolved symbols, timing,
  syscalls.
- Not fine: stepping into its routines to read how it implements something and
  transcribing that logic. At that point the debugger is a slower decompiler.

**One rule, applied to any binary including Roblox: observe freely, do not
transcribe.** Sober was built by observing Roblox and nobody treats it as tainted
for it.

### What an attempt to trace Sober's text path established, and where it stopped

Attempted 2026-08-02. **No call sequence was captured** — the blocker was input
delivery, not the debugger. Recorded so nobody repeats the dead ends.

- **Sober loads `libroblox.so` the same "outside the system linker" way Cordial
  does.** No mapping in any process of its tree is named `libroblox`; the image
  lives in an unnamed `memfd`, and it is mapped **thirteen times** at different
  bases within one process, each an identically sized `r-xp`/`rw-p` pair. Why
  thirteen is not established and was not pursued — that is engine internals.
- **`LD_PRELOAD` interposition cannot work on these natives, in Sober or here.**
  Cordial's own `crates/cordial-linker-sys/src/lib.rs` resolves them through
  `cordial_linker_dlsym` — its *own* linker, off the ELF symbol table — and calls
  a raw pointer. The system dynamic linker is never asked to resolve
  `Java_com_roblox_engine_jni_NativeGLInterface_*`, so a shim shadowing that name
  is never consulted. The `memfd`/no-named-mapping result says Sober's loader
  does the equivalent. This is a dead end, not an untested idea.
- **The six text-path natives are exported and their offsets are one command
  away**, so the `0xCC` technique needs no preparation beyond a load base:
  ```bash
  readelf --dyn-syms -W lib/x86_64/libroblox.so | grep NativeGLInterface_
  ```
  Verified against the APK Sober had already downloaded. Offsets are not written
  down here on purpose: they change every build, and a stale table would be read
  as fact.
- **Sober's own binaries are stripped bare.** `nm -D` and `readelf --dyn-syms` on
  `/app/bin/sober` and `libloader.so` return zero dynamic symbols, no symtab, and
  `strings` finds no `showKeyboard`, `setSoftKeyboardActive`, `restartInput` or
  `gametextinput`. So the host→engine direction has no entry point reachable by
  name. The legitimate route is breakpointing `RegisterNatives`/`GetMethodID` and
  reading the `name`/`fnPtr` arguments off the call — recognising an unnamed
  function by its shape instead would be the forbidden move.
- **The remaining blocker was a keystroke**, and per the input rule above that
  meant either a human typing while breakpoints are already planted, or a nested
  headless compositor. `ptrace_scope` is 0, so attaching works; that step was
  simply never reached. For *Cordial* that blocker is gone (`CORDIAL_SCRIPT`'s
  `click:`/`type:`), but Sober is somebody else's window and the seam does not
  reach it, so this paragraph still stands for Sober.
- **A cheaper question first, and it needs no debugger.** Sober's engine writes
  the same `appData/logs/*_Player_*.log` Cordial's does, and the engine narrates
  `handleTextBoxFocused_AndroidLayer_` there at `FLog::NativeInput`. Focus a box
  in Sober, type, and grep. If Sober's engine hands the box to the same Android
  layer and still shows the text, §1's diagnosis is wrong; if it never reaches
  that line, the difference is upstream of drawing entirely. The one Sober log on
  this machine has zero `TextBox` hits, so nobody has checked.

---

# Solved, for reference

Kept because the *shape* recurs — most of these were ABI or contract mismatches
that presented as something else entirely.

| Symptom | Actual cause |
|---|---|
| Startup hung in a futex, then died | Asset folder passed as the unpack root. The engine wants `<root>/content` and resolves siblings against the parent, so `canonical` threw and `SingleSurfaceApp` aborted before instantiating its controllers |
| Every hostname failed to resolve | `struct addrinfo` has `ai_canonname`/`ai_addr` transposed between bionic and glibc, and the `AI_*` constants differ — bionic's `AI_DEFAULT` sets a bit glibc rejects with `EAI_BADFLAGS` |
| Every HTTPS request failed | Engine builds `./exe/cacert.pem` from a root it was never given; it now has its own run directory with the APK's CA bundle linked in |
| SIGSEGV on `HttpClient`, one launch in three | `realpath(path, NULL)` allocates with the host allocator; Roblox statically links mimalloc and freed a pointer its arena table never registered |
| `eglCreateWindowSurface` returned `EGL_BAD_ALLOC` | The engine was handed Cordial's `ANativeWindow*`; host EGL on X11 wants an XID |
| Vulkan refused to initialise | Roblox needs `VK_KHR_android_surface`, which desktop Mesa never exposes. Translated to `VK_KHR_xlib_surface` behind one interposed `vkGetInstanceProcAddr` |
| Engine reported "Android API 15" and refused Vulkan | `DeviceParams.osVersion` is read as an API *level*. Neither the system property nor `android_get_device_api_level()` fed it |
| Paths resolved against the working directory | `NativeSettingsInterface`'s directory setters were never called |
| GLES ran at about 1 fps while Vulkan was fine | Every `eglSwapBuffers` blocked ~1.00 s inside Mesa. The engine asks for vsync and Xwayland owns no CRTC, so DRI3's vblank query fell back to a one-second wait. The interval Mesa receives is now forced to 0; 20 → 652 swaps in 20 s |
| Interface looked like a low-end phone | Surface hardcoded to 720p and `dpiScale` to 1.0 — Roblox lays out in dp and picks asset resolutions from exactly those |

## Branches

`archive/gameactivity-per-callback` holds per-callback GameActivity dispatch that
was never merged. **Read it, do not merge it** — it is built on the disproved
ALooper theory and restructures the App Bridge onto a worker thread to fix a hang
whose real cause was the asset path. Merging it produced code that did not
compile against current main. One good idea in it: sharing one GameActivity
`thiz` and one Surface across calls, the way Android does.

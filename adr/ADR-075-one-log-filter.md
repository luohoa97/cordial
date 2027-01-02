---
title: "ADR-075: One log filter, `CORDIAL_LOG`, through `tracing`"
---
**Status:** proposed, 2026-12-21.
**Related:** [ADR-045](/adr/ADR-045-one-report-screen-outside-settings) (the session file this writes into), [ADR-019](/adr/ADR-019-development-control-surface)

## Decision

Cordial logs through the `tracing` crate, with one subscriber (`cordial_log::init`,
a crate of its own so that `cordial-session` does not link GTK for it) installed
at the top of `cordial-shell`, `cordial-run`, `cordial-session` and
`cordial-rosemary`, and one filter, `CORDIAL_LOG`, in `EnvFilter` syntax:

```bash
CORDIAL_LOG=input=trace                # every input trace, everything else as default
CORDIAL_LOG=engine=info                # the engine's DEBUG lines off
CORDIAL_LOG=warn,input::text=trace     # names a level, so replaces the default
```

Unset, it is `info,engine=debug`. A filter that only names targets is added to
that default; one that names a bare level replaces it, as `RUST_LOG` does. Plain
`EnvFilter` semantics would make `input=trace` turn every other line off,
warnings included, which was measured in the first migration run and is not
what anybody asking for more input detail means.

One engine listing is demoted: the flag-by-flag lines of
`nativeInitializeNativeFlags` are 139 a launch, so they are at trace
(`CORDIAL_LOG=engine=trace`), which the detailed log does not include either.
The provider registration and the flag count stay where the engine put them.

Every line has one shape, written to stderr:

```
2026-12-21T13:37:52.580-05:00  INFO audio: backend: pipewire
```

RFC 3339 local time with milliseconds and the offset, the level, the target,
the message. That is `tracing-subscriber`'s default layout with a local-time
clock, and the stamp is the one `native/liblog.cpp` and the launcher's session
file already write (ADR-045), so the three sort together and the launcher does
not stamp a line twice.

Targets are short subsystem names, not module paths, so a filter can be typed
from memory. Each replaces a variable that is gone:

| Target | Level | Replaces |
|---|---|---|
| `input::text` | trace | `CORDIAL_TRACE_TEXT` |
| `input::keys`, `input::mouse`, `input::wheel`, `input::touch`, `input::gamepad` | trace | `CORDIAL_TRACE_KEYS`, `_MOUSE`, `_WHEEL`, `_TOUCH`, `_GAMEPAD` |
| `linker::paths`, `linker::threads`, `linker::dlsym`, `linker::dlopen`, `linker::props` | trace | `CORDIAL_TRACE_PATHS`, `_THREADS`, `_DLSYM`, `_DLOPEN`, `_PROPS` |
| `audio` | trace | `CORDIAL_TRACE_AUDIO` |
| `assets`, `bridge`, `local_storage`, `identity`, `param_reads`, `clipboard`, `presence` | trace | `CORDIAL_TRACE_ASSETS`, `_BRIDGE`, `_LOCAL_STORAGE`, `_IDENTITY`, `_PARAM_READS`, `_CLIPBOARD`, `_PRESENCE` |
| `engine` | Android priority mapped: V trace, D debug, I info, W warn, E and F error | `CORDIAL_LOG_LEVEL` |

These targets replace no variable. Their lines were untargeted prints:

| Target | What it covers |
|---|---|
| `startup` | the bring-up calls into the engine, in order |
| `roblox` | what the engine tells the app: `app ready`, sign-in, a game loaded or left |
| `game`, `launch` | the server joined and left; starting, stopping and restarting a client |
| `flags` | client settings and FastFlag delivery |
| `linker`, `jni` | loading `libroblox.so`, symbol resolution, `JNI_OnLoad` |
| `graphics`, `vulkan`, `xr`, `media` | the backend chosen, Vulkan, the VR mirror, refused media APIs |
| `wayland`, `window`, `display`, `looper` | windowing, monitors and refresh rate, the main loop and any stall of it or of drawing |
| `input`, `fonts`, `accessibility` | input delivery, the text editor's faces, AT-SPI |
| `health` | the `[cordial] health:` line every 30 seconds |
| `hitch` | why a frame came 50 ms or more after the one before, at most ten a minute, and for one of about 450 ms or more a second line with what every thread was doing |
| `webview`, `deeplink`, `linking`, `permissions`, `cookies`, `secrets`, `battery`, `plugins`, `profile`, `disk`, `gamemode` | the subsystem each names |
| `settings`, `update`, `live`, `dialog` | the launcher's own: saving settings, installing Roblox, settings sent to a running game, what an error dialog said |
| `session` | `cordial-session`, the per-game wrapper |
| `ctl` | the launcher's control socket to a runtime (ADR-055) |
| `instr`, `stats`, `devctl` | what `CORDIAL_INSTR`, `CORDIAL_COUNT_GL` and the control socket print |
| `unanswered` | each Java member the engine asked for that Cordial does not have, and each made-up answer, once, when first hit |
| `report` | the same list with counts, at a clean exit |
| `cordial` | refusals to start, bad variables, the logger itself, and the machine the launcher runs on |

A step that succeeds is DEBUG and a step that fails is WARN or ERROR, so in a
default log a step that is not mentioned did not fail. `CORDIAL_LOG=debug`
brings the narration back. A changed switch is INFO, because a reader needs to
know the run was not a default one.

The filter can change while a program runs (`cordial_log::set_filter`): the
development socket's `logfilter`, which the MCP offers as `cordial_log_filter`,
and the report screen's "Record a detailed log", which gives the next client
`debug` with the libraries at INFO and lasts until the launcher closes. No
trace is part of it, because traces record input. So a DEBUG line gives the
size of anything the engine or a page hands over, not its content, unless the
possible values are known: until 2026-12-22 the engine's notifications to the
app and its screen-reader announcements were printed whole. `linker::*`, `param_reads`
and `audio` traces decide at startup what to install, so only `CORDIAL_LOG`
turns them on.

One thing is out of reach of every filter: the HTTP client's (`ureq`) lines at
trace. They hold whole requests, with the saved login, and whole addresses. A
filter that asks for them gets its DEBUG lines, which leave both out. It is a
second filter behind `CORDIAL_LOG`'s and not a directive in it, because a longer
target there would win.

The old names are removed, not aliased. A variable that is still set does
nothing, and `cordial-run` says so once at startup, naming the filter that
replaces it. The launcher does not repeat it: it hands its environment to the
client, and both saying it printed each warning twice.

A failed write to stderr is ignored, and a broken pipe swaps stderr for
`/dev/null`. `tracing-subscriber` would report the failure with `eprintln!`,
which panics on the same pipe: a client whose launcher had died aborted at its
next log line. ADR-031's hold on the launcher covers only a closed window.

C++ logs through the same subscriber: `native/cordial_log.h` declares
`cordial_log(level, target, message)` and `cordial_log_enabled(level, target)`,
defined in `cordial-runtime`. The engine's `__android_log_*` calls arrive as
target `engine` with the tag at the front of the message.

## What stays a separate switch

A verbosity filter must only ever make output louder or quieter. These change
what the client does, so they are not folded in, and `CORDIAL_LOG=trace` can
never turn one on:

- `CORDIAL_TRACE=1` installs the ABI-unsafe variadic wrappers and aborts the
  engine.
- `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS=1` prints typed text, which is as often a
  password as a search.
- `CORDIAL_DEEPLINK_PROBE`, `CORDIAL_COOKIE_PROBE`, `CORDIAL_FLOG_PROBE`,
  `CORDIAL_XR_FRAME_LOG=<file>` and the like run probes or write data files.

## Why

There was no logging layer. About 1,450 `println!`/`eprintln!`, 226
`fprintf(stderr`, no levels, and 21 `CORDIAL_TRACE_*` variables each read its
own way, some once and some on every call. Nobody could say "everything about
input" or "quieter" in one setting. Records that dependencies do emit were
dropped: `zbus` uses `tracing` and `ureq`/`rustls` use `log`, and nothing
installed a subscriber or a logger. They now arrive, `log` through
`tracing-subscriber`'s `tracing-log` bridge.

`tracing` over `log` with `env_logger` because `zbus` already speaks it, its
disabled-callsite check is a cached atomic load (the looper pumps millions of
times a second), and it was already in the lock file. `tracing-subscriber` and
its dependencies were already in the offline registry used for builds.

The clock is `localtime_r` rather than `tracing-subscriber`'s `LocalTime`,
which needs the `time` crate's local offset and refuses to report one in a
multi-threaded process unless built with a flag its authors call unsound.

## Not done here

These still print directly, stamped by the launcher's pump, with no level:

- `bin/cordial-run/`'s arm64 guest path, the runtime's `guest_*.rs` and `cordial-guest`.
- Last words: `stubs.rs`, the bionic assertion and mutex reports, `liblog`'s
  fatal assertion, `jni_shim`'s terminate handler, the crash report
  ([ADR-078](/adr/ADR-078-a-crash-describes-itself)) and panics. The subscriber formats
  into a thread-local, which panics if the thread is already tearing down, and
  a stub can be reached from exactly there.
- Output of commands that print and exit (`--help`, `--diagnostics`,
  `--doctor`, usage errors), and of the child of `cordial-session` or
  `cordial-rosemary`, which is relayed as it came. `cordial-session` marks a
  relayed line `[runtime]` or `[runtime:err]` unless the runtime's own logger
  wrote it.

`CORDIAL_JNI_QUIET`, `CORDIAL_STUB_QUIET`, `CORDIAL_ANDROID_TRACE`,
`CORDIAL_INSTR` and the guest's `CORDIAL_GUEST_*` switches are not folded in
yet. The first drops libjnivm's lines before the filter sees them;
`CORDIAL_ANDROID_TRACE` prints at INFO under `instr`.

---
title: "ADR-075: One log filter, `CORDIAL_LOG`, through `tracing`"
---
**Status:** proposed, 2026-12-21.
**Related:** [ADR-045](/adr/ADR-045-one-report-screen-outside-settings) (the session file this writes into), [ADR-019](/adr/ADR-019-development-control-surface)

## Decision

Cordial logs through the `tracing` crate, with one subscriber installed at the
top of `cordial-shell` and `cordial-run` (`cordial_shell::logging::init`) and
one filter, `CORDIAL_LOG`, in `EnvFilter` syntax:

```bash
CORDIAL_LOG=input=trace                # every input trace, everything else as default
CORDIAL_LOG=engine=info                # the engine's DEBUG lines off
CORDIAL_LOG=warn,input::text=trace     # names a level, so replaces the default
```

Unset, it is `info,engine=debug`. A filter that only names targets is added to
that default; one that names a bare level replaces it, as `RUST_LOG` does. Plain
`EnvFilter` semantics would make `input=trace` turn every other line off,
warnings included, which was measured in the first migration run and is not
what anybody asking for more input detail means. Every line has one shape, written to stderr:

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
| `flags` | client settings and FastFlag delivery |
| `linker`, `jni` | loading `libroblox.so`, symbol resolution, `JNI_OnLoad` |
| `vulkan`, `wayland`, `window`, `display`, `looper` | graphics, windowing, refresh rate, the main loop |
| `health` | the `[cordial] health:` line every 30 seconds |
| `webview`, `deeplink`, `cookies`, `battery`, `plugins`, `profile`, `disk` | the subsystem each names |
| `instr`, `stats` | what `CORDIAL_INSTR` and `CORDIAL_COUNT_GL` print |
| `cordial` | refusals to start, and the logger itself |

A step that succeeds is DEBUG and a step that fails is WARN or ERROR, so in a
default log a step that is not mentioned did not fail. `CORDIAL_LOG=debug`
brings the narration back. A changed switch is INFO, because a reader needs to
know the run was not a default one.

The old names are removed, not aliased. A variable that is still set does
nothing, and `cordial-run` says so once at startup, naming the filter that
replaces it. The launcher does not repeat it: it hands its environment to the
client, and both saying it printed each warning twice.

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

The remaining untargeted prints keep going straight to stdout and stderr,
stamped by the launcher's pump, with no level. Converting them is incremental,
file by file. `load.rs`, `webview.rs`, `looper.rs`, `vulkan.rs` and `wayland.rs`
in the runtime are done, except `load.rs`'s arm64 guest path and the output of
commands that print and exit. `CORDIAL_JNI_QUIET`, `CORDIAL_STUB_QUIET`, `CORDIAL_ANDROID_TRACE`,
`CORDIAL_INSTR` and the guest's `CORDIAL_GUEST_*` switches are not folded in
yet.

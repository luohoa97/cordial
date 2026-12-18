# cordial-session: what is built and what is not

Status of ADR-070 (PR 180) as of this branch. Read it before wiring the
launcher.

## Built, and run

- `cordial-plugin-host`: the plugin host, moved out of `cordial-runtime`. It
  reaches the process it is in only through `HostEnv`. Its 40 tests pass
  without the Android runtime.
- `cordial-runtime-link`: the launcher's end of `cordial.runtime/1`, moved out
  of `cordial-shell` so something without GTK can use it. `cordial-shell`
  re-exports it, so no caller changed. `peer_pid` uses `rustix` instead of a raw
  `getsockopt`, so the crate has no `unsafe`.
- `cordial-session`: starts plugins, makes the runtime's session directory,
  starts the runtime with `CORDIAL_SESSION_DIR`, links to it, maps its events
  to plugin core events, captures its stdout and stderr, publishes
  `client.shutdown` and writes `<profile>/session/last-exit.json`. One
  end-to-end test drives it against a real `cordial-runtime-core` server.

## Not compiled here

`cordial-runtime` (the thin `plugin_host.rs` adapter, `AndroidEnv`) and
`cordial-shell` (the re-export) need GTK and the AOSP toolchain, which the
author's environment lacked. CI is the first compile of those two edits.

## Also built (second step)

- The session serves `cordial.runtime/1` in the directory the launcher made and
  gives the runtime its own under `<profile>/session/`, so the launcher
  connects exactly as it would to a runtime. The runtime's events are
  republished; `lifecycle.stop` is passed on, and the runtime is killed five
  seconds later if it has not gone. SIGTERM, SIGINT and SIGHUP to the session
  are the same stop, so a launcher that ends the process it spawned does not
  orphan the game. A stop ends the session with exit code 0.
- `launch::spawn_rosemary` starts `cordial-session` around `cordial-rosemary`
  when the binary is next to the shell or on `PATH`, and starts the runtime
  directly, with a log line, when it is not. Only `spawn_rosemary` changed.
- Two session tests: events through the session to plugins, and a launcher
  `Link` that hears the runtime's `engine.version` through the session and
  stops the game.

## Not built

- **The shell's Rosemary Play path does not connect a `Link`** to the session
  (`window.rs` never calls `live::register` for it, and `live.rs` offers the
  Android runtime id). Hooking that up is Play-dispatch work. Until then the
  session's channel exists and nothing in the shell uses it, so the shell stops
  a game by signalling the session.
- **Detaching** the session so the launcher can quit without ending the game.
  It is still the launcher's child with piped output.
- **The profile lock** is still the launcher's.
- **Flags.** `flags.list`, `flags.get` and `flags.set` work over plugin and
  user layers only. Nothing applies a flag to the macOS client.
- **Asset overlays** are accepted and ignored, because `cordial-rosemary` offers
  no `assets.overlay.set`.

## Unverified: what Rosemary publishes

`cordial-rosemary` publishes no events at all today (`Rosemary` declares every
setting unsupported and nothing observes the client). So on Rosemary a plugin
receives `client.launch` and `client.shutdown` and nothing in between, and
`plugins/discord-presence` will have no presence to show. Closing that needs
`cordial-rosemary` to read the macOS client's log and publish `engine.version`,
`game.joined` and `game.presence`. **Whether the macOS client's log lines match
the Android client's, which `game_log.rs` and `bloxstrap_rpc.rs` parse, has not
been checked.** `INFERRED` until somebody reads a macOS log.

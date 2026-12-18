# cordial-session: what is built and what is not

Status of ADR-067 (PR 180) as of this branch. Read it before wiring the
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

## Not built

- **The launcher does not start a session yet.** `cordial-shell` still spawns
  the runtime directly. Wiring `spawn_session`, detaching it, and pointing the
  launcher at the session is the next step.
- **The launcher-to-session channel (ADR-067 decision 5).** The session is the
  runtime's one controller, so a launcher that also connected to the runtime
  would supersede it. The plan in the ADR, re-exporting `cordial.runtime/1`
  from the session's own socket, is not written.
- **Stopping a game from the launcher**, for the same reason. Killing the
  session does not stop the runtime.
- **The profile lock** is still the launcher's.
- **Flags.** `flags.list`, `flags.get` and `flags.set` work over plugin and
  user layers only. Nothing applies a flag to the macOS client, and nothing
  here claims it does.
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

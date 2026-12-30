---
title: "ADR-070: A per-game session wrapper owns the plugin host, and the launcher window is only a window"
---
**Status:** accepted, partially implemented, 2026-12-18. The ADR is numbered 070
because 067 and 069 were taken on main while this was on a branch. Written
after the maintainer's design discussion; it has not been reviewed by LimesKey,
who owns [ADR-055](/adr/ADR-055-the-launcher-and-the-runtime-are-two-programs).

**Built (in the Cordial (rosemary) release):** `cordial-session` hosts the
plugins, serves `cordial.runtime/1` to the launcher and gives the runtime its
own directory, republishes the runtime's events, passes `lifecycle.stop` on and
writes `last-exit.json`. `spawn_rosemary` starts the game through it.

**Detached (0.35.2):** for Cordial (rosemary) the shell starts the wrapper in
its own session, stdin null, with its output in `output.log` in the session
directory, which the shell follows. The pipe was what ended the game when the
launcher quit. Not run: nobody has quit the launcher mid-game and watched the
game stay up. A Flatpak launcher quitting may still take the sandbox's processes
with it (see "Whether a detached session survives" below), and a relaunched
launcher does not yet reattach to a game that is still running.

**A signalled launcher is not a closed one (2026-12-21, issue #270):** closing
the window, restarting or crashing the launcher still leaves the game running,
as decision 3 says. But `SIGTERM`, `SIGINT` and `SIGHUP` to the shell (logout,
`kill`, `systemctl stop`) now end the games it started: it sends each one
`SIGTERM`, which `cordial-run` and `cordial-session` both turn into their normal
stop, and quits. Until a relaunched launcher reattaches to a running session, a
game left behind by a launcher that was deliberately terminated holds the
profile lock with nothing able to stop it. A crash or `SIGKILL` cannot run this
and still leaves the game up. Measured for Android and, with the signal sent to
the shell, for Rosemary, whose processes were all gone in 5 to 7 seconds.
`cordial-rosemary` takes the same stop path on those signals, and the session
allows it 10 seconds, enough to end its client and sweep what that leaves.
A session with no link to its runtime sends it `SIGTERM` instead. The sweep only
ends processes running Rosemary: a browser opened from the game inherits
`ROSEMARY_PREFIX` too.

A client the shell starts directly (Android, and Rosemary without the session)
leads its own process group, and the signal goes to the group: with a launch
wrapper (ADR-071) the pid the shell holds is the wrapper's, and one that keeps
the game as its child took the `SIGTERM` itself while the game ran on for 20 to
30 seconds. With the group it stopped within 2 seconds in all three runs. The
session is still signalled alone, because it stops its runtime through the
protocol.

**Not built:** Android does not go through the session; the wrapper has not been
exercised live in the shell beyond its own tests.
**Amends:** [ADR-055](/adr/ADR-055-the-launcher-and-the-runtime-are-two-programs) decision 2 (*where* the plugin host moves) and its "launcher crash" paragraph. [ADR-031](/adr/ADR-031-the-launcher-outlives-its-window)'s remaining open item (the piped stdout) is closed by this design instead of by the log-file sketch it left.
**Related:** [ADR-003](/adr/ADR-003-plugin-isolation), [ADR-007](/adr/ADR-007-host-resources-are-brokered), [ADR-012](/adr/ADR-012-profiles-and-instances), [ADR-038](/adr/ADR-038-plugin-hot-swap), [ADR-050](/adr/ADR-050-other-runtimes-are-launched-not-built), [ADR-052](/adr/ADR-052-the-runtime-spec), `cordial-rosemary` (PR #177)

## Context

ADR-055 decided that the plugin host, the flag layer resolver, write grants and
the Discord socket move **into the launcher**, with one host per running game,
and justified it with ADR-031: the launcher holds itself alive while a client
runs, so the host lives as long as the game does.

That holds only while the launcher *process* does. Two facts, both already in
the tree's own ADRs:

- **Closing the launcher's window does not end the process** (ADR-031), but a
  launcher process that dies still takes its client with it, because the
  client's stdout is a pipe the launcher reads. ADR-031 records this as not
  fixed; ADR-055's transport update repeats it.
- ADR-055 says a launcher crash would now leave the game running *without its
  plugins*, and calls that the better way round. It is better than the game
  dying, but it is a game that silently stopped reporting presence and honouring
  hot-swapped grants, with nothing to say so.

The maintainer's point is the sharper form of both: if the plugin host lives in
the launcher, then quitting the launcher, restarting it for an update, or
having it crash is a plugin outage in a game that is still being played. A
launcher is a window the user opens and closes. A game's plugins should not
depend on it.

A second pressure is the number of runtimes. With Android, Rosemary
(`cordial-rosemary`) and a possible adapter for another project, "the launcher
owns what is common to all of them" is a growing list inside a GTK program that
also has to draw Settings and answer D-Bus.

## Decision

1. **A new per-game binary, `cordial-session`, sits between the launcher and the
   runtime.** The launcher window starts one for each Play. It is the
   launcher side of `cordial.runtime/1`: it connects to the runtime's `ctl.sock`
   exactly as ADR-055 has the launcher do, and supervises the runtime process
   beneath it (Android `cordial-run`, `cordial-rosemary`, or an adapter that
   speaks the protocol).
2. **The session owns what ADR-055 gave the launcher for the duration of a
   game:** the plugin host with ADR-038's reconciler, grants and the broker, the
   Discord presence socket, the flag layer resolver, write grants, the capture of
   the runtime's stdout and stderr, and the synthesis of exit and crash from the
   child's wait status. One session is one profile ([ADR-012](/adr/ADR-012-profiles-and-instances)'s lock is
   inherited by it), so "one host per runtime session" is now literal.
3. **The session is not a child the launcher must stay alive for.** It is
   started detached (its own session leader), and its stdout and stderr go to a
   file in the profile's session directory, not a pipe to the launcher. That
   closes ADR-031's open item directly: nothing the launcher holds open is on the
   game's path. The launcher quitting, restarting or crashing leaves the session,
   its runtime and its plugins running.
4. **The session lives exactly as long as the game.** It exits when its runtime
   exits, after writing an exit record (code or signal, and the tail of the
   captured log) into the session directory. Nothing outlives the game.
5. **The launcher becomes a client of the session.** It finds sessions the way
   it already finds runtimes (scanning `<profile>/runtime/*/`), connects, shows
   state and sends settings, and can stop the game. A launcher started while a
   game is running adopts the session; one started after the game ended reads
   the exit record for its crash page. The channel between launcher and session
   is a second, small protocol. **Its shape is not decided here**; it should be
   `cordial.runtime/1` re-exported with the session's own state (grants, plugin
   health) added as extension methods, so the launcher needs one codec, and that
   choice is the first thing the implementation should confirm.
6. **What stays with the runtime** is what ADR-055 decision 3 already says: the
   engine, its window, the files the engine writes, `client_settings`,
   `flag_reapply`, the log *tail* and the BloxstrapRPC parser, published as
   events. The session captures the process's own output; the runtime parses the
   engine's. They are different streams and this ADR does not merge them.
7. **Deep links stay with the launcher.** `roblox-player:` links reach the
   single-instance `GApplication` on the session bus, so the launcher is the
   only process that can receive one. It validates the link (`deep_link.rs`) and
   passes the accepted URL to the session at spawn. A link that arrives for a
   profile that already has a session is refused with the profile-busy message
   ADR-012 already specifies; nothing here adds a "join while running" verb
   (ADR-055 left `launch.join` out of version 1 and this does not reopen it).
8. **The window rule is unchanged.** Each runtime owns the engine's window
   ([ADR-011](/adr/ADR-011-wayland-and-libadwaita)); a subsurface cannot cross a
   process boundary, so the session has no window of its own.
9. **Third-party runtimes stay listed by the maintainer** ([ADR-052](/adr/ADR-052-the-runtime-spec)).
   An adapter in front of another project's runtime is a runtime for this
   purpose and needs the same vetting, plus a licence read of whatever it wraps
   (ADR-050): the session being generic does not make an adapter free.

## The daemon alternative, and why not

A single long-lived `cordial` daemon owning plugins, presence and every game's
supervision was the other shape on the table. It is rejected:

- **Its lifetime has no natural end.** A session ends when a game does, so there
  is nothing to leak, restart or garbage-collect. A daemon holds grants and a
  Discord socket for profiles that have no game, and needs its own answer to
  "when does it stop".
- **It breaks ADR-012's unit.** An instance is a window and a window is a
  process, and the profile lock belongs to that process. A daemon would hold
  many profiles' state in one address space, so a plugin or grant bug in one
  profile is a bug in all of them, against ADR-003's isolation.
- **Packaging.** Under Flatpak a background process outside any running app needs
  the Background portal and an autostart decision made on the user's behalf. A
  per-game process is just another child of the launcher's sandbox, like
  `cordial-run` already is, and ADR-031 measured that such processes survive the
  launcher exiting.
- **It is a second long-lived thing to update.** A daemon that predates the
  launcher after an upgrade is two versions talking to each other for as long as
  the user does not log out. A session is at most one game old.

The part of the daemon idea that is right, a game's plugins surviving the
launcher, is decision 3.

## What this changes in ADR-055

- Decision 2 reads "the **session** owns the plugin host", not the launcher. The
  moves ADR-055 listed (plugin host, flag resolver, write grants, the Discord
  socket) still happen, to a different binary.
- The consequence paragraph about a launcher crash is replaced: a launcher crash
  now changes nothing about the running game.
- The runtime-facing transport, manifests, packaging and the protocol crate are
  untouched.
- Crate shape: `plugin_host.rs` (about 3,000 lines) still has to be separated
  from `crate::flags`, `crate::profile`, `crate::game_log` and
  `crate::android::asset`, as ADR-055 found. That work is the same; only its
  destination crate changes.

## Not decided, not measured

- The launcher-to-session protocol (decision 5), and where `cordial-session`
  builds from, which should be a crate that depends on `cordial-protocol-runtime`'s
  neighbours and on none of GTK.
- Whether a detached session survives a Flatpak launcher quitting. ADR-031
  measured this for a backgrounded child, not for one started with `setsid`
  through the real launch path. **INFERRED** until run.
- How the session reaches the user when it needs to (a plugin asks for a grant
  while no launcher window is open). Probably a notification through the
  launcher on its next start; unsettled.
- What an update does to a running session: nothing, by the rule above, but the
  next launch then runs a newer session beside an older launcher, which needs
  the version negotiation to be exercised.

# Building, testing and running clients

The incidents behind the build, measuring and caution rules in
[AGENTS.md](../../AGENTS.md#practical-cautions).

## One `target/` per build

On 2026-08-24 an agent in a `git worktree` pointed `CARGO_TARGET_DIR` at the main
checkout's `target/` to save disk while the main session built the same crates.
The result was two `cordial-native` rlibs, neither containing a symbol that was
plainly in the source, and in the main session an object file older than its
`.cpp`, which was blamed on `build.rs`. It looks exactly like code that compiled
and had no effect.

## Reading a build's result

A background task's exit code is not the build's: three times in one day a task
reported success while the captured status was 101. Write the status into the log
and read it there. A pasted `Finished` line is not proof either. One was a cached
replay from before a new file, never declared, broke the crate. Look for
`Compiling <crate>`.

`secrets::tests::a_plaintext_store_is_adopted_and_destroyed` waits on
gnome-keyring and can time out under parallel load. Run it alone before believing
it failed.

## The APK

`just client` picks up the build Sober downloaded without being told. Three agents
in succession concluded that the machine had no APK and lost a session each.

## Measuring

Present counts over a wall-clock window were once this project's frame rate.
Presents ran at about 60 a second for thirteen seconds and then dropped to 1.0,
on X11 and Wayland alike, so every figure recorded before 2026-08-02 is that idle
throttle integrated. Three findings taken under `WAYLAND_DEBUG=1`, a 12.6 s pump
stall among them, all vanished on untraced repeats.

## Which build

The title once came from `git describe`, so a tree whose manifest said 0.11.0
showed the previous release's number while its User-Agent said 0.11.0. Version and
commit are now two facts (`crates/cordial-host-core/src/version.rs`). A build from
a working tree that several agents were editing is otherwise indistinguishable
from a committed one, which cost an afternoon on a regression nobody could tie to
a tree.

## Input

Injection at the compositor lands on whatever has focus, and has already hijacked
a developer's cursor mid-session. Cordial is Wayland first and Wayland has no
window-targeted injection, hence a nested compositor.
`tools/headless_compositor.py` runs sway or KWin; a harness that needs the virtual
keyboard and pointer needs sway
([ADR-077](../adr/ADR-077-headless-harnesses-ask-for-capabilities-not-a-compositor.md)).

The virtual devices have to stay open. `wlrctl` and `swaymsg seat - cursor`
create one and exit before the compositor has acted on it, and Cordial binds its
own `wl_keyboard` only once the seat has a keyboard, so under `cage` the guard
against GDK and Cordial both inserting a character never runs.
`tools/text-input-e2e.py` asserts on `cordial_textbox`.

To see what a client sends to Roblox, use `tools/traffic_recorder.py`, and read
[what it cannot show](../analysis/traffic-recorder.md).

## Own data root, own bus

Several agents on the `default` profile collide on its lock
([ADR-012](../adr/ADR-012-profiles-and-instances.md)) and read the refusal as a
bug in whatever they were working on.

- **Redirect all three XDG variables.** The shell moves an old build store from
  `$XDG_CACHE_HOME` into `$XDG_DATA_HOME`
  ([ADR-054](../adr/ADR-054-cordial-owns-its-roblox-builds.md)). On 2026-10-08 an
  agent that redirected only the second had the host's real store moved into its
  scratch directory, then deleted it with the rest.
- **Use a disk path.** `/tmp` is tmpfs and comes out of RAM.
- **Give a test shell its own bus.** The same day a leftover shell on the real bus,
  displaying into a nested sway nobody could see, made the maintainer's Flatpak
  look as if it would not start.
- **Give that bus its own `XDG_RUNTIME_DIR`**, short because a socket path stops at
  108 bytes. A bus born with the real one can start a second accessibility bus
  over `$XDG_RUNTIME_DIR/at-spi/bus_1`, and every GTK program on the desktop then
  fails to reach it until `at-spi-dbus-bus` is restarted.

Test accounts go on a separate IP because enforcement is automated, runs in waves
and associates accounts that share an address.

# Rosemary: what to measure on a real machine

Every item below is unmeasured. Each says what to do, what to record, and what
the answer changes. Use a test account on its own IP (AGENTS.md). Start with the
first two: the rest are cheap once a client runs.

1. **Where the join and leave lines go.** Run `cordial-rosemary` with a real
   client, join a game, leave it. Record whether `game_join_loadtime`,
   `! Joining game` and `leaveUGCGameInternal` appear on the runtime's
   stdout/stderr, or only in a file under the prefix (look in
   `<profile>/rosemary/prefix` for `Roblox/logs`). Changes: whether
   `crates/cordial-rosemary/src/events.rs` works as is, or needs to tail a file.
   Only after this, add `events.core` to `packaging/runtimes/rosemary/runtime.json`.
2. **Whether a join link reaches the Player.** Start with `--join-url` for a
   place and record whether the client goes to that place or the home screen.
   Try the argument after the bundle (what is implemented) and, failing that,
   whatever Rosemary documents for opening a URL. Changes: PR 186 stands or is
   redone.
3. **Frame rate, same settings as Android, input flowing for the whole run.**
   Report the rate with the input rate beside it; present counts without input
   measure the idle throttle (AGENTS.md). Changes: priority of the perf track.
4. **Gamepad.** Plug a pad in, record whether the client sees it and whether
   sticks and buttons respond. Changes: whether the `gamepad` setting can ever
   apply.
5. **Text entry.** Focus a chat box, type, and record whether characters appear
   and whether the IME works. Changes: whether the editor overlay (ADR-062)
   has a Rosemary equivalent.
6. **Audio.** Record which sink the client plays to and whether it follows the
   desktop's default. Changes: whether the device picker can apply.
7. **Pointer lock and camera.** Record whether right-drag camera holds the
   cursor in the window, on Wayland and on X11. Changes: whether
   `pointer_acceleration` is meaningful.
8. **Web sign-in and in-experience pages.** Record whether the sign-in and a
   purchase page open and complete. Changes: whether the web view dialog track
   applies to Rosemary at all.
9. **Fullscreen and resize.** Record whether F11 or the window manager's
   fullscreen works, and what happens on resize. Changes: the window track's scope.
10. **Quit behaviour.** Close the window mid-game, then leave a game, and record
    the exit codes and whether the process is gone. Changes: `close_on_leave`
    and the exit record.
11. **A second profile at the same time.** Record whether two prefixes run side
    by side. Changes: whether ADR-012's claim holds here.
12. **aarch64.** The Player is x86-64 only; record whether it runs under
    Rosemary's emulation and how fast.

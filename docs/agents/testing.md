# Building, testing and running clients

Build collisions, measuring, input and data roots.
The rules themselves are in [AGENTS.md](../../AGENTS.md). This page is the long form
it was trimmed from: the explanations and the incidents behind them.

## Build and test

```bash
cargo build --release      # Clang required; AOSP bionic does not build with GCC
just check                 # formatting, Clippy, build and tests, as CI runs them
```

`just check` must pass. Run it; do not assume. It tests with the web view and VR
on, which are off in a plain `cargo test` and need WebKitGTK and Boost's headers,
and `lld` and `llvm` for all of the VR tests to run.

**Two builds must never share one `target/`, and this is not a tidiness rule.**
On 2026-08-24 an agent working in a `git worktree` pointed `CARGO_TARGET_DIR` at
the main checkout's `target/` to save disk while the main session was building
the same crates. What came out was two `cordial-linker-sys` rlibs with different
hashes, **neither containing a symbol that was plainly in the source**, and a
link that failed on an undefined reference to it. From the other side of the
same collision the main session saw `android_classes.cpp.o` timestamped six
minutes older than `android_classes.cpp` and concluded that `build.rs` had
stopped watching `native/`, which it had not.

That failure mode is the worst one available here, because it looks exactly like
code that compiled and had no effect -- the same sentence `build.rs` uses to
explain why it watches the whole native tree. Give a worktree its own
`CARGO_TARGET_DIR` on disk and delete it afterwards. If a symbol you can see in
the source is undefined at link time, check the `.o` timestamp under
`target/*/build/cordial-linker-sys-*/out/build` and check whether anything else
was building, before believing anything about the build script.

Running the client needs an APK the user supplies — Cordial ships none. On this
machine it is at
`~/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk`,
downloaded by Sober, with the extracted library at `~/.cache/cordial/lib/x86_64`.
**Three agents in succession have concluded no APK exists here and lost a session
each to it.** Look there before searching:

```bash
cargo run --release --bin cordial-run -- \
  --lib-dir /path/to/lib/x86_64 --apk /path/to/base.apk \
  --host-libc --game-activity --run 30
```

Useful switches: `CORDIAL_LOG=input::text=trace` for text entry,
`CORDIAL_LOG=linker::paths=trace` for path-taking libc calls (the targets are
listed in [ADR-075](../adr/ADR-075-one-log-filter.md)), `--dump-classes
<file>` for the Java surface Roblox asked for. **`CORDIAL_TRACE=1` aborts the engine** — it wraps variadic functions
ABI-unsafely. Do not reach for it.

## Do not use present counts as a frame rate

`vkQueuePresentKHR` counts over a wall-clock window were this project's fps
metric, and they measure the wrong thing. **Presents run at about 60 a second
for thirteen seconds and then drop to exactly 1.0 a second**, identically on X11
and Wayland — an idle throttle, not a frame rate. Synthetic pointer motion holds
50–60 for a whole 240-second run and toggling it flips the rate both ways. Every
count recorded here before 2026-08-02 is that curve integrated, and several were
quoted as evidence.

If you need a frame rate, **drive input for the whole measurement** and report
the rate with the input rate beside it. With input flowing the number is a hard
FIFO vsync lock to the output's refresh — 60.0 Hz gives 60, a 50 Hz monitor
gives 49.4 even in fullscreen at four times the pixels.

**Do not measure timing under `WAYLAND_DEBUG=1`.** It changes what it measures.
Three findings taken that way — a 12.6 s pump stall, presents at 0–3/s with
input flowing, and 20–25 fps in fullscreen — all vanished on an untraced repeat
minutes later.

## Say which build you are talking about

The window title is `Cordial <version> (<commit>)` -- the version from
`Cargo.toml` and the commit from `git rev-parse --short=9`, stamped at compile
time by `crates/cordial-host-core/build.rs`. A release reads `Cordial 0.11.0
(0fdbb4425)`; a build from a source drop with no git reads `Cordial 0.11.0`.

**This used to be `git describe --tags --always --dirty`, and that was wrong.**
The version and the commit are two facts, not two spellings of one: a tree whose
manifest said 0.11.0 displayed `0.10.0-26-g571e69b-dirty`, the *previous*
release, while the same binary told a mirror it was `Cordial/0.11.0` in the
User-Agent `cordial-update` builds from `CARGO_PKG_VERSION`. Two numbers that
can disagree eventually do. `Cargo.toml` is the version, it compares as semver,
and it survives a tarball, an AUR source package and the Flatpak's `type: dir`
source -- none of which has a usable `.git`. See
`crates/cordial-host-core/src/version.rs`; a CI gate refuses a tag that disagrees
with the manifest.

**`-dirty` on the commit means the binary was built from a tree with
uncommitted changes.** It rides on the commit now rather than the version, which
is where it belonged. Quote the full string in any report -- or better, the
whole block from `cordial --diagnostics`, which carries it along with the
distribution and how Cordial was installed. A build made from a working tree several
agents were editing is otherwise indistinguishable from a committed one, which
cost an afternoon of chasing an input regression nobody could attribute to a
tree.

## Two practical cautions

**Never synthesise input with `XTestFake*`, `ydotool`, `wlr-virtual-keyboard`,
the `RemoteDesktop` portal, or anything else that injects at the compositor.**
It lands on whatever has focus, which is the developer's session. This has
already hijacked a developer's cursor once mid-session.

This rule used to end "window-targeted `XSendEvent` only", which no longer means
anything — [ADR-011](../adr/ADR-011-wayland-and-libadwaita.md) is Wayland, and
Wayland has no window-targeted injection. To drive Cordial's own input, call
`input::pass_key_event`/`input::pass_text` directly; Cordial is the client, so
there is nothing to send through. To drive somebody else's window, nest a
headless compositor on its own `WAYLAND_DISPLAY` and inject inside that.

**Start that compositor with `tools/headless_compositor.py`, not a new config.**
It runs sway or KWin (`--virtual`), picks one that has what the harness asks
for, and keeps its sockets and bus out of the developer's session. A harness
that needs the virtual keyboard and pointer needs sway; one that only needs a
window and a screenshot runs under either. See
[ADR-077](../adr/ADR-077-headless-harnesses-ask-for-capabilities-not-a-compositor.md).
GTK's Broadway backend is no substitute: with GTK 4.20 and 4.22 the server and
client could not connect, and `broadwayd` aborted once they were bridged.

**To see what a client sends to Roblox, use `tools/traffic_recorder.py`.** It
records a signed-out Cordial or browser without the secrets, and compares two
recordings. [What it cannot show](../analysis/traffic-recorder.md) matters more
than what it can.

**To type real keys at Cordial's own widgets, hold the device open.**
`tools/build-wl-holders.sh` builds two small clients that create a virtual
keyboard and a virtual pointer inside a nested compositor and *keep* them:
`wlrctl` and `swaymsg seat - cursor` both create the device and exit in the same
breath, and the compositor has not acted on it yet. It matters for more than
reliability -- a headless seat with no device reports `capabilities: 0`, and
Cordial binds its own `wl_keyboard` only once the seat has a keyboard, so under
`cage`, whose seat never gains one, the guard that stops GDK and Cordial both
inserting a character never runs. `tools/text-input-e2e.py` is the worked
example; it asserts on `cordial_textbox` and fails rather than warns.

**Do not test with an account anyone cares about**, and keep test accounts on a
separate IP. The risk is collateral rather than causal: enforcement is automated,
runs in waves, and associates accounts sharing an address.

**Give your runs their own data root.** A profile is held by one instance at a
time, by `flock`, so a second launch against it is refused rather than allowed
to corrupt Roblox's storage ([ADR-012](../adr/ADR-012-profiles-and-instances.md)).

**That became true of `cordial-run` on 2026-08-22, and was not before.** This
file said it for three weeks while only shell-launched clients took a claim; a
hand-run `cordial-run --profile X` took none, and four `--profile CordialTest`
engines were measured running at once with nothing refused. If you are reading a
report or a comment written before that date which relies on the lock, it is
wrong. `cordial-run` now claims the profile before it touches anything in it,
and hands it back by exiting, however it exits.

**So expect to start being refused where you were not.** A second client on the
same profile now stops with `profile "default" is already open in another
Cordial client`, names the process holding it, and exits 3. That is the lock
working, not a regression — but everyone here has been running several clients
against `default` without knowing it was unprotected, so the habit breaks
before the message is read.

Everything defaults to the `default` profile, so several agents testing at once
collide on that lock and read the refusal as a bug in whatever they were
working on:

```bash
XDG_DATA_HOME=~/.cache/cordial-agent-<yours>/data \
XDG_CACHE_HOME=~/.cache/cordial-agent-<yours>/cache \
XDG_CONFIG_HOME=~/.cache/cordial-agent-<yours>/config just client --run 30
```

Both the shell's profile root and the client's data directory derive from
`XDG_DATA_HOME`, but since 0.25.0 that no longer redirects the lot: the shell's
first launch moves an old build store from `$XDG_CACHE_HOME/cordial/builds`
into `$XDG_DATA_HOME/cordial/builds` (ADR-054). On 2026-10-08 an agent that
redirected only `XDG_DATA_HOME` had the host's real store moved into its scratch
directory, then deleted it with the rest of its scratch. Redirect all three. And start the shell under its own `dbus-run-session`: it is a
`GApplication` named `io.github.luohoa97.Cordial`, so a test shell left on the
real session bus owns that name, and the user's own Cordial then hands its
activation to it and exits in a tenth of a second -- on 2026-10-08 an agent's
leftover shell, displaying into a nested sway nobody could see, made the
maintainer's Flatpak look like it would not start. Give that bus a private
`XDG_RUNTIME_DIR` too, mode 700 and short, because a unix socket path stops at
108 bytes: a bus born with the real one can start a second accessibility bus,
which replaces `$XDG_RUNTIME_DIR/at-spi/bus_1`, and every GTK program on the
desktop then logs `Unable to connect to the accessibility bus` until
`at-spi-dbus-bus` is restarted. `WAYLAND_DISPLAY` has to be an absolute path
then. Use a path on disk — `/tmp` is tmpfs
and comes out of RAM — and delete it when you are done. `CORDIAL_PROFILE_ROOT`
redirects `profile.rs` only, which is what the unit tests use; it does **not**
move the client, which still hardcodes its own path.

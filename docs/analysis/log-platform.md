# NEXT.md archive: Platform: input, audio, plugins, packaging

Moved verbatim from `docs/NEXT.md` (only relative links changed). A record of what was
measured and ruled out at the time, not a statement of what is true now.
Section numbers such as §0 or §1d may point at another of these files;
[NEXT.md](../NEXT.md#the-record) says which.

## Cold builds use ccache and sccache when installed, 2026-11-09

Cargo's `target/` makes the edit loop cheap and everything else expensive: a
`cargo clean`, a fresh checkout, and the `target-toolbox/`/`target-nix/`
directories the recipes keep all compile the workspace from nothing. The tree
now hands CMake `ccache`, or `sccache`, through `cmake/CompilerCache.cmake`
when one is installed, unless `CMAKE_<LANG>_COMPILER_LAUNCHER` names another.
Rust is opt-in with `RUSTC_WRAPPER=sccache`; a project-level wrapper was tried
and dropped because it overrode the user's own. Neither is required,
`CORDIAL_COMPILER_CACHE=off` is the native opt-out, and the Flatpak, Nix and
distro builds are unchanged.

Three cold `cargo build --release` runs, 12 cores, same target path: 120 s with
no cache, 135–149 s filling empty caches, 34–36 s warm (180 of 184 rustc
invocations and 106 of 106 native objects hit). The edit loop is unchanged by
design — sccache passes incremental compilations through without caching them.
See [ADR-067](../adr/ADR-067-compiler-caches-are-launchers-not-a-build-requirement.md).

## Pending in-game verification: held mouse buttons across toplevel locks, 2026-10-07

The click gate added for Hyprland accepts a confirmed toplevel lock, but
`pointer_leave` still released every held button immediately, and camera drags
still required canvas focus. Both disagreed with that gate. Held buttons are
now reconciled after dispatching pending Wayland events, so a canvas-to-lock
handoff within that batch preserves them. Right and middle drags also recognise
a confirmed lock. Real releases follow accepted presses even after ownership
changes; unmatched releases and duplicate presses are discarded.

**INFERRED** as an explanation for intermittent shooting loss. This is not a
claim that Hyprland delivers the relevant events in one batch, or that the
reported game symptom is fixed. If confirmation arrives in a later batch, the
buttons can still be released. Repeat in an experience with
`CORDIAL_TRACE_MOUSE=1`, holding fire while toggling shift lock and aiming,
then losing and regaining window focus. Compare against the build before this
change; record `nativePassMouseButton` and lock transitions alongside the
visible behaviour. The MCP click verb bypasses these Wayland handlers and
cannot test this change.

The button-routing regression test passes; restoring the old ownership gate
makes it fail on the secondary-button release after focus changes. This
control checks routing, not compositor event ordering or engine behaviour.

## Open: the AppImage's base moved and its closure is now computed, measured 2026-09-13

The previous entry here described two independent defects and a next step of
"check WebKitGTK builds on Ubuntu 24.04 and stop if it fails". Both defects
are now fixed and all four measurements the previous entry asked for have
been taken, against `Cordial-0.13.2-47-g6ff10ca-x86_64.AppImage` (86MB).

**WebKitGTK builds on Ubuntu 24.04.** `libwebkitgtk-6.0-dev` 2.52.6 is on
`noble-updates/universe`; the workspace, including the `webview` feature,
built clean in the container in 2m55s. That was the mandatory precondition
and it held, so the base move went ahead. See ADR-032 for why 24.04 rather
than the usual answer of 22.04, and why the `gtk4` Cargo feature had to come
down from `v4_20` to `v4_12` first to make any Ubuntu base usable at all.

**The second defect -- thirteen libraries dropped by linuxdeploy's own
excludelist -- had no actual fix in `build-appimage.sh` before this pass**,
only a measurement against the Fedora build recorded in this file's previous
version. Building on Ubuntu without one produced an AppImage that failed
outright on plain `ubuntu:24.04`: `cordial-shell: error while loading shared
libraries: libharfbuzz.so.0: cannot open shared object file`, because
linuxdeploy printed `Skipping deployment of blacklisted library
.../libharfbuzz.so.0` while bundling it -- an assumption true of a stock
desktop and false of the minimal container this AppImage is meant to run on.

**The fix walks the closure instead of trusting that assumption.**
`build-appimage.sh` now reads every bundled ELF's `DT_NEEDED` entries with
`patchelf --print-needed`, and copies in from the build host anything missing
from the AppDir that is not on an explicit never-bundle list, to a fixed
point. Measured: thirteen libraries completed in one pass (`libharfbuzz.so.0`
and its own dependants -- `libfreetype`, `libfontconfig`, `libX11`,
`libwayland-client`, and others down that chain); a second pass completed
zero.

**The first version of that fix would have shipped a worse bug than the one
it closed.** It filled the closure for `libc.so.6` and `ld-linux-x86-64.so.2`
too -- both are genuinely `DT_NEEDED` by `cordial-shell`/`cordial-run` and
were genuinely missing from the AppDir. But `cordial-shell` carries `RUNPATH
$ORIGIN/../lib` (`readelf -d`, checked before shipping), so a bundled
`libc.so.6` in `usr/lib` would be found by the dynamic linker ahead of the
host's, while the *interpreter* stays the host's regardless -- fixed at link
time in `PT_INTERP`, loaded by the kernel before RUNPATH exists to consult.
A mismatched loader/libc pair is exactly the failure class the bundled-loader
prototype below was rejected for, arrived at by a different door. Caught with
`readelf -d` inside the container before any host test, not after. The
never-bundle list now excludes the whole glibc/loader/compiler-runtime family
(`libc`, `libm`, `libdl`, `libpthread`, `librt`, `libresolv`, `libutil`,
`libnsl`, `libanl`, `libcrypt`, `ld-linux-x86-64.so.2`, `libstdc++`,
`libgcc_s`) alongside the graphics stack (`libEGL.so.1 libGLX.so.0 libGL.so.1
libOpenGL.so.0 libGLdispatch.so.0 libgbm.so.1 libdrm.so.2 libGLESv2.so.2`) --
all of them present on any host with a working dynamic linker at all, which
the glibc-symbol floor below already relies on regardless.

**All four measurements**, against the corrected artefact:

1. The glibc-floor gate over the whole AppDir: 149 ELF files checked (136
   before the closure fix added thirteen), every one `within GLIBC_2.39`,
   `check-glibc-floor.sh` exit 0.
2. `ubuntu:24.04` (glibc 2.39, exactly the floor): `--appimage-extract-and-run
   --diagnostics` printed `Cordial   0.13.2 (6ff10ca)`, exit 0.
3. `fedora:44` (glibc 2.43): same banner, exit 0.
4. `debian:12-slim` (glibc 2.36, below the floor), the control: refused to
   start -- `version 'GLIBC_2.39' not found` against `libc.so.6`, repeated per
   bundled library needing it, exit 1. The plain version-mismatch message the
   floor claim predicts, not a confusing one.

**A bundled-loader prototype worked earlier and was abandoned**, for a
different reason than the near-miss above. It printed `Cordial 0.13.2
(323afa2)` on `debian:12-slim` (glibc 2.36). It is still the wrong answer
because WebKitGTK execs its helper processes (`WebKitWebProcess`,
`WebKitNetworkProcess`, `WebKitGPUProcess`) by absolute path, each carrying
its own `PT_INTERP` -- a loader shim at the AppRun boundary only ever
intercepts the first process, leaving those broken while every top-level
smoke test passes. That failure shape is worse than the bug it fixes.

**The web view's paths and TLS were fixed 2026-12-21** (ADR-032). Still open:
Ubuntu 24.04's AppArmor restriction on user namespaces probably blocks it
(`INFERRED`); a Fedora upgraded to 44 can lack the CA path; and Roblox's sign-in has not been tried.

**NixOS is a separate thing and was misdiagnosed in public.** An AppImage fails
there because there is no FHS -- no `/lib64/ld-linux-x86-64.so.2` for the
interpreter to land on -- regardless of how new the host glibc is. The fix is
the user's: `programs.appimage.enable = true` with binfmt. That belongs in the
install documentation and is not written down yet. `flake.nix` builds
Cordial for them, and games have been launched from it on NixOS; see
[`install.md`](../install.md#nix).

## Open: the gamepad-ordinal probe ran; the pre-login shell is not a readout of `gamepadType`, 2026-08-30

**Partly answered 2026-12-20:** 1 is PlayStation, from a user's DualShock 4 in a
game (#276, ADR-064). The other values are still open.

`android/gamepad.rs`'s module comment proposes settling `RBX::GamepadType`'s
ordinals by announcing `CORDIAL_GAMEPAD_PROBE=1 CORDIAL_GAMEPAD_TYPE=N` and
reading the button glyphs the engine draws. That probe was run — no code
changed, since it was already wired — and it does not settle the ordinals,
because **the screens reachable pre-login draw no per-type glyphs at all.**

**What was run.** `CORDIAL_GAMEPAD=1 CORDIAL_GAMEPAD_PROBE=1
CORDIAL_GAMEPAD_TYPE=N` against the existing `target/release/cordial-run`
(commit `382fe7f`, whose `gamepad.rs`/`input.rs`/`game_activity.cpp` are
byte-identical to `origin/main` `b26bc31` — diffed before relying on it, since
no build was done for this pass under a tight memory/disk budget: `free -h`
showed 22Gi/22Gi swap in use and `/var/home` had 5.1G free). Own profile at
`XDG_DATA_HOME=~/.cache/cordial-agent-gamepad`, screenshotted with
`cordial-mcp`'s `screenshot`/`info`/`click` commands over its `devctl.sock`
directly (no MCP client was wired up for this session, so the wire protocol in
`tools/cordial-mcp.py`'s `Cordial.send` was reimplemented in nine lines rather
than routed through the MCP stdio loop).

**N swept: 0, 1, 2, 99.** All four reach `Landing` normally — same layout, same
generic rounded-rect focus outline around whichever button last had it, no
button-shape icon anywhere in the frame at 672x338 or at 1433x945. Zooming the
one region that plausibly could have hidden a glyph (the focus outline itself)
at 4x shows a plain border, nothing else. `N=99` — well outside any plausible
size for a reflected enum — reached `Landing`, presented 737 frames at a normal
60fps median and shut down cleanly on the run timer with `nothing went
unanswered`, so an out-of-range ordinal is not rejected or visibly clamped at
connect time, at least as far as this screen shows.

**This is the result the module's own "control" is for.** Four different N,
zero different glyph sets: the instrument (this screen) does not read out
`gamepadType`, which is a different finding from "the ordinals are equal" and
the module's phrasing risked being read as the latter if nobody checked.

**Why it stops at Landing, and what would go further.** `Sign In` opens a
username/password form with no controller affordance either. Reaching a screen
that plausibly does render per-type glyphs needs a signed-in profile inside a
place — Sober's own issue #584 ("Almost every single game thinks im on xbox")
and #1810 (a DualShock 4 reporting the wrong face-button layout) both describe
the *games*, not Sober's shell, getting the type wrong, which puts the glyph
readout in-experience rather than pre-login on that runtime too. `main.rs`'s
own `platform-identity.md` investigation hit the identical wall in July for an
unrelated question: "Everything above stops at the landing page. A signed-out
client never enters an experience." Getting past it needs either signed-in
credentials — which nobody running this pass has, and which AGENTS.md's
tooling policy forbids typing in on a user's behalf regardless — or the user's
own `CordialTest` profile, which is exactly the one this pass was told not to
touch (`~/.local/share/cordial/profiles/CordialTest`, its own `devctl.sock`
already on disk from a previous session).

**So the ordinal is still unknown, and the next attempt should not repeat this
one.** Either re-capture `docs/traces/` with a real pad on real Android and a
session that actually joins a place (the module's "second best"), or ask
whoever owns a signed-in test profile to run the same sweep one level deeper —
past `Sign In`, into `Home`, into a place — and screenshot there. Landing and
Login are now ruled out as the observation point; do not spend another session
re-confirming that.

## Open: a camera sensitivity driven negative and persisted, 2026-08-30

Reported on Discord: *"my camera on cordial lwk just fried itself and went to a
sensetivity of like -4 or something tried restarting the game and its just
cursed"*, plus *"wasnt able to resize the window in that state"*.

**Recovery, which matters more than the diagnosis and is verified.** The value
is Roblox's own, in
`<profile>/data/files/appData/GlobalBasicSettings_13.xml`, under
`<Item class="UserGameSettings">`: `MouseSensitivity`,
`MouseSensitivityFirstPerson`, `MouseSensitivityThirdPerson` and
`GamepadCameraSensitivity`, all `1` on a healthy profile. Confirmed identical
across five profiles on this host, host and Flatpak roots alike. Close Cordial
so the lock releases, set them back to 1 or delete the file.

**Cordial did not write it then** (since ADR-095 it sets `FramerateCap`, and only
that). Grepped `crates/` for `GlobalBasicSettings`,
`MouseSensitivity` and `UserGameSettings`: one hit, in `load.rs:2505-2521`,
handing the engine a directory path. The engine writes the file itself. So the
persistence in symptom 2 is fully explained by symptom 1 -- something drove
Roblox's own slider past its range and the engine saved it.

**The wheel-overshoot theory: corroborated, not measured.** `axis_to_notches`
(`wayland.rs` around 2906) divides a `wl_pointer.axis` distance by
`WHEEL_AXIS_STEP = 10.0`, and that constant's own comment is marked `INFERRED`:
"10.0 is what mutter and Weston both use ... a compositor that disagrees makes
every notch scroll by the wrong amount but still in the right direction."
`CORDIAL_WHEEL_SCALE` (`input.rs:1897`) multiplies on top.

Sober #105 corroborates the premise from outside this project: scrolling far too
fast on KDE Plasma/Wayland, with a maintainer replying that a compositor sending
overly high scroll deltas is not a Sober bug. A commenter mitigates it for menus
with `FIntScrollWheelDeltaAmount` (default 140). So one physical gesture, on a
compositor that does not use 10.0, landing on the sensitivity slider, plausibly
carries the value from 1.0 through zero into strongly negative -- matching both
the magnitude and the sign.

**That is a fit, not a measurement.** The control is still open and is cheap:
drive a known number of notches at the slider with `CORDIAL_WHEEL_SCALE=1` and
again altered, and compare how far the value moves per notch. If one notch moves
it more than one step, the bug is measured. Nobody has done it -- the run was
declined on the day for memory pressure and to avoid killing a live client.

**Ruled out:** the pointer-acceleration raw/accel split at `wayland.rs:3494`. It
affects real-time deltas only and has no path to a persisted value.

**Symptom 3, the window not resizing, is open.** One speculative candidate:
`sync_pointer_lock` (`wayland.rs:3639`) engages a Wayland pointer lock while the
engine wants first person or a camera-drag button is held, and a locked pointer
has no absolute position, which would plausibly defeat a border drag. Not
corroborated by code reading or by the Sober corpus, and not tested.

**Correcting a guess recorded earlier in this file.** The section on the freeze
notes a second reporter with *"no sensetivity option avaible"* and I suggested
here that the two might be one bug -- a value the engine cannot parse both
hiding the row and reading back as nonsense. **Sober #1399 gives a different and
more mundane cause for a missing sensitivity row:** Roblox not detecting a mouse
because it was not moved during load, fixed by moving it while loading. That
weakens the shared-cause idea without refuting it, and it should not be carried
forward as though it were a lead.

## A refused capability was invisible, and built-ins skipped consent: fixed, 2026-08-30

A user reported Discord presence not broadcasting, then found the cause
themselves: they had never granted the plugin its permissions. **The bug is not
that they had to grant them. It is that nothing anywhere said they had not.**

This is a confirmed recurrence of the class `docs/releases/v0.11.0.md` opens
with -- "FPS Flex never worked, on any machine, ever ... It never checked either
reply, so nothing said so". That release fixed FPS Flex's two specific
miscalled requests. It did not make refusals visible, so the same silence has
now swallowed a different plugin for a different reason.

Four separate things have to be wrong at once for it to be this quiet, and all
four are:

1. **The refusal goes nowhere.** `plugin_host.rs::serve()` turns a missing grant
   into `Response::Denied` and writes it back down the plugin's own pipe. No
   print, no event, no record.
2. **The plugin does check, and cannot say so.** `plugins/discord-presence/main.ts`
   inspects the reply and calls `log()` with it -- but `log()` is itself
   `call("log.write", ...)`, which needs `Capability::Log`, granted by the same
   switches the user had not touched. The report of the denial is denied, and
   the TS never inspects *that* reply. Double-silent.
3. **Even granted, the log is a bare `println!`** (`plugin_host.rs`, the
   `log.write` arm) -- invisible on a packaged or Flatpak launch with no
   terminal attached, and not written to any file.
4. **`Broker::denials()` exists to solve exactly this and is never called.**
   Grepped the whole tree: the only call site is inside `#[cfg(test)]` in
   `broker.rs` itself, in a test named
   `an_ungranted_capability_is_refused_and_recorded`. `settings.rs` contains no
   occurrence of "denied" or "denial" at all. Its own doc comment states the
   case better than this section can: *"A plugin quietly failing because it
   lacks a capability is otherwise indistinguishable from a plugin that is
   broken, and that distinction is the difference between a two-minute fix and
   an afternoon."* It was right, and it was written and then not wired up.

**Built-in plugins never see the consent prompt either.** `consent::verdict` and
`consent_body` produce the itemised sentence -- "Publish what you are playing to
Discord, where your friends can see it" -- and have exactly one production call
site, `settings.rs:1446`, in the *user-install* flow. The built-in rows around
line 2020 add themselves with `Tier::BuiltIn` and never call it. So a built-in
ships enabled, inert, with four unlabelled switches and nothing that ever told
the user they exist.

**Should the permission just ship granted?** The user thinks so. The argument
against is strong enough to record rather than settle here: `PresenceSet` is an
outbound broadcast to other people, continuously, which is not the same category
as `SHIPS_DISABLED`'s stated concern (an effect that "changes how their machine
behaves"). ADR-003's default-deny exists so nothing acts on the user's behalf
before they have read what it does. Auto-granting would be a quieter version of
what that policy was written to prevent, and would break the precedent that
every capability goes through the same itemised prompt.

The proposal that satisfies both: keep default-deny, extend the *existing*
consent flow to built-ins so enabling one asks the same itemised question, and
wire `denials()` into something a person can see. Neither needs new mechanism --
both already exist and are simply not connected.

**Fixed, 2026-08-30.** Both halves landed, default-deny untouched, and a third
instance of the same class was found and fixed alongside them.

- **Built-in consent.** A built-in's row now calls `consent::verdict` itself,
  the first time this profile's Plugins page is built and only then --
  recorded in a new `plugin-consent-seen.json` per profile
  (`consent::seen_path_in`/`has_been_asked`/`mark_asked`), because a built-in
  has no install click to hang a one-off prompt on the way a user install
  does. It reuses the itemised effects list but not `Prompt::footer`'s "It
  starts switched off" -- untrue of something that ships enabled and may
  already have been running, denied, for as long as the profile has existed
  -- so `settings.rs` gained `consent_body_for_builtin` rather than reusing
  `consent_body` verbatim. Enablement (`SHIPS_DISABLED`) is untouched: this
  prompt answers "may it do X", never "does it run at all".
  *Amended 2026-10-05:* "the first time the Plugins page is built" stacked one
  dialog per built-in over whichever Settings tab was open. It is now one dialog,
  put when the Plugins page is on screen, for built-ins that are switched on;
  see ADR-021.
- **Denials, made visible.** Nothing outside one plugin's own serving thread
  could ever read `Broker::denials()` (removed on 2026-12-23) -- a new
  `cordial_plugins::denials` module persists a denial to
  `plugin-denials.json` per profile the first time it happens, cleared the
  moment the matching capability is granted (`grants::set`'s callers now also
  call `denials::clear`, wired in `settings.rs`). A capability switch that has
  a live denial on record says so in its own subtitle -- "Cordial has refused
  this at least once because it was not granted" -- which is a stronger claim
  than the existing "Not allowed" line, because it means the plugin actually
  asked and was actually refused, not merely that nobody has granted it yet.
- **`log.write` survives a terminal-less launch.** One `plugin.log` per
  profile, appended to beside the existing `println!`. No levels --
  deliberately not a logging subsystem, only the one gap that mattered. It had
  no size cap either until 2026-12-23; past 1 MiB it is now moved to
  `plugin.log.1`.
- **A third instance of the same class, found while wiring the above and not
  by design.** `start_all` read the grants file exactly once, before any
  plugin thread existed, and never again -- so a capability turned on in
  Settings had no effect on an already-running plugin until the next launch.
  Measured on a live Flatpak instance: `cordial-shell` started at 14:19:12,
  every capability `discord-presence` asked for was granted through Settings,
  and `plugin-grants.json` was written at 14:20:51 -- ninety seconds into a
  run whose broker still held the empty set it read before the file existed.
  Fixed by `plugin_host::refresh_grant`, checked by `mtime` on every request a
  plugin makes so an unchanged file costs one `stat(2)` and nothing more. It
  updates two snapshots, not one: `Broker`'s, which gates the calls a plugin
  makes, and `Listener::granted`, a second copy `flush_core_events` reads for
  *delivering* a core event, which `refresh_grant` would have left stale on
  its own -- a plugin whose `lifecycle.subscribe` started succeeding while it
  stayed permanently deaf to the `client.launch`/`client.ready` events that
  capability exists to unlock, the same bug one hop further downstream.

**Not done, and worth naming.** The Listener half of the live-reload is
exercised by review rather than by an automated test: constructing one needs
a real `Writer`, which this crate can only get from a spawned Deno process,
and adding one Deno-spawning test solely to observe a `BTreeSet` field copy
was judged the heaviest possible test for the smallest possible claim. The
`Broker` half, which shares the same `modified != last_seen` gate and the
same `grants::load` call, is tested directly.

## Open: two build-shape traps that cost a session each, 2026-08-30

**The Discord Presence plugin does not appear as a built-in under `just dev --in
toolbox`.** Reported from use, not yet diagnosed. Built-in plugins are not
embedded in the binary -- there is no `include_dir!` or `include_str!` anywhere
in `cordial-plugins` -- so they are read from a directory on disk, and a
development build that has not had `plugins/` installed beside it will list
none. Every shipping package installs them, so this is a developer-environment
trap rather than a user-facing bug, which is exactly why it will keep being
rediscovered.

**That trap was closed on 2026-08-31** (`2c8e7368`): `just dev` and `just client`
load the built-ins from `plugins/`. The web view one below still holds.

**The plain host build has no web view at all, and it fails silently in the
shape this file keeps warning about.** `just client` and `just dev` on the bare
host build without `--features cordial-shell/webview,cordial-runtime/webview`,
so `dialog_in_front`, `webview_dialog_opened`/`closed` and the `sync_pointer_lock`
gate are dead code in that binary: every `openWindow` falls through to the
external browser. The client says so at startup -- `webview: built without the
'webview' feature` -- and `ldd` shows no `libwebkitgtk`. Only the `--in toolbox`
and `--in distrobox` builds, and every shipping package, link it. An agent
testing the dialog gate on a host build would be measuring nothing and would
have no way to tell.

**A third instrument that does less than its name says: `cordial_text` cannot
type punctuation.** `devctl`'s `text` verb drives `script_type`, whose
`ascii_to_evdev` (`input.rs:2512`) maps `a-z`, `1-9`, `0` and space and returns
`None` for everything else. Every other character is skipped in silence -- no
warning, no error, and `pass_key_event` is never called for it. A test that
sends `/` this way and then asserts on the suppression trace will find no trace,
conclude the guard did not fire, and pass. Found on 2026-08-30 by the agent
verifying the `/` fix, which caught it in its own harness before drawing a
conclusion from it. Use a real virtual keyboard for anything outside that table.

**And the development MCP cannot test that gate either, even on the right
build.** `cordial_click`/`cordial_move` go through `devctl.rs` to
`android::input::script_move`/`script_button`, which call `pass_mouse_move`/
`pass_mouse_button` directly. The `dialog_in_front()` check and the
`CORDIAL_TRACE_MOUSE=1` "click withheld" line live only inside the real
`wl_pointer` listener callbacks, which fire exclusively from genuine compositor
seat events. A devctl click therefore always reaches the engine whether or not a
dialog is up, and observing that demonstrates nothing about the bug. Testing it
needs a real `wl_pointer` button event -- a human, or a virtual device inside a
nested compositor per `tools/build-wl-holders.sh`. This is the same class of
error as measuring a frame rate with present counts.

## Parallel APK download would be slower, measured, 2026-08-28

**Asked for, tested, and the answer is no.** The proposal was aria2 or ranged
parallel connections to speed up the 221 MiB APK fetch. Measured on this
machine over the maintainer's VPN, all within a few minutes, against the real
artefact (`2.736.1408`, 231,879,817 bytes) on APKPure's CDN:

| arm | run 1 | run 2 |
|---|---|---|
| 1 stream | 10.19 MiB/s | 10.14 MiB/s |
| 4 parallel ranged streams | 10.42 MiB/s | 10.09 MiB/s |
| 8 parallel ranged streams | 8.22 MiB/s | 8.29 MiB/s |

64 MiB per arm, interleaved `1,4,8,1,4,8` in one run so drift is spread across
the arms rather than concentrated in one. **Four streams are within noise of
one, and eight are reproducibly ~19% worse.** The link saturates on a single
connection and splitting it only adds per-connection TLS and a per-connection
302 redirect. There is nothing for aria2 to win here, and a second binary in
the dependency set to lose 19% is a bad trade.

Two facts worth keeping even though the feature is not being built. The CDN
**does** support ranges -- `206` with `content-range: bytes 0-1023/231879817` --
so this is a decision about throughput and not about capability. And it
**refuses `HEAD` with 405**, so anything that wants the length before
transferring has to use a one-byte ranged `GET`.

**Cordial's own downloader is already the fastest thing measured**: 220.1 MiB
in 13 s = **16.93 MiB/s**, and 18.00 MiB/s on a second download in the same
session, taken from its own `Progress::Fetching` stream. The whole APK arrives
in about thirteen seconds. `ureq` called directly on the same URL managed 15.16
MiB/s and `curl` 11.1--12.4 on HTTP/1.1 and 7.0--8.1 forced to HTTP/2.

**Do not read that table as "Cordial beats curl".** Only the 1/4/8 comparison
was interleaved within a single run; the client-to-client numbers were taken
minutes apart on a VPN whose throughput visibly drifted across the session, and
the ordering between them is not something these measurements establish. What
they do establish is that the existing single stream is not leaving bandwidth
on the table, which is the question that decides the feature.

**One retraction, because the mistake is the reusable part.** An earlier reading
here said Cordial's downloader managed 2.35 MiB/s against curl's 10 -- a 4x gap
that would have been the real finding. It was an artefact of the instrument.
`examples/fetch_probe.rs` fetches once per provider in its loop and then a
second time through `provider::obtain`, so the progress stream contains two
downloads; taking the slope from the first sample to the last spanned the reset
between them and divided a partial second download by the whole elapsed time.
Splitting the samples into monotonic runs gives 16.93 and 18.00. This is the
broken instrument AGENTS.md opens with, produced today, by the session that
knows the rule. Anything reading `Progress::Fetching` for a rate has to notice
`done` going backwards.

## Pointer acceleration: implemented for the unlocked cursor, 2026-08-28

**Fixed, at the end of this entry.** Everything below the fix is kept as it was
written during the investigation, because the ruled-out half of it is still
true and still worth having -- the fix that landed is the maintainer's own
diagnosis, given directly, and did not come from finishing the candidate list
below. Read the fix first if all that is wanted is what changed.

Reported by the maintainer: **"pointer acceleration doesn't apply in the Roblox
window."** Clarified by them afterwards, and this is the version to work from:

> It shouldn't ignore it, it's set on only the cursor, it should work and
> accelerate in roblox ui. It doesn't.

So the state is the **default** -- `PointerAcceleration::UnlockedCursor`, the row
Settings labels "Only the cursor" -- and the complaint is about the **cursor
moving over Roblox's own interface**, not the camera. That matters, because it
is the one case the code says cannot go wrong.

**Ruled out first, because it is what Sober's tracker points at and it does not
transfer.** Sober has this symptom reported at least five times -- #19 (the
unlocked cursor accelerating when the system has acceleration off, and
*fullscreen changing it*), #55 ("cursor sensitivity scales with window size",
answered by Sober as an artifact of enabling SDL relative mode whenever the
window was fullscreened), #2072 and #1441 (HiDPI and fractional display scale).
Every one of those is a scale factor. **Cordial applies no scale factor to
pointer coordinates anywhere.** Grepping both `crates/cordial-runtime/src` and
`crates/cordial-shell/src` for `buffer_scale`, `fractional_scale`,
`device_pixel_ratio`, `scale_factor`, `hidpi` and `dpi_scale` returns exactly one
hit, and it is the help text for `CORDIAL_DPI_SCALE` in `load.rs`. The canvas
size and the pointer coordinates delivered against it are both GTK surface-local
logical units; `wl_pointer.motion`'s `wl_fixed_t` is decoded with
`fixed_to_f32(v) = v / 256.0`, which is the fixed-point inverse and not a scale,
and `dispatch_pointer_motion` passes the pair to the engine untouched. Sober's
bugs were in machinery Cordial does not have.

**What the code does, read out of it:**

- **Cursor unlocked over the canvas.** The compositor has already run the
  position through the desktop's pointer profile before Cordial sees it, and
  `pass_mouse_move` derives its delta by subtracting the previous absolute
  position. So on this reading the desktop's acceleration reaches the engine
  here and the `PointerAcceleration` setting is never consulted --
  `pointer_acceleration()` has exactly one call site, inside
  `relative_pointer_motion`, which returns immediately unless the lock is
  active.

  **This is exactly the state the report says is broken**, so treat the
  paragraph above as what the code is arranged to do rather than as what
  happens. `shell_config.rs:300-306` goes further and says the desktop's setting
  applies to the unlocked cursor "whether Cordial likes it or not"; the report
  contradicts it, and a comment that confident about a behaviour nobody has
  measured is the shape this file exists to warn about. Nothing here has been
  observed in that state.
- **Locked.** `relative_pointer_motion` picks the unaccelerated pair unless
  `CORDIAL_POINTER_ACCEL=always`. Raw is the shipped default and is deliberate.
  Settings offers "Only the cursor" and "Cursor and camera" for it.
- **The setting only reaches a client the shell launched.** `launch.rs:397` is
  the one place `CORDIAL_POINTER_ACCEL` is set, and `just dev`, `just client`
  and a hand-run `cordial-run` set none of it. **Anybody testing this from a
  terminal is always testing the default**, whatever Settings says, and that is
  worth knowing before concluding the switch does nothing.

**The open question, half of it now measured.**
`engine_wants_pointer_lock()` polls `nativeGetMainWindowIsMouseLockedCenter`, and
`input.rs` said the direction of that call had never been confirmed: a getter
Cordial had never called, where a dead one and an idle one look identical.

Two 30-second runs on 2026-08-28 with `CORDIAL_TRACE_MOUSE=1`, on the home page,
gave the same two lines both times:

    input: nativeGetMainWindowIsMouseLockedCenter resolved
    [cordial] nativeGetMainWindowIsMouseLockedCenter() -> false

**So the getter is alive**: it resolves, it is called on every pump, it answers,
and it does not throw. The dead-symbol branch is closed and the comment in
`input.rs` has been corrected. What is still unmeasured is whether it ever
answers `true`, which needs a session in first person or shift lock and cannot
be had from the home page.

**Candidate causes, now that the report is narrowed to the unlocked cursor.**
In the order they are worth eliminating, with what separates them:

1. **The pointer is locked when it looks free.** `sync_pointer_lock` asks the
   engine every pump with no canvas gate on that half, so a `true` that arrives
   or sticks while the user is on the home page routes all motion through
   `relative_pointer_motion`, which takes the *unaccelerated* pair under this
   very setting. That would present precisely as "no acceleration in the Roblox
   UI". `CORDIAL_TRACE_MOUSE=1` prints every transition, so one traced session
   in the UI separates this from everything below -- and the two runs already
   done show `-> false` on the home page with nobody touching the mouse, which
   is suggestive and not conclusive, because neither run moved a pointer.
2. **The engine places its own cursor, and not from the absolute pair.**
   `pass_mouse_move` sends `nativePassMouseMove(x, y, dx, dy)`, and `input.rs`
   already records as its load-bearing inference that the engine acts on
   `dx`/`dy` rather than the first two. Those deltas are differences of
   already-accelerated absolutes, so acceleration should survive them -- unless
   the engine applies a gain of its own, in which case what the user is watching
   is Roblox's cursor and not the compositor's, and Cordial's coordinates are
   innocent. Distinguished by whether the compositor's own cursor is visible and
   moving normally over the same window at the same time.
3. **Stale `DisplayMetrics`, as a gain on anything the engine derives from
   screen geometry.** Measured elsewhere in this file: the engine constructs
   `DisplayMetrics` exactly once, from inside `initializeNativeCode`, and gets
   `1280x720 density=1.000 densityDpi=160` -- and `load.rs:2329` calls
   `set_display_size` only *after* `initializeNativeCode` has returned
   (load.rs:2301), so Cordial's correction can never reach that one read, at any
   resolution, windowed or fullscreen. The comment at that call site already says
   the framework layer "reported the compiled 1280x720 whatever the window was
   doing". **Whether any pointer arithmetic in the engine is derived from it is
   unestablished** -- nothing in `native/` ties mouse deltas to `DisplayMetrics`
   or to `PlatformParams.dpiScale` -- so this is a structural candidate and not a
   diagnosis.
4. **The compositor is not accelerating this window.** Cordial's own motion path
   performs no arithmetic at all, so if acceleration is genuinely absent from the
   coordinates that arrive, the cause is upstream of anything in this repository.
   Separated by comparing the cursor's speed over the Cordial window against the
   same movement over any other window in the same session.

**There is no way to observe which of these is happening**, and that is its own
defect: `pointer_acceleration()`'s answer is never printed, so neither a user nor
a developer can tell whether the setting took effect. One line under
`CORDIAL_TRACE_MOUSE=1` naming the pair in use would fix it, and this project has
lost enough time to instruments that measure nothing. Proposed, not written.

The older framing, kept because it still applies to the camera half:

- If it never answers true — still possible, since only `false` has been
  observed — **first person and shift lock never take the lock**,
  the relative path never runs there, and the setting is inert in exactly the
  two modes where camera feel matters -- while `shell_config.rs`'s comment
  claims Roblox "takes it for exactly the three camera cases".
- If it answers true when it should not, or the lock sticks, **ordinary cursor
  movement goes through the raw relative path** and acceleration is stripped
  from a cursor the user thinks is free.

**The measurement still owed.** A client run with `CORDIAL_TRACE_MOUSE=1`
entering first person and then leaving it, watching for a `-> true`. The two
runs above establish only that the getter answers at all. The control is
the same run with `CORDIAL_NO_POINTER_LOCK=1`, which deliberately still polls
and still traces so the control answers "what would it have done" rather than
only "it did nothing" -- `sync_pointer_lock` asks the engine before the gate for
exactly that reason. Everything above except the two quoted runs is source
reading and a Sober corpus search, and is labelled where it is an inference.

**One more gap, found while reading and not yet costed.** `sync_pointer_lock`
has no check of TextBox focus anywhere. If the engine's own request for a locked
pointer does not clear when a chat box takes focus, nothing in Cordial notices,
and the cursor stays captured while the user types. That is the second half of
the maintainer's sentence and it has no code behind it either way.

**Fixed, 2026-08-28, by the maintainer's own diagnosis rather than by finishing
the candidate list above:**

> just use xaccel and yaccel when not pointer locked

`relative_pointer_motion` in `wayland.rs` no longer returns immediately when
`POINTER_LOCK_ACTIVE` is false. Unlocked, it now feeds the accelerated pair
(`dx`/`dy`, the same one the locked path already knew how to read) into a new
accumulator, `input::accumulate_unlocked_delta`, instead of discarding the
event. `pass_mouse_move` -- still the only thing `dispatch_pointer_motion`
calls for `wl_pointer.motion` -- now asks `resolve_mouse_delta` to choose
between that accumulated delta and the old arithmetic difference of two
absolute positions, preferring the accumulated one when there is one.

**What stops one physical movement being counted twice**, which is the whole
of what the early-return this replaces was there to prevent: the absolute
*position* still comes from exactly one place, `wl_pointer.motion`, unchanged.
Only the *delta* is chosen, and it is chosen from exactly one source per
absolute report -- `take_pending_unlocked_delta` drains the accumulator
atomically, so a report either gets what accumulated or gets the arithmetic
fallback, never both.

**Ordering was checked rather than assumed.** The
`zwp_relative_pointer_v1.relative_motion` protocol text does not say a
`relative_motion` event for a given physical sample is written to the wire
before, after, or interleaved with the matching `wl_pointer.motion` -- there is
no framing available to settle it either, since Cordial binds `wl_pointer` at
version 1 and `wl_pointer.frame` is never sent (see `PointerListener`'s own
comment on that). So the design does not lean on an order: a relative sample
that arrives first sits in the accumulator until the absolute report drains it;
one that arrives after is not lost, it accumulates for whichever absolute
report comes next, which is a smear of at most one report and not a double
count. An absolute report with nothing accumulated at all -- a warp, a surface
enter, or a compositor with no `zwp_relative_pointer_v1` -- falls back to the
arithmetic difference, which is exactly what every unlocked report did before
this change existed, so a compositor that never sends the extension is
unaffected.

Two comments that the fix made wrong were corrected in the same change:
`relative_pointer_motion`'s early-return comment, which said acting on
unlocked motion "would double every ordinary mouse movement" -- true of the
naive version, not of the accumulate-and-drain one that replaced it -- and
`shell_config.rs`'s `PointerAcceleration` doc, which said there was "no
unaccelerated absolute to fall back to" for the unlocked cursor. There is now,
in principle; a `Never` variant is still not offered, for the reason given
where that comment now stands.

**Not fixed in the same change, because the file was out of bounds**:
`crates/cordial-shell/src/settings/general.rs` gives the identical
now-superseded reasoning ("there is no unaccelerated absolute to fall back to")
in the comment above the Settings row itself, and needs the same correction
`shell_config.rs` got here. Left for whoever is editing that file next.

**Tested**: `crates/cordial-runtime/src/android/input.rs` gained
`unaccelerated_diff_is_only_a_fallback_for_a_relative_sample`, which checks
`resolve_mouse_delta`'s precedence with no global state at all -- the same
shape `vulkan.rs`'s `resolve_present_mode` test uses, for the same reason --
and `pending_unlocked_delta_sums_until_taken_and_then_is_gone`, which checks
that `accumulate_unlocked_delta` sums rather than overwrites, that taking
drains it, and that `reset_mouse_delta` discards a pending sample the way it
already discarded `MOUSE_LAST`. **This originally said the `cargo test
--release --workspace` output was "in the pull request"; there was no pull
request, this went straight to a branch, and that sent a reader looking for a
document that does not exist.** The real output is in the "Corrected on
review" entry below, pasted rather than pointed at.

**What this does not establish, and could not from this machine.** A client
run proves the code path executes and does not crash; it cannot prove the
cursor feels accelerated, because that is a human judgement about a physical
mouse, and no session here moved one. Nothing above resolves which of the four
candidate causes this file recorded earlier was the actual mechanism behind the
report -- the maintainer's fix was implemented directly rather than derived
from finishing that narrowing, so the candidate list stands as unfinished
investigation, not as an explanation for why the fix works. Whether real
compositors in practice ever deliver `relative_motion` after its matching
`wl_pointer.motion` -- as opposed to merely being permitted to by the protocol
text -- was reasoned from the specification and from the absence of
`wl_pointer.frame` at this binding's version, not observed on a running
compositor with a logging patch; if the accumulate-then-drain path turns out
never to run in practice because every compositor tested happens to send
`relative_motion` first, this is the place that inference should be checked.

**Corrected on review, 2026-08-28.** Two reviewers read the change above; seven
findings came back, six of them against source that held up and one already
answered by a comment the same change had added. What changed as a result:

- **The "smear of at most one report and not a double count" line above
  overstates it.** That is only true if a relative sample never arrives after
  its *own* physical sample's absolute report has already been drained. If it
  does -- sample A's absolute report goes out on the arithmetic fallback,
  A's own `relative_motion` turns up afterwards and accumulates, and sample
  B's absolute report then drains *A*'s leftover delta instead of computing
  its own -- A's movement is sent twice and B's is never sent at all, which is
  a double count and a drop, not a delay that leaves the total right.
  `input.rs` gained
  `a_relative_sample_delivered_after_its_own_absolute_report_corrupts_the_next_one`
  to demonstrate exactly this with no compositor involved, and
  `relative_pointer_motion`'s own comment in `wayland.rs` carries the same
  correction. **Still `INFERRED`, in both places, whether a real compositor
  ever produces this ordering for consecutive samples** -- nothing available
  here can settle that without a live compositor and a logging patch, which is
  the same gap the paragraph above already named. What is no longer claimed is
  that the design is safe against it either way.
  **Settled for KWin on 2026-12-22:** it sends the motion first every time, so each
  report carries the movement before it and the total stays right. See
  [pointer-lock-state.md](pointer-lock-state.md).
- **A real, fixable gap, found and closed:** a `relative_motion` sample
  already sitting in `PENDING_UNLOCKED_DELTA` when a web-view dialog opens was
  never cleared. `dialog_in_front`'s early-return in `relative_pointer_motion`
  stops anything *more* accumulating once the dialog is up, but did nothing
  about a sample that arrived first -- left alone, it survived the whole
  dialog and was handed to the first real report after `webview_dialog_closed`,
  applying movement from before the dialog to a cursor position from after it.
  `webview_dialog_opened` and `webview_dialog_closed` now both forget the
  accumulator directly.
- **The `dialog_in_front` check's placement, before rather than inside the
  `POINTER_LOCK_ACTIVE` branch, was checked rather than changed.** Read on its
  own it looks like camera motion could be silently dropped while locked with
  a dialog up; tracing `WaylandWindow::pump`'s own order shows that state
  cannot occur -- `sync_pointer_lock` forces the lock off, synchronously,
  before the same `pump()` call reaches the Wayland dispatch that is the only
  way to invoke this listener, so `dialog_in_front() == true` never coincides
  with `POINTER_LOCK_ACTIVE == true` there. The comment now says why rather
  than only that.
- **Two stale comments, corrected.** `pointer_acceleration`'s own doc still
  said it was "consulted on every relative-motion event, which arrives ... while
  the pointer is locked" -- true when the unlocked case returned before
  reaching it, false now that unlocked motion reaches this function too
  (`pointer_acceleration` just is not called from that branch). And the locked
  branch's comment on `CORDIAL_POINTER_ACCEL` said the unlocked cursor "has no
  equivalent switch because it has no honest \"off\"" -- which `shell_config.rs`'s
  own `PointerAcceleration` doc already contradicted: the unaccelerated pair is
  sitting right there in the same event, and a `NeverCursor` variant would be
  "a small addition ... not a redesign". Nobody having asked for it is the
  actual reason there is no switch, not impossibility, and the comment now says
  that.
- **`forget_pending_unlocked_delta` is now called at every site that also
  calls `reset_mouse_delta`, which its own doc already claimed.** It was not:
  `window.rs`'s X11 pointer-grab release called only the latter. Harmless
  today, because only `wayland.rs`'s `relative_pointer_motion` ever writes
  `PENDING_UNLOCKED_DELTA` -- X11 has no relative-pointer source, so there was
  never anything there to forget -- but the claim was wrong regardless, and is
  fixed rather than just noted.
- **This file's own claim that `cargo test --release --workspace` output "is in
  the pull request" was wrong** -- this work went straight to a branch and no
  pull request exists. The real output is below.

```
     Running unittests src/lib.rs (target/release/deps/cordial_linker_sys-d3d7578fc0a74ce5)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
     Running unittests src/lib.rs (target/release/deps/cordial_plugins-8efeb9a8f0fbdf7f)
test result: ok. 220 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.05s
     Running tests/discord_presence_plugin.rs (target/release/deps/discord_presence_plugin-d9293d643fdccd73)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
     Running tests/events_integration.rs (target/release/deps/events_integration-9bdb2ab199be9c5a)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
     Running tests/flag_inspector.rs (target/release/deps/flag_inspector-1e33d0d989b082e3)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
     Running tests/plugin_call_shapes.rs (target/release/deps/plugin_call_shapes-9467128a9b514e01)
test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
     Running tests/registry_example.rs (target/release/deps/registry_example-450e7b1f6a1f7605)
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
     Running tests/roundtrip.rs (target/release/deps/roundtrip-87c0fc995a8fea80)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
     Running tests/settings_roundtrip.rs (target/release/deps/settings_roundtrip-656bccef8478b430)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s
     Running unittests src/lib.rs (target/release/deps/cordial_runtime-c46babe52385b404)
test result: ok. 311 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.50s
     Running unittests src/bin/cordial-run/ (target/release/deps/cordial_run-df3337dc06fabae5)
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
     Running tests/apk_read_cost.rs (target/release/deps/apk_read_cost-124096876b108917)
test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
     Running tests/gamepad_gate.rs (target/release/deps/gamepad_gate-a49174f2db62c86e)
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
     Running tests/profile_configuration.rs (target/release/deps/profile_configuration-8b46ce4abfcbd812)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s
     Running unittests src/lib.rs (target/release/deps/cordial_shell-c3156df5d9254881)
test result: ok. 75 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.39s
     Running unittests src/main.rs (target/release/deps/cordial_shell-eff526c383cb69da)
test result: ok. 136 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.12s
     Running unittests src/lib.rs (target/release/deps/cordial_update-efc58d59d56c2db1)
test result: ok. 136 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.65s
   Doc-tests cordial_linker_sys / cordial_plugins / cordial_runtime / cordial_shell / cordial_update
   -- all "test result: ok", 0 passed or 1 ignored placeholder each, 0 failed
```

902 passed, 0 failed, 10 ignored, across every unit-test binary, integration-test binary and
doc-test crate in the workspace -- `cordial_runtime`'s 311 includes both new tests named above.
`cargo build --release` was also run on its own first and finished clean (`Finished \`release\`
profile [optimized + debuginfo] target(s)`); its only warnings were pre-existing dead-code ones in
`cordial-shell`, unrelated to this change and not touched here since that crate is out of bounds
for this pass.

**One thing observed while capturing this that is not this change's to fix.** The `cargo test`
process itself did not exit even once every crate had reported "ok" -- something under
`cordial_plugins`'s test suite starts a sandboxed `bwrap`/`deno` process (consistent with
ADR-003's plugin isolation) that inherited this shell's stdout/stderr and was still running,
holding the pipe open, well after every test result had printed. Not chased further: it is in
`cordial-plugins`, outside this pass's boundary, and the actual pass/fail result above was already
complete and readable in the file `tee` wrote before that process needed to exit.

## The plugin surface has two hosts, and the tests are on the wrong one, 2026-08-28

**Closed 2026-12-24:** `bdc5c111` deleted `Session`. The client's host is
`crates/cordial-plugin-host`, which has its own tests.

**Anything you verify against `crates/cordial-plugins/src/host.rs` says nothing
about what a user gets.** That file holds `Session`, `Plugin` and `Pump` -- a
complete plugin host with a bounded per-plugin queue, drop counting, core-event
publication and a shutdown flush. `Session::new` is called in exactly two
places, both of them tests in that crate: `tests/events_integration.rs:28` and
`tests/discord_presence_plugin.rs:84`. The host `cordial-run` runs is
`crates/cordial-runtime/src/plugin_host.rs`, and it is a different dispatcher.

This was found by a documentation pass that read every handler rather than
trusting the nearest comment, and it had already cost something. Two of the
three shipped plugins did nothing:

- **`fps-flex` called two methods that do not exist in that shape**:
  `settings.read` (a capability name; the method is `settings.get`) and
  `flags.set` with `{key, value}` where the handler requires `{values: {...}}`.
  Both refused, neither status checked, `CordialPresentMode` never written on
  any machine. Fixed in `45f90de`, with
  `crates/cordial-plugins/tests/plugin_call_shapes.rs` as the guard: it reads
  the shipped plugins as text and fails all four of its checks on the version
  that shipped.
- **`discord-presence` is correct and now receives three of the five core
  events**, corrected here on 2026-08-28 rather than quietly edited. This
  bullet said it "still receives nothing, because the client publishes no core
  events at all", and every sentence of that has stopped being true:
  `plugin_host::publish_core` is a second producer, reachable from the client,
  and `load.rs` publishes `client.launch`, `engine.version` and
  `client.shutdown` -- all three observed arriving at the plugin in a real
  `cordial-run`, with a control run that withheld `lifecycle.read` and received
  none of them. What survives is narrower and still worth knowing:
  `client.ready` and `window.resized` are in `core_events::ALL` and published
  by nothing, so the plugin's `READY` branch is unreachable and its presence
  reads "Starting up" for the whole session.

The general lesson is the one AGENTS.md already records about
`CORDIAL_AUDIO_HOST=oss`, which was measured by calling the selector directly
and was false in the client because three gates meant the selector never ran.
**A green test suite is evidence about whatever it called.** Before believing a
plugin-surface claim, check which host the test drove -- and prefer a client run
with the plugin enabled, which is the only instrument that answers the question
a user is asking.

What is worth doing about the structural half: either the runtime host should
use cordial-plugins' pieces rather than reimplementing them, or the pieces it
does not use should go. Two dispatchers that answer the same method names
differently will drift again, and the drift is invisible from either side.
**Half of that happened on 2026-08-28**: the core bus in the runtime host reuses
`cordial-plugins`' `Pump` rather than growing a second one, so the queue, the
drop counting and the flush are one implementation with tests on both sides of
it. `Session` and its `handle` are still the dispatcher nobody runs.

## 2. Sign-in itself

Without a session the client sits on the landing page. Avatar thumbnails fail
against user id 0 and there is nothing to do. `NativeUserJavaInterface` is
stubbed with an empty user.

**[`docs/design/sign-in.md`](../design/sign-in.md) is the investigation.** Read it
before starting; it is careful about what is verified and what is inferred.

The short version: the blocker is **obtaining a session cookie**, not the stub
code. The engine's own HTTP client takes 401/403 from authenticated endpoints
regardless of what the Java-side user stubs return, so filling those in changes
nothing on its own.

**Good news, and it changes the plan: plain login does not need a WebView.**
Lua-rendered login is the *shipped default* in this build, established three
ways — the dex bytecode for what the native gates, the flag that controls it, and
the shipped content itself, which carries a full `Authentication.Login.*` string
table and a `LoginNative` screen name while `LoginWeb`/`LoginWebView` return zero
matches.

Reproduced here with a control:

```text
default                          nativeIsLuaLoginEnabled() -> true
FIntLuaAppLoginMethod=0          nativeIsLuaLoginEnabled() -> false
```

`CORDIAL_SIGNIN_PROBE=1` asks the engine directly.

**Captcha is still narrowed rather than settled** — there is a `CaptchaNative`
screen name, but also `Turnstile` and `CaptchaV2` strings suggesting
server-selected backends, so budget for a WebView on that path even though the
login form itself does not need one.

One correction that came out of it: the `The requested Ids are invalid`
thumbnail failure is what the **real, logged-out Android client** also produces.
It is not a Cordial defect and it is not evidence of anything.

## 2b. Audio never initialises before sign-in, and AAudio is not why

The OpenSL ES backend over PipeWire works in a standalone harness and has never
been seen carrying a single sample through the real client. The reason is not a
bug in it.

> **Correction (audio device work).** The paragraph above was right about
> laziness and wrong to stop there, because it was written without checking
> whether the backend was in the binary at all. It was not. `pkg-config` first
> on `PATH` on the development machine is Homebrew's `pkgconf`, whose
> compiled-in `pc_path` is its own Cellar directories and excludes
> `/usr/lib64/pkgconfig`, so `pkg_check_modules(PIPEWIRE ...)` reported
> libpipewire-0.3 missing on a host with pipewire-devel 1.6.8 installed.
> `CMakeCache.txt` recorded `PIPEWIRE_FOUND:INTERNAL=` and
> `cordial_liblog.dir/flags.make` recorded an empty `CXX_DEFINES`: every
> release build had compiled the `#else` branch of `pipewire_backend.cpp`, and
> `slCreateEngine` had been reporting `SL_RESULT_FEATURE_UNSUPPORTED` for a
> reason that had nothing to do with audio. `cordial_pipewire_backend_test` had
> never run either, for the same reason. `native/CMakeLists.txt` now falls back
> to `find_path` for the headers — the only thing that is wanted, since the
> library is dlopen'd — and the build reports
> `-DCORDIAL_HAVE_PIPEWIRE=1`.
>
> **The conclusion below still holds after that fix, and was re-measured.**
> Three 30-second runs to the Landing screen with the backend genuinely
> compiled in produced no `slCreateEngine` call at all (the backend prints
> `PipeWire session confirmed reachable` on its first use; it never appeared),
> [that line is now `PipeWire session reachable` and tagged `Cordial-Audio`,
> because the session is shared and the old wording claimed OpenSL ES would be
> used on runs that had selected AAudio; the conclusion is unaffected, since
> what was observed was its complete absence],
> so audio initialisation really is lazy and really does need something past
> sign-in. What changed is that this is now a statement about Roblox rather
> than, unknowingly, a statement about the build.

**Roblox makes exactly one `dlopen` in a 75-second run to the Landing screen:**

```text
[cordial] dlopen(libroblox.so) -> ok in 21896us
```

That is Cordial's own load. `CORDIAL_TRACE_DLOPEN=1` reports every request and
how long it took. Nothing else is asked for — no audio backend, and no
`libvulkan.so` either, which is the control: with no `flags.json` the engine
picks GLES, so the absence of a Vulkan request confirms the trace catches real
calls rather than missing them.

**The AAudio-preference theory does not survive the linkage.** `strings` shows
`FmodFallbackAaudioToOpensl`, and FMOD does prefer AAudio. But:

| | |
|---|---|
| `libOpenSLES.so` | in `DT_NEEDED` — *linked*, so `slCreateEngine` is directly callable and needs no `dlopen` at all |
| `libaaudio.so` | not in `DT_NEEDED`, and **zero** `AAudio*` undefined symbols |

So AAudio is reachable only through `dlopen`, and that `dlopen` never happens.
FMOD's backend selection has not run. Cordial providing a `libaaudio.so`, or not
providing one, cannot currently make any difference — there is nothing to fall
back *from*.

**Therefore audio initialisation is lazy, not eager**, and reaching the
logged-out Landing screen is not enough to observe it. Verifying the PipeWire
path through the real client needs something that actually plays a sound, which
means getting past sign-in. It is blocked on §1, not on itself.

**Do not re-run:** adding a virtual `libaaudio.so` to make FMOD fall back. There
is no evidence FMOD has initialised, and the fallback string is not evidence that
it has.

**Voice chat is a different path and is not covered by any of this.** The
real-Android capture has `MainScreenController: Initializing RTC audio manager`
during startup — that is WebRTC, separate from FMOD, and it is the only audio
line in the whole capture. FMOD does not log to logcat at all, which is why the
capture cannot answer the eager-versus-lazy question and the `dlopen` trace had
to. Note also that `SL_IID_RECORD` is among the referenced symbols and
`native/opensles.cpp` deliberately refuses recorder creation: correct for now,
and exactly what voice chat will need implemented later.

## 2c. Deep links reach the engine. Whether they join needs an account

`cordial-run --join-url <url>` takes a `roblox-player://` or `roblox://` link
from a browser click and hands it to the engine.
[`docs/analysis/deep-links.md`](deep-links.md) is the investigation and
`crates/cordial-runtime/src/deeplink.rs` is the code.

**The engine asks nobody for a URL.** No `Intent`, no `Uri`, no `getIntent` —
checked in a full launch and in the Waydroid capture, where every `Intent` line
belongs to Google Play services rather than to Roblox's process. The URL is
delivered *to* the engine, which makes this Cordial's statement to make rather
than a question to answer.

**What works, measured twice with a control.** Publishing on the engine's own
linking message during bring-up:

```text
MessageBus.publishRaw("Linking.detectURL", "{\"url\":\"roblox://…\"}")
```

makes the app shell answer, by the first `APP_READY`, with

```text
Game.launch  {"placeId":1818,"referralPage":"DeepLink","joinAttemptId":"fe7bec78-…"}
```

`placeId` and `referralPage` are the engine's words — Cordial passes the URL
through as one opaque string and never parses it. `isColdStartDeeplinkToGame()`
goes false -> true across the same delivery. `CORDIAL_DEEPLINK_NO_PUBLISH=1` is
the control: identical launch, publish suppressed, neither observable moves.

**One of the two things below is now done. See §2d for the full result.**

*Whether it joins was unverified and could not be verified without an
account.* **Now verified**, on a signed-out-launch-shaped question that
turned out to need a signed-in Servers-list Join click rather than
`--join-url` directly: §2d's fix carries a real join all the way through this
same publish, and the engine's own join log confirms the specific server
requested, not just the place, on 8/8 signed-in attempts.

*`roblox-player://` links are translated, and the translation reaches the engine.*
The engine's own pattern, the client setting `FStringGameLaunchLinkURL`, matches
`roblox://` and `robloxmobile://` and no other scheme — measured, not read off
the regex alone. That is the scheme roblox.com's desktop play button emits and
the handler Cordial took from Sober, so Cordial now takes the desktop format
(`roblox-player:1+launchmode:play+gameinfo:<ticket>+placelauncherurl:…`) apart,
carries the `placeId` out of the decoded launcher URL into
`roblox://experiences/start?placeId=<id>`, and publishes that. Measured twice
with `CORDIAL_DEEPLINK_NO_TRANSLATE=1` as the control twice: with the rewrite the
app shell answers `Game.launch` naming the place, without it nothing does
(`docs/analysis/deep-links.md` §6.1).

The one-time `gameinfo` ticket is dropped — this engine is the Android client and
has no such ticket in any link it accepts. A desktop link that names a
*particular server* (`accessCode`, `linkCode`, `reservedServerAccessCode`,
`gameId`, `jobId`) is still refused rather than translated on this path,
because a *browser-clicked* link only ever carries a bare `placeId` alongside
those fields, and joining the wrong server is worse than not joining. §2d is
the exception this refusal was always going to need eventually: a launcher
payload arriving through the page's own hybrid layer carries the whole query
already, not just a place, so the place-only concern this refusal exists for
does not apply there — see `deeplink.rs`'s own `SERVER_SELECTING` doc.

`CORDIAL_DEEPLINK_PROBE=1` prints the linking protocol's own message and field
names, read out of the running engine — that is how they were established, and
it is the cheap way to check whether a Roblox update renamed any of them.

## 2d. Issue #40/#34: Join in the Servers list, default fix

**The contract.** The Servers-list Join button calls
`Roblox.Hybrid.Game.launchGame(payload, callback)` — a real, page-defined
function, not a native stub. `payload` arrives as a string or a plain object
(both are handled) and carries `requestType` (`"RequestGameJob"`), `placeId`,
`instanceId` (the specific server's UUID), `joinAttemptId`, `joinAttemptOrigin`,
`browserTrackerId`, and `isPlayTogetherGame`. `callback` is a real page
closure, not serialisable — confirming this is genuine page JS with no native
listener underneath it, which is the whole of why Join did nothing. See
`docs/analysis/app-bridge.md` for the contract recorded in full, and why
`StartGameParams` was not needed.

**The fix, on by default.** `crates/cordial-shell/src/webview.rs` wraps
`launchGame` in place once the page defines it, runs the page's own original
implementation unchanged (its callback, its analytics, its own promise
resolution), and additionally posts the same JSON payload through
`executeRoblox`, the bridge this file already owns end-to-end.
`crates/cordial-runtime/src/webview.rs` recognises the payload by its
`requestType` and hands it to `deeplink::publish_hybrid_game_launch`, which
extends the already-measured `Linking.detectURL` publish (§2c) with
`gameInstanceId`, `joinAttemptId`, `joinAttemptOrigin` and `browserTrackerId`
alongside `placeId`. `requestType` and `isPlayTogetherGame` are dropped: no
field in the engine's link grammar or in `StartGameParams` answers to either.
`CORDIAL_WEBVIEW_DISABLE_HYBRID_LAUNCH=1` turns the whole thing back off.

**Verified 8/8 total**, across two rounds and two public games (Neighbors,
Brookhaven), each time landing in the *exact* `instanceId` requested per the
engine's own join log — not just the right place, which the brief was
explicit is the pass/fail line. 5/5 on the build carrying the diagnostics
this was found with; 3/3 again afterward, with every one of those diagnostics
off, confirming the trimmed build is the same fix rather than one that
happened to work while something else was still watching. Play from home and
Play from a game page were re-checked both times and are unaffected, because
neither ever opens a `WebView`.

**Still untested: private servers.** None was reachable from the signed-in
test account without a purchase or a subscription, both out of scope here.

**Confirmed 2026-09-30:** a user on 0.22.0 joined private servers from the
Servers list, their own and somebody else's
([#40](https://github.com/luohoa97/cordial/issues/40)).

## 3. Plugins: running, but with three methods

`crates/cordial-plugins` has capabilities, a broker, manifests, user grants and a
Deno host. `crates/cordial-runtime/src/plugin_host.rs` joins it to the client:
plugins are discovered, started after bring-up, and served from the real flag
resolver. Verified in a live launch — the example plugin in
[`plugins/flag-inspector`](../../plugins/flag-inspector) reads a flag the user
actually set and is refused a capability it did not request.

**Update, still true where it matters:** `presence.set`/`presence.clear`,
`notify.send`, `url.open`, and the three `events.*` methods (ADR-006) are now
real, effect-performing brokers — Discord IPC framing, the freedesktop
notification and OpenURI portals, and an event registry with ownership rules
— all implemented and tested in `crates/cordial-plugins` (see `presence.rs`,
`notify.rs`, `urlopen.rs`, `events.rs`, and `host.rs`'s `Session`, which is the
single dispatcher that authorises and performs all of them). `lifecycle.read`
now has something to push, too: `Session::push_lifecycle` delivers `launch`,
`ready` and `shutdown` to any plugin holding the capability. A first-party
plugin, [`plugins/discord-presence`](../../plugins/discord-presence), exercises
the whole path — verified against a local Discord IPC test double, not a real
Discord client (none is available where this was built); see the plugin's own
source comment.

**What is still missing is the join, not the brokers.** `serve()`'s `dispatch`
in `crates/cordial-runtime/src/plugin_host.rs` is a separate, older function
that predates `Session` and still only answers `flags.list`, `flags.get` and
`log.write`, falling through to `error: not implemented yet` for everything
else — including the four methods above, which now have real implementations
sitting unused one crate away. `plugin_host.rs` was out of scope for the work
that added them (other agents were active there), so the live client still
cannot broker Discord presence, notifications, URL-opening or plugin events
until `dispatch` is replaced with (or delegates to) `cordial_plugins::host::
Session::handle`, and `push_lifecycle` is called from wherever the client's
own launch/ready/shutdown transitions are detected. That wiring, plus
`flags.write` and `flags.write.dynamic`, is what remains.

See [ADR-003](../adr/ADR-003-plugin-isolation.md) for why isolation is by process,
[ADR-004](../adr/ADR-004-plugin-asset-overrides.md) for why plugins cannot replace
Roblox's assets, and [ADR-005](../adr/ADR-005-flag-service.md) for why flag writes
are two capabilities.

---

## 4. Accessibility — SETTLED 2026-08-21: Roblox exposes no tree, so the bridge is unreachable

**The open question below is answered and the answer is negative.** Roblox's
Android client publishes no accessibility tree by any mechanism. `libroblox.so`
has 517 `Java_*` exports and none mention accessibility; no `com/roblox/**`
class in the dex is named `*Accessib*` or implements a provider; and a 40 s run
with the AT-SPI bridge genuinely attached — so the `isEnabled` gate answered
true honestly — produced zero calls into `native/accessibility.cpp`. The
inference that the engine "was built with TalkBack support compiled in" came
from the dex *referencing* those classes, and a referenced class is not a used
class. Full working in the header comment of `native/accessibility.cpp`.

Consequence worth carrying: any development or automation surface for Cordial
has to work in coordinates and pixels. There is no semantic element tree to
read, and getting one would mean engine introspection, which ADR-001/ADR-003
place permanently out of scope.

The original entry follows, retained for its reasoning.

New in this change: `native/accessibility.cpp` hooks
`android.view.accessibility.{AccessibilityManager,AccessibilityNodeInfo,
AccessibilityEvent}` the same way every other class in `android_classes.cpp`
answers a platform service, mirrors whatever the engine populates into a
small registry, and `crates/cordial-runtime/src/android/accessibility.rs`
republishes that registry as a real `org.a11y.atspi.*` application on the
accessibility bus — Linux's TalkBack equivalent, which is what Orca and other
screen readers actually read.

**This was written and tested with no Roblox APK available in the
environment.** `crates/cordial-runtime/src/bin/cordial-run/ --apk` needs one the
user supplies, and none was reachable — a Waydroid instance was present but
came back from a freeze/thaw cycle with a broken guest network (`adb`: `no
route to host`, persisting past several retries and a `waydroid show-full-ui`
re-attach; not debugged further, since resurrecting one stale container is
not the point of this change). That has two consequences, and they should
not be conflated:

**Verified live, with evidence, no Roblox involved:** the AT-SPI-facing half
of the bridge. `crates/cordial-runtime/examples/accessibility_probe.rs`
seeds three synthetic nodes (a button, a checkbox, a label — clearly labelled
as fixtures, never Roblox data) straight into the same C++ registry
`AccessibilityNodeInfo`'s real hooks write to, then starts the bridge for
real. Queried externally over the actual accessibility bus:

```text
$ busctl --address="unix:path=/run/user/1001/at-spi/bus" tree :1.253
└─ /org/a11y/atspi/accessible
   ├─ /org/a11y/atspi/accessible/node
   │  ├─ /org/a11y/atspi/accessible/node/1
   │  ├─ /org/a11y/atspi/accessible/node/2
   │  └─ /org/a11y/atspi/accessible/node/3
   └─ /org/a11y/atspi/accessible/root
```

with `GetRole`/`GetRoleName`/`GetState`/`GetExtents` all reading back
correctly (`push button` for the seeded button, `[1124075776, 0]` for its
state word — hand-verified against `ATSPI_ROLE_PUSH_BUTTON`/the
`AtspiStateType` ordinals in `/usr/include/at-spi-2.0/atspi/atspi-constants.h`,
bit-for-bit), and — after fixing a real bug found this way, not guessed —
`org.a11y.atspi.Registry`'s own tree lists Cordial as an embedded
application, meaning `busctl --user tree org.a11y.atspi.Registry`-style
discovery works, not only a direct connection to a known bus name.

**The bug, for the record:** the first `Socket.Embed` call sent
`&(bus_name, ROOT_PATH)` as the method body, which `zbus`/`zvariant` encodes
as *two* top-level arguments (`ss`) rather than the *one* struct-typed
argument (`(so)`) the real method takes — confirmed via `gdbus introspect`
against the live registry before writing the fix. The registry's own daemon
did not error, it simply never replied (`NoReply: Remote peer disconnected`),
which would have been very easy to misdiagnose as a permissions or
bus-address problem rather than a wire-format one. Fixed in
`android::accessibility::connect` by wrapping the struct in an extra
one-element tuple and using a real `OwnedObjectPath` rather than a bare
`&str` for the path half. **Correction to this task's own brief:**
`busctl --user tree org.a11y.atspi.Registry` alone does not reach the
accessibility bus — `--user` targets the *session* bus, and the AT-SPI bus is
a separate socket obtained via `org.a11y.Bus.GetAddress`; the working form is
`busctl --address="unix:path=<that address>" tree org.a11y.atspi.Registry`.

**Not verified, and not claimed:** anything about what Roblox's engine
actually does. `native/accessibility.cpp`'s own header comment lays out the
structural question this leaves open — real Android's accessibility tree is
*pull* (`AccessibilityNodeProvider`, Java/Kotlin app code the platform calls
into on demand), not *push*, and per this project's own established finding
on `MainGameActivity.bootstrapTheApp()`, Java/Kotlin application logic
cannot execute under Cordial at all. If Roblox's Android build implements
accessibility that way, no amount of hooking `AccessibilityNodeInfo` reaches
it, for the same structural reason hooking getters alone never reached
FastFlags bootstrap. What *is* plausible, and is what this file is written
to catch if true, is the engine building nodes directly over JNI the way it
does everything else in `android_classes.cpp` (a native-to-Java push, no app
subclass involved) — but only a live run with `CORDIAL_ACCESSIBILITY=1
CORDIAL_JNI_TRACE=1` (or `--dump-classes`) against a real APK, past sign-in,
with a genuine assistive technology attached, distinguishes the two. **Do
this before claiming Cordial makes Roblox screen-reader-usable** — everything
in this section is "the pipe works", not "there is water in it".

**Also not done, on purpose:** forwarding
`AccessibilityManager.sendAccessibilityEvent` as a real AT-SPI signal — it is
captured (see `cordial_accessibility_next_event`) and currently only logged
to stderr by the poll loop, because getting `org.a11y.atspi.Event.Object`'s
own signal shapes right needs the same live-verification treatment `Embed`
just got, and this change was long enough already. `Action::DoAction` also
always answers `false`, honestly rather than as a stub that lies — see
`android/accessibility.rs`'s own header comment on why there is no receiver
for an invoked action to reach yet, the same shape of gap as the provider
question above.

**Deaf users need nothing from this work** — captions and visual alerts are a
different, unbuilt piece of work; nothing here touches it, and nothing cheap
and real for it turned up while doing this one.

---

# Do not re-run these

Each was tested and each cost time. The evidence is the point.

**The futex that used to hang startup**
- Never an EGL/GBM surface handshake. It is the engine's ordinary wait primitive
  — offset +0x0C of a 64-byte-aligned object, the same class and call site all
  sixteen idle `RBX Worker` threads park on.
- Never an unserviced `ALooper`. Tested directly: the main thread pumped
  `epoll_wait` continuously on a dedicated thread while the worker still blocked
  at the identical futex.
- It was in `nativeAppBridgeStartLuaAppDM`, not `StartAppWithParams`.
- The block and the crash were **one bug, not two** — a completion handshake with
  a thread that segfaulted before it could signal.

**The frame rate**
- Window focus is not it. `onWindowFocusChangedNative(true)` and
  `onContentRectChangedNative` are both sent; the rate did not move.
- Frame-callback starvation is not it. `AChoreographer_*` is not imported at
  all, and — checked separately on 2026-08-20, because the NDK entry points and
  `android.view.Choreographer` reached through JNI are different paths and only
  the first had been ruled out — the engine does not ask for the Java one
  either. `--dump-classes` over a 30 s run lists 182 classes and no
  Choreographer. (`docs/analysis/framework-classes.txt` does list it; that file
  is a framework inventory, not a request log.)
- `FIntReactSchedulerMinFrameRate` set to 60 changed nothing.
- The render job binds its DataModel fine — `No DM yet` appears exactly twice,
  transiently, around 2.0 s.
- Graphics-quality FastFlags do nothing here. `DebugFRMQualityLevelOverride` and
  both MSAA overrides, at every prefix, left shader count, target size and frame
  rate identical. They govern 3D scene rendering and the landing page is a 2D
  interface. The hardware reports MSAA 16 support, so this is not a capability
  limit.
  **Corrected 2026-12-24: true of the landing page only.** In The Mystery of Duvall
  Drive, 2.749.0.1427 on RADV, one run each, the engine's log says `msaa=4` at
  graphics quality 10 (its level 21) and `msaa=1` at 8 (level 16).
  `FIntDebugForceMSAASamples=4` at 8 gives `msaa=4`, and Mesa then shows 1920x1080
  colour and depth images with 4 samples.

**The crash that used to kill a third of launches**
- Not a `pthread_create` override skipping per-thread setup — there is no such
  override, it is a plain passthrough.
- Not a `pthread_mutex_t`/`pthread_attr_t` ABI mismatch.
- Not a `malloc`/`free`/`operator new` mismatch directly — none of those are
  undefined symbols in `libroblox.so` at all.

**`onKeyDownNative` is registered, and the code it receives is an Android
keycode**

Worth stating because the opposite was a live theory: only the D key appears to
work in an experience, and evdev `KEY_D` and `AKEYCODE_D` are both 32 — they
collide at exactly one letter, so a raw evdev code reaching something that
wanted an Android one would look precisely like that. It is not happening at
this layer. Measured, with `CORDIAL_ANDROID_TRACE=1` on two consecutive runs:

```text
[android] onKeyDownNative(code=31) -> true      <- C, evdev KEY_C is 46
[android] onKeyDownNative(code=40) -> true      <- I, evdev KEY_I is 23
[android] onKeyDownNative(code=37) -> true      <- H, evdev KEY_H is 35
[android] nativePassKeyEvent(down=true, keyCode=51, modifiers=0x0) -> Ok(())
```

So the AGDK native is in the natives table, it returns `true`, the codes are
`AKEYCODE_*`, and `NativeGLInterface.nativePassKeyEvent` resolves and returns
cleanly on the same keystroke. Whatever makes only D work in an experience is
downstream of both, or is not about keycodes at all. `nativePassKeyEvent` is now
traced under `CORDIAL_ANDROID_TRACE=1`, which it never was before — every
keyboard investigation until now read only the AGDK half.

The reason none of this was visible before: `deliver_key`/`deliver_touch`
answered "the native is not registered" with silence, so a trace run that
printed nothing was indistinguishable from a trace run whose events were all
dropped. They now say so by name, at the first drop and then at each power of
ten — once would be indistinguishable from the normal startup race against
`initializeNativeCode`, and per event would bury the log.

**Which key path the engine reads, settled 2026-08-19.** Run alone against a
real session, `nativePassKeyEvent` works and AGDK's `onKeyDownNative` does
nothing. With both on, a client started without keyboard focus
(`tools/join-run.sh`) delivered only `SPACE`. AGDK delivery is therefore off
unless `CORDIAL_AGDK_KEY=1`. The only-`D` cause was the code vocabulary, see
ADR-028.

**Resizing the window reflows the interface into many small items — and density
is not the fix**

Widening the window makes Roblox lay out more, smaller things: at roughly
1330px the home feed shows four recommended tiles at a comfortable size, at
2000px it shows six much smaller ones. The cause is understood. `DisplayMetrics`
in `native/init_params.cpp` reports `density = 1.0`, `densityDpi = 160`, and
Android's density is the scale against 160 dpi — so a 2000-pixel window is
described to the engine as a 2000dp-wide screen, which is a tablet the size of a
wall, and the client lays out for one. That is correct Android behaviour and the
wrong thing for a desktop monitor.

Correcting the density was tried and is **reverted**. Raising it (to the
compositor's output scale times 1.5, feeding both `DisplayMetrics` and
`PlatformParams.dpiScale` from one number) was measured by the owner in normal
use as having "absolutely destroyed the DPI on roblox and it still didnt fix the
resizing issue" — worse in the everyday case and no better in the case it was
for. `CORDIAL_DPI_SCALE` remains what it was, an override that changes
`PlatformParams.dpiScale` only.

**Superseded 2026-11-08, and the missing half was the surface.** That experiment
raised density on a logical-size surface, so the interface grew by the factor
and the pixels did not. Wayland now renders the canvas at the output's scale and
gives the engine the matching density, and the two have to move together.
Measured on 3840x2160 at scale 2: swapchain 3840x2158, density 2.0, six-column
layout unchanged; the Roblox-logo crop is pixel-identical to Sober's (PR #144).
`CORDIAL_DPI_SCALE` still overrides density, now in every class that reports it
rather than in `PlatformParams.dpiScale` alone.

The scale reaches the compositor through the canvas's `wp_viewport` and not
`wl_surface.set_buffer_scale`. The latter takes integers only, and a buffer that
is not a multiple of it is a protocol error, which an engine that resizes a few
frames late would commit. The number is `gdk_surface_get_scale`, which is
fractional: GTK's integer scale had a 2560x1440 panel at 125% drawing 4096x2304.
Measured 2026-12-21, signed out, on 2560x1440 outputs:

| | scale | canvas (logical) | buffer | density |
|---|---|---|---|---|
| sway | 1.25 | 2048x1151 | 2560x1439 | 1.25 |
| sway | 1.5 | 1706x959 | 2559x1439 | 1.5 |
| sway | 2 | 1280x719 | 2560x1438 | 2 |
| sway, `CORDIAL_RENDER_SCALE=1` (control) | 2 | 1280x719 | 1280x719 | 1 |
| KWin | 1.25 | 1280x720 | 1600x900 | 1.25 |

Vulkan's buffer is the swapchain extent. GLES reports none, but its screenshots
at 1.25 and 2 are as sharp as Vulkan's. Not tested: camera speed in an
experience at a scale other than 1, and Mutter.

**Corrected 2026-12-24: `NativeInputInterface` takes dp, not pixels.** Raising the
density as well as the surface left the mouse behind. The engine multiplies the
positions it is given by its density, so on a 200% screen its cursor was drawn off
the window and clicks on the landing page missed; the checks above compared the
numbers Cordial sent and not what a click hit. Measured on 2.749.0.1427, sway at
scale 2, clicking Sign In at logical (640, 367) with one input path at a time:

| Path | sent 1280, 734 | sent 640, 367 |
|---|---|---|
| `nativePassMouseMove` and `nativePassMouseButton` | nothing | opens the sign-in page |
| `nativePassInput` | nothing | opens the sign-in page |
| AGDK `onTouchEventNative`, touch | nothing | nothing |

`nativeGetTextBoxInfo` answers in dp too: the username field is `x=470 w=340` at
density 0.75, 1, 1.5, 2 and 4, and the text editor was drawn at that many pixels.
Both are converted now (`px_to_dp`, `textbox_in_px`).

**Camera speed was wrong too.** The engine does not multiply the mouse deltas by
its density. It turns the camera half a degree for each unit, whatever the scale,
so the hand's motion in canvas pixels turned it twice as fast at scale 2. Measured
in The Mystery of Duvall Drive (first person, pointer locked), relative motion
through a hidden KWin, matching pictures one full turn apart, four sweeps a launch:

| Build | Canvas scale | Launches | Hand motion for a full turn, logical px |
|---|---|---|---|
| before | 1 | 1 | 720 |
| before | 2 | 2 | **360** |
| after | 1 | 1 | 720 |
| after | 2 | 2 | 720 |
| after | 0.75 | 1 | 720 |
| after | 2, on a real 200% output | 1 | 720 |

Every sweep was within 0.4 of these. `INFERRED`: up and down, third person and an
unlocked pointer, which end in the same call.

**X11 needs the opposite care.** There a captured pointer moves in X pixels, about
one for each count of the mouse whatever `Xft.dpi` says, so dividing by the density
slows the camera down. Measured the same way with XTest on a hidden Xwayland, three
sweeps in one launch each, all within 0.2:

| Build | `Xft.dpi` | Density | X pixels for a full turn |
|---|---|---|---|
| density follows `Xft.dpi`, delta divided | 192 | 2 | **1440** |
| delta multiplied back | 192 | 2 | 720 |
| delta multiplied back | 96 | 1 | 720 |

`CORDIAL_RENDER_SCALE=75%`, which Settings' Render scale row sends, is a share of
the output's scale where a bare number replaces it. Canvas and density still move
together, so the interface keeps its size, and the caveat below about moving to
another output applies to it unchanged.

**From density 2 the engine draws 3D at 80% of the canvas.** It logs this itself with
`FLogGraphics` on `Verbose`: `DRS framebuffer clamp: active=true areaPercent=80`. It
goes by the density Cordial reports and not by the pixel count. Signed out, one
launch each on 2.749.0.1427:

| Canvas | Density | 3D target |
|---|---|---|
| 1184x624 | 1, 1.6, 1.75, 1.9 | 1184x624 |
| 1184x624 | 2, 2.25, 2.5, 3, 4 | 1059x558 |
| 3552x1872 | 1 | 3552x1872 |
| 3552x1872 | 3 | 3177x1674 |

The same in The Mystery of Duvall Drive at graphics quality 10 and 8: 1440x810 at 75%,
1920x1080 at 100%, 3434x1931 of 3840x2160 at 200%. `FFlagDebugDisableDRS` does not
lift it. It does stop the further, temporary shrinking: by default the engine starts
at 62.5% of the target at density 2 and up, and dips to 95% for a few seconds.
Not known: what an overloaded graphics card does to it, and whether reporting a lower
density with the interface scaled back up would be sharper.

**The engine reads its density exactly once, and a resize does not make it read
again.** Measured, not inferred: with a counter on every `DisplayMetrics`
construction, one 46-second run printed

```text
[android] DisplayMetrics #1: 1280x720 density=1.000 densityDpi=160
```

from inside `initializeNativeCode` — before the host window exists — and printed
nothing further, including across a live resize from 1280x721 to 2000x1100
driven by `gtk_window_set_default_size` from a timer. `onSurfaceChangedNative`
and `onContentRectChangedNative` are both re-driven on that resize, so the
engine does learn the new size; it simply never re-reads the density. Anything
that hopes to change density in response to a resize therefore cannot work
through this object, and a version that appears to work is a version that is
doing nothing. **`INFERRED`:** Android would deliver such a change as a
configuration change, which nothing here drives; whether the engine would honour
one is untested.

Consequence for the ordering: the density has to be settled *before*
`initializeNativeCode`, so the window is opened before it too. Only a window
already on screen knows its output. With outputs at scale 1 and 2 and the window
opening on the second, density came out 2; asking GDK for its first monitor
instead would have said 1. A window moved to the other output afterwards renders
at the new scale and keeps the old density, so its interface changes size.

Resizing is not currently a goal. Do not leave a partial or
disabled-by-default mechanism for it in the tree.

**Flags**
- The flags verdict does not gate rendering. `onFlagsFailed` is a complaint, not
  a gate.
- `nativePreloadFlagOverrides` does nothing observable, despite the name. Merging
  into the client-settings document is the mechanism that works.
- **Do not test whether flags work using FLog channels.** Setting
  `FLogAndroidGLView=7` produces no output even when flags demonstrably work, so
  it is a broken instrument — it produced a confident, wrong "no flag reaches the
  engine" that survived several experiments. Use a flag with an observable
  behavioural effect, and run a control.

**`--lib-dir` without `--host-libc`, and the five pthread symbols**

`pthread_once`, `pthread_key_create`, `pthread_key_delete`,
`pthread_getspecific` and `pthread_setspecific` are implemented, so nothing
needs `--host-libc` for them. They are thin forwards to the host's libc, which
is safe *for these* because the types involved are laid out identically:
`pthread_once_t` and `pthread_key_t` are both 4 bytes in both libcs and both
spell `PTHREAD_ONCE_INIT` as 0, measured off this tree's bionic headers rather
than assumed. Compiling bionic's own `pthread_key.cpp` instead would have been
worse than the stub it replaced, because it reads thread-specific data out of
`__get_tls()[TLS_SLOT_BIONIC_TLS]` — bionic's thread structure, and every thread
in this process belongs to the host's libc, so it would have appeared to work.

**That does not make bare `--lib-dir` a working configuration, and nothing short
of a real libc shim will.** It stubs 358 libc symbols, `memset`,
`pthread_mutex_lock` and `newlocale` among them. Measured after the change: the
load runs further into the engine's static initialisers and ends in SIGSEGV with
`__cxa_atexit` the last stub reported, where before it exited 1 on the
fatal-stub guard at `pthread_once`. Which stub it now cannot survive is *not*
established — `memset` is the obvious guess and the same run disproves it, since
it called `memset` and carried on through five more first-hit stubs. The fatal
list in `stubs.rs` is empty as a result. Put a symbol in it when a run shows the
process dying on that symbol, not because it looks dangerous.

`--host-libc` and `--game-activity` were checked in the same session and are
unaffected: exit 0 with `=== no stubs were called ===`, and `app ready: Landing`
with two ZSTD trace stubs in a 10-second run.

**Corrected on the way: `pthread_cond_t` is the same size in both libcs.** The
commit that introduced `bionic::pthread` recorded "pthread_cond_t is 32 bytes in
bionic, 48 in glibc" as one of three ABI divergences found, and the module's
doc-comment table repeated it. It is wrong. 32 bytes is `pthread_barrier_t`,
`int64_t __private[4]`; `pthread_cond_t` is `int32_t __private[12]` and comes to
48 on LP64, the same as glibc's. Measured by compiling one probe translation
unit twice — `char sz_x[sizeof(x)];` per type, sizes read back with `nm -S` —
once against `third_party/mcpelauncher-linker/bionic/libc/include` at
`-target x86_64-linux-android`, once against the host's glibc. `sem_t` at 16
against 32 is a real mismatch and its wrapper is load-bearing; the condition
variable wrapper is not, and was written for an overrun that could not happen.
It is left in place because removing it changes what runs at every
`pthread_cond_wait` in the engine, which wants its own measurement.

## 5. System time equals user time — and it is almost all the engine's

> **2026-08-21:** still true, and §0b now says what the engine is doing with it —
> one thread on `ALooper_pollOnce(0, ...)`, which Sober also has. The attribution
> below stands; the conclusion once drawn from it, that Cordial is unusually
> expensive, does not.


A 30s run spends about as long in the kernel as in userland (17.3s user, 16.8s
system) and racks up roughly 49,000 voluntary context switches. That looked like
Cordial's pump loop thrashing. It is not.

Measured across four full 30s runs against the real APK on Wayland, sampling
every thread's `wchan` and its own `voluntary_ctxt_switches` counter from
`/proc/<pid>/task/*/status` every 200ms:

| | share of voluntary switches | parked in |
|---|---|---|
| `HttpClient` (engine's network thread) | ~57% | `poll_schedule_timeout` — a scheduled timer, not socket I/O, cycling ~900/s while otherwise idle |
| `RBX Worker A`–`P` (engine task pool, one per core) | ~36% | `futex_do_wait` |
| Cordial's own thread running `pump()` | ~4% | `ep_poll` — the single deliberate 50 ms-bounded `epoll_wait` |
| other engine threads named `Main` | ~3% | |

So **~93% is inside `libroblox.so`**, which is not Cordial's to fix under
[ADR-001](../adr/ADR-001-in-process-hooking.md). The per-iteration non-blocking
`poll(fds, 1, 0)` on the Wayland fd and `wl_display_flush()` contribute no
blocking `wchan` at all — they show up in the thread's running samples, not its
sleeping ones. Cordial names no thread `Main`; those four are the engine's.

**Disproved: `FIntTaskSchedulerAutoThreadLimit` is not a lever here.** Set to 1
and to 2 (against an unset default matching core count), verified reaching the
engine by the `flags: 1 override(s) applied` line. `RBX Worker A`…`P` still all
spawn, and user time, system time and switch count are indistinguishable from
baseline across every run. Negative result, repeated, recorded so nobody spends
an afternoon on it again.

**The 1,274 major page faults in the original measurement were environmental.**
Same harness with ~3 GB less swap pressure: single and double digits. Do not
read fault counts taken on a thrashing machine as a property of the client.

---

# How to work on this

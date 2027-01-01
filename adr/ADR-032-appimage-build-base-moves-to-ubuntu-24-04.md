---
title: "ADR-032: the AppImage's build base moves to Ubuntu 24.04, and the version floor that blocked it was wrong"
---
**Status:** Accepted
**Date:** 2026-09-13
**Extends:** none
**Related:** [ADR-033](/adr/ADR-033-roblox-versions-are-a-keyed-store)

## Context

The shipped AppImage did not start on a large fraction of hosts. Two independent
defects, found by running `packaging/check-glibc-floor.sh` (written for the
`.rpm`) over every ELF in the built AppDir rather than only Cordial's own two
binaries, which is what both this script's own release-workflow callsite and
`.github/workflows/release.yml` did until now:

**Eighteen bundled libraries carried `GLIBC_2.43` symbol versions.** Among
them `libgtk-4.so.1`, `libglib-2.0.so.0` and `libwebkitgtk-6.0.so.4` — the ones
nothing starts without. glibc is backward compatible and not forward
compatible: a binary built against 2.43 refuses to load against an older
libc, with `version 'GLIBC_2.43' not found`, one line per library, which reads
like a wall of missing dependencies rather than what it is. An AppImage
bundles no libc of its own, so this was not a bug in what Cordial links — it
was the build container's glibc, silently newer than the declared floor.

**Thirteen further libraries were absent outright**, dropped by linuxdeploy's
own excludelist, which assumes a fixed set of libraries is present on every
host it might run on. That assumption is not the same claim as "these are
supplied by the graphics stack and must come from the host or nothing
renders" — the latter is a decision this project makes deliberately, for
`libEGL`, `libGLX`, `libGL`, `libOpenGL`, `libGLdispatch`, `libgbm`, `libdrm`
and `libGLESv2` — and linuxdeploy's list is broader than that and not audited
against Cordial's actual closure. The fix for both defects is the same:
compute the bundle's dependency closure from `ldd`/`objdump` over what is
actually built, rather than trust a tool's built-in idea of what a host has.

## Why the build base sets the glibc floor

The declared floor is glibc 2.39. A binary — or a bundled library — built in a
container whose glibc is newer than that binds against symbol versions the
floor does not have, and nothing after the build can undo that: glibc's own
compatibility guarantee runs one direction only. So the base image is not a
convenience choice like it would be for an ordinary build; it is the actual
mechanism that sets what floor the result can claim. Fedora 44 ships glibc
2.43, four minor versions past the floor, which is exactly what put those
eighteen libraries above it. The base has to be a distribution whose own glibc
is at or below 2.39 — no newer — or the AppImage's stated floor is simply
untrue of what it bundles.

## The version floor that blocked this was eight minor versions too high, and wrong

Fedora had been the base because `gtk4` was pinned at the `v4_20` Cargo
feature. That pin was never a measurement: the comment beside it in
`crates/cordial-shell/Cargo.toml` said GTK 4.10, the pin said 4.20, and neither
was what the code used. Lowering the feature to `v4_10` failed the build at
exactly three call sites — two uses of `CssProvider::load_from_string`, one of
`ToplevelState::SUSPENDED` — all three satisfied by GTK 4.12. `v4_12` builds
the workspace clean, and `libadwaita`'s floor was already 1.5 for `AdwDialog`.
Nothing in the shipped feature set needed 4.20; the pin had simply never been
revisited downward once it was raised to match whatever the newest development
host happened to carry, which is the same mistake this project's own justfile
already warns about for the build environment itself.

That is what made a different base possible at all. At `v4_20`, only a
distribution shipping GTK 4.20 or newer can even compile the workspace, and at
the time of writing that is Fedora 44 and little else — a floor that picks the
build base for you, and picks one four glibc minor versions past where the
AppImage needs to sit. At `v4_12`, the field of usable bases widens to
anything shipping GTK 4.12 or newer, which is most current LTS releases.

## Why Ubuntu 24.04, not the usual answer of 22.04

22.04 is the community's default AppImage base — it is what most published
recipes assume, on the reasoning that an old-enough LTS maximises forward
compatibility. It does not work here: 22.04 ships GTK 4.6, well under the 4.12
the code now needs even after the floor was corrected, and no packaging
workaround changes what a distribution's own repositories carry. Passing over
the obvious choice is worth stating plainly rather than leaving a reader to
wonder why.

24.04 clears every bar at once: GTK 4.14.5, libadwaita 1.5.0, WebKitGTK 6.0
(`libwebkitgtk-6.0-dev` 2.52.6, with 2.44.0 also available in the release
pocket), and glibc 2.39 — not merely under the floor, but *exactly* it, which
is the strongest version of the claim this project can make about where the
AppImage runs.

## WebKitGTK's availability was checked before anything else, per this ADR's own precondition

Moving the base is only useful if the web view still builds. `apt-cache
policy libwebkitgtk-6.0-dev` against `ubuntu:24.04` was run before any other
work on this change, and returned a candidate (`2.52.6-0ubuntu0.24.04.1` in
`noble-updates/universe`, `2.44.0-2` in the base `noble/universe` pocket) —
so the answer was yes, and the rest of this change proceeded. Had it been no,
the right response was to stop and report that, not to drop the webview
feature or vendor a build of WebKitGTK.

One consequence of the switch surfaced during this: the WebKitGTK helper
processes and injected bundle live at a different absolute path on a
Debian-family build than on Fedora's. Fedora's package puts them under
`/usr/libexec/webkitgtk-6.0` (helpers) and `/usr/lib64/webkitgtk-6.0`
(injected bundle); Ubuntu's puts both in one directory,
`/usr/lib/x86_64-linux-gnu/webkitgtk-6.0`, confirmed with `strings` against
the package this base now bundles. `packaging/appimage/build-appimage.sh`'s
own comments had already anticipated this split by path before this change
was made. What has not been re-verified is `AppRun`'s mount-namespace bind,
which still targets the Fedora paths measured on 2026-09-02 against a
Fedora-built library — that measurement does not transfer to a
Ubuntu-built one, and re-measuring it needs a display this pass did not have.
Both files say so at the relevant line rather than silently carrying the stale
claim forward, and a follow-up has been raised to redo the measurement.
None of this affects whether `cordial-shell`/`cordial-run` start and pass
dynamic linking, which is what this ADR's own measurements below test — a
headless container never reaches the point where a `WebProcess` is spawned.

## The excludelist gap needed an actual fix, not just a measurement

The Context section above describes thirteen libraries linuxdeploy drops on
the assumption a host already has them. That was a measurement against the
Fedora build; nothing in `build-appimage.sh` actually closed the gap before
this pass. Building on Ubuntu 24.04 hit it for real: the produced AppImage
failed on plain `ubuntu:24.04` with `cordial-shell: error while loading
shared libraries: libharfbuzz.so.0: cannot open shared object file`, and
linuxdeploy's own log explains why -- `Skipping deployment of blacklisted
library .../libharfbuzz.so.0`. Its excludelist is tuned for a stock desktop,
not the minimal container this AppImage is meant to run on.

`build-appimage.sh` now closes the gap itself: `patchelf --print-needed`
against every bundled ELF, anything missing from the AppDir and not on an
explicit never-bundle list gets copied in from the build host via
`ldconfig -p`, to a fixed point (one library can need a further one
linuxdeploy also skipped). Measured: thirteen libraries completed in one
pass -- `libharfbuzz.so.0` and its own dependants -- a second pass completed
zero.

The first version of that fix filled the closure for `libc.so.6` and
`ld-linux-x86-64.so.2` as well, because both are genuinely `DT_NEEDED` by
`cordial-shell`/`cordial-run` and were genuinely absent. That would have
shipped a worse bug than the one it fixed. `cordial-shell` carries `RUNPATH
$ORIGIN/../lib` (`readelf -d`, checked before packaging), so a bundled
`libc.so.6` in `usr/lib` is found by the dynamic linker's own search order
ahead of the host's -- while the *interpreter* stays the host's regardless,
fixed at link time in `PT_INTERP` and loaded by the kernel before RUNPATH
exists to consult. A mismatched loader/libc pair is the same failure class
the bundled-loader route below was rejected for, reached by RUNPATH instead
of by deliberately rewriting `PT_INTERP`. The never-bundle list now excludes
the whole glibc/loader/compiler-runtime family (`libc`, `libm`, `libdl`,
`libpthread`, `librt`, `libresolv`, `libutil`, `libnsl`, `libanl`, `libcrypt`,
`ld-linux-x86-64.so.2`, `libstdc++`, `libgcc_s`) alongside the graphics stack:
all of them are present on any host with a working dynamic linker at all,
which the glibc-symbol floor already relies on regardless of whether this fix
bundles them.

## Why the bundled-loader route was rejected, despite working

A different fix was prototyped first: bundle a loader (`ld.so`) and its libc
alongside the AppImage's other libraries, and `exec` Cordial's binaries
through it directly, sidestepping the host's glibc entirely rather than
staying under a floor it might not meet. It worked — printed `Cordial 0.13.2
(323afa2)` on `debian:12-slim`, glibc 2.36, well under any floor a Fedora
build could have claimed.

It is still the wrong answer, for a reason specific to this AppImage rather
than to bundled loaders in general. `PT_INTERP` — the string in an ELF binary
naming which interpreter loads it — is baked into each binary at link time,
not supplied at exec time, so a loader shim placed at the `AppRun` boundary
only ever intercepts the *first* process. `cordial-shell` and `cordial-run`
would launch under the bundled loader, but WebKitGTK execs its own helper
processes — `WebKitWebProcess`, `WebKitNetworkProcess`, `WebKitGPUProcess` —
by absolute path, each carrying its own `PT_INTERP` pointing at the host's
interpreter, with no `AppRun` in that path to intercept them. The result is an
AppImage whose top-level smoke test passes completely — the shell starts, the
window draws — while the web view is silently broken underneath it, on a
class of host this fix was specifically meant to reach. That is a worse
failure than the one being fixed: a check that only exercises the outer
binary would call this AppImage good.

## Decision

Build the AppImage in `ubuntu:24.04`, not `registry.fedoraproject.org/fedora:44`.
Keep both crates' `gtk4`/`libadwaita` Cargo features at `v4_12`/`v1_5` — this
ADR is the reason not to raise them back, since doing so re-narrows the usable
base and can silently push it past the floor again the same way `v4_20` did.
Keep `check-glibc-floor.sh` running over the whole AppDir, not just Cordial's
two binaries, in both the build script and the release workflow, as the
standing gate against a base drifting newer than the floor again — that gate
is what caught this in the first place and is cheap to keep running forever.
Keep the closure-completion step in `build-appimage.sh` for the same reason
on the other defect: linuxdeploy's excludelist is not audited against what
this project actually bundles and has no reason to stay accurate as
dependencies change.

Measured against `Cordial-0.13.2-47-g6ff10ca-x86_64.AppImage`: the glibc gate
passes over 149 bundled ELF files; `--diagnostics` prints `Cordial 0.13.2
(6ff10ca)` and exits 0 on both `ubuntu:24.04` (2.39, exactly the floor) and
`fedora:44` (2.43); the same command on `debian:12-slim` (2.36, the control)
refuses with `version 'GLIBC_2.39' not found` and exits 1. The web view is not
covered by any of those four, and was checked separately, below.

## The web view's mount-namespace bind needed the same kind of fix, and only half worked

The section above already flagged that AppRun's bwrap binds still targeted
Fedora's split WebKitGTK layout while this base bundles Ubuntu's merged one.
Checked directly, 2026-09-13, on this host's own live Wayland session with
WebKitGTK, bwrap and xdg-dbus-proxy stripped from the search path: with only
the Fedora binds in place, launching a `WebKitWebView` out of the extracted
AppImage failed exactly as predicted, `Failed to spawn child process
"/usr/lib/x86_64-linux-gnu/webkitgtk-6.0/WebKitNetworkProcess" (No such file
or directory)`.

AppRun now binds that merged path as well, gated on the directory already
existing so a plain `--bind` suffices, the same caution as the existing
`/usr/lib64` case. Re-measured the same way, at the same one-bwrap-layer
depth a real launch uses: the spawn error is gone and `WebKitNetworkProcess`
starts. That is not a working web view yet. The `WebProcess` it hands off to
gets far enough to attempt rendering and aborts, `Could not create default
EGL display: EGL_BAD_PARAMETER`, reproduced with WebKitGTK's own process
sandbox disabled and with software rendering forced, so it is neither this
mount namespace nor GPU acceleration specifically. What it is has not been
established. This dev host has no real `/usr/lib/x86_64-linux-gnu` to test
against — Fedora keeps the split layout — so even the single-bwrap-layer
repro above stands on that directory faked into existence with an extra
bwrap layer wrapped around the outside, purely for the test, and that
scaffolding itself has not been ruled out as the cause. The path-bind defect
this ADR set out to fix is fixed; the web view is a fix and a new, separate,
still-open question, not a fix and a close. (Cause found since: next section.)

## libwayland-client is the host's (2026-12-18, #153)

linuxdeploy's excludelist drops `libwayland-client.so.0` because Mesa breaks
when an older copy is bundled. The closure step above copied Ubuntu 24.04's
1.22 back in. Mesa 26's Vulkan and EGL drivers need newer symbols, such as
`wl_display_create_queue_with_name`, so neither loaded and the game window
stayed blank. The library is now on the never-bundle list, and the build fails
if anything on that list is in the AppDir's `usr/lib`.

Measured on Arch (Wayland 1.26.0, Mesa 26.3.2, RX 6800 XT) with the v0.35.3
AppImage extracted, against a copy with only that file removed:

| | as shipped | without it |
|---|---|---|
| `--doctor` | `VK_ERROR_INCOMPATIBLE_DRIVER` | RADV, Vulkan 1.4.363 |
| Engine, 2 signed-out launches each | `Unable to create Vulkan instance`, `eglGetDisplay 300c` | `Vulkan Device: AMD Radeon RX 6800 XT` |
| WebKitGTK's MiniBrowser, 2 runs each | aborts, `EGL_BAD_PARAMETER` | no abort |

So the web view's abort had the same cause. Two things are still open there:
nobody has looked at a drawn page, and on a host with no
`/usr/lib/x86_64-linux-gnu`, such as Arch, AppRun binds nothing and
`WebKitNetworkProcess` is not found. These runs faked that directory.

`libwayland-egl`, `-cursor` and `-server` stay bundled, because GTK or
WebKitGTK needs them and a host may lack one. That is safe: Mesa 26.3.2's
Vulkan and EGL drivers do not link them. The cost of leaving out
`libwayland-client` is that a host without it, such as the bare `ubuntu:24.04`
container measured above, can no longer start the AppImage.

## The web view on Arch, and TLS (2026-12-21)

The v0.36.2 AppImage on Arch had two faults. `WebKitNetworkProcess` was not
found, because AppRun's whole wrap was gated on `/usr/libexec`, which Arch has
not got, so it was skipped without a word. With the helpers in place, HTTPS
failed: no GIO TLS module was bundled, and the bundled GIO looks for one in
`/usr/lib/x86_64-linux-gnu/gio/modules`, which only Debian-family hosts have.

A third fault hid the fix for Debian. AppRun bound `injected-bundle` inside the
directory it had just bound from the AppDir, which did not contain one. In an
extracted AppDir bwrap creates it. In a mounted image it cannot (`Can't create
file .../injected-bundle: Read-only file system`, measured on the v0.36.2 image
mounted with `--appimage-mount` under a simulated Debian layout), so the wrap
was dropped. The measurements above used extracted AppDirs and missed it.

What changed:

- AppRun makes one tmpfs overlay, on the multiarch directory where there is one
  and on `/usr/lib` where there is not. The loader goes behind an overlayfs on
  Arch and Fedora. That was rejected earlier as having no gain; it now does.
- The Fedora-path binds are gone. The bundled library names only the multiarch
  path.
- The injected bundle ships inside `usr/libexec/webkitgtk-6.0`.
- The build compiles bubblewrap 0.13.1 from a pinned tarball. Ubuntu 24.04's is
  0.9.0 and `--overlay-src` arrived in 0.11, so the bundled copy could not make
  this namespace and a host without its own got no web windows.
- `libgiognutls.so` ships in `usr/lib/gio/modules`, named by
  `GIO_EXTRA_MODULES`. The proxy modules in the same package are left out, so
  the desktop's proxy settings are still not read by the web view.

Measured on Arch with the v0.36.2 AppDir, `cordial-shell` replaced by the
bundled MiniBrowser, on `gtk4-broadwayd`. The page fetched
`https://example.com/` and `https://expired.badssl.com/`. The module is Ubuntu
24.04's own `libgiognutls.so`, and the AppDir was bound read-only. The first and
last rows were run twice; the middle one once, by the same method:

| | example.com | expired certificate |
|---|---|---|
| as shipped | no page, `WebKitNetworkProcess` not found | |
| new AppRun, no module | fails | fails |
| new AppRun, module | loads | refused |

Asked directly, the bundled libgio gives `GTlsBackendGnutls` with that module
and `GDummyTlsBackend` as shipped.

With this host's bwrap hidden, and again with Ubuntu's 0.9.0 in its place, the
bundled 0.9.0 left `WebKitNetworkProcess` not found. The bundled 0.13.1 loaded
example.com and refused the expired certificate in both cases (one run each).

Simulated Fedora and Debian layouts put the helpers and bundle at the multiarch
path. `--doctor` gave the same report inside and outside the namespace on an
RX 6800 XT. Not tried: a real Fedora or Debian host, Roblox's sign-in, and
accelerated drawing.

`tools/appimage-web-check.py` now repeats this on every AppImage CI builds, on
Arch, Fedora and Ubuntu containers without WebKitGTK or bubblewrap, and a
release waits for it. It fails on v0.36.2, and on an image with only the TLS
module removed, only the bundle back in its old place, or only the old
`/usr/libexec` condition. CI turns Ubuntu's namespace restriction off for it; what
happens with the restriction on is in the next section.

Still limited:

- A host with something mounted under `/usr/lib` cannot be overlaid either
  (measured with a tmpfs on `/usr/lib/modules`).
- The bundled GnuTLS reads `/etc/ssl/certs/ca-certificates.crt`. Arch and
  Debian have it. So does a fresh Fedora 44, but one upgraded from 42 or 43 can
  lack it ([Red Hat bug 2461749](https://bugzilla.redhat.com/show_bug.cgi?id=2461749),
  open when read). Verification then fails rather than being skipped.
- `GIO_EXTRA_MODULES` reaches programs Cordial starts, as `LD_LIBRARY_PATH` and
  `XDG_DATA_DIRS` already do. Nothing scrubs any of them.
- Arch is now wrapped, so what Cordial starts there runs in a user namespace
  with `no_new_privs`, as it already did on Fedora and Debian.

## Ubuntu's restriction ends the process (2026-12-31)

An earlier version of this file inferred that Ubuntu 24.04 and newer refuse the
namespace. They do, and the result was worse than a window that fails: WebKitGTK
treats a failed bubblewrap as fatal, so the program that opened the page ends. In
Cordial that is the game.

Measured in virtual machines made from Ubuntu's own cloud images, with
`kernel.apparmor_restrict_unprivileged_userns` at its default of 1. The v0.37.8
AppDir opened a local page in its MiniBrowser, as in the section above. The
`.deb` row is a program with no AppArmor profile using the distribution's
WebKitGTK, which is what the package's is:

| | restricted | restriction off |
|---|---|---|
| 24.04, AppImage, host without WebKitGTK | ends, `Failed to spawn child process` (2 of 2) | page loads (2 of 2) |
| 24.04, AppImage, host with WebKitGTK, as the desktop has | ends, `Failed to fully launch dbus-proxy` | not run |
| 24.04, `.deb` | ends, the same way | page loads |
| 26.04, AppImage, with and without the host's WebKitGTK | ends, the same way | not run |
| 26.04, `.deb` | page loads | not run |

26.04 ships a profile for `/usr/bin/bwrap`, so one layer works. AppRun's namespace
is that layer, and the profile refuses WebKitGTK's sandbox inside it.

In the game itself, signed out, in a container on GitHub's Ubuntu 24.04 runner with
the restriction on, one run each: clicking Terms ended 0.37.8 with SIGTRAP. The
build with the check below stayed up and showed its message.

Cordial now asks first (`crates/cordial-host-core/src/web_sandbox.rs`) and shows a
message in place of the window, and `--doctor` warns. No page opens that did not
before. Two ways to make them open were left alone:

- `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1` would run Roblox's pages, and
  whatever they load, with the user's own access to their files.
- An AppArmor profile that allows namespaces is what Ubuntu ships for its own
  browsers, and would fix the `.deb`. It loosens a system setting for Cordial and
  an AppImage cannot install one, so it is a decision of its own. Taken for the
  `.deb` in [ADR-108](/adr/ADR-108-an-apparmor-profile-in-the-deb).

## What this does not do

**It does not touch the `.deb` job's own base.** That job's comment currently
still says Ubuntu 24.04 fails on the `v4_20` floor; the floor has since moved,
which may make that job's own base choice worth revisiting, but that is a
separate change with its own verification and is out of scope here.
**Superseded 2026-12-22:** the `.deb` now builds on 24.04 too, because 25.10 went
out of support in July 2026.

**It does not re-verify the web view end-to-end on this base.** See above —
flagged, not silently carried forward, and not blocking the measurements this
ADR is actually about.

## Notes moved from docs/install.md (2026-10-02)

Moved out of the install page, where it was user-facing prose, when that page was cut down to what a reader acts on.

**The web view, and what is still not established.** WebKitGTK does not link the processes that draw a page. It spawns `WebKitWebProcess` and `WebKitNetworkProcess`, loads an injected bundle, and runs `bwrap` and `xdg-dbus-proxy` for its own sandbox: five things reached through absolute paths fixed when WebKitGTK itself was built, `/usr/libexec/webkitgtk-6.0` on Fedora and somewhere different on every other distribution. Up to and including v0.13.0 the AppImage carried copies of them and nothing made WebKitGTK look at the copies, so on a host that had never installed WebKitGTK the sign-in window came up blank and the log said `Failed to spawn child process ".../WebKitNetworkProcess"`. Installing WebKitGTK did not help unless you were on Fedora, because nobody else uses that path.

Cordial now makes those paths resolve to its own copies inside a private mount namespace, which needs `bwrap` and unprivileged overlay mounts. If the kernel or distribution refuses either, the AppImage says so on standard error and carries on without them, and the web view then needs WebKitGTK 6.0 installed at Fedora's path. This has been measured on a stand-in for a machine with no WebKitGTK, but not yet on a real one, and not on any distribution other than Fedora. The Flatpak is unaffected either way.

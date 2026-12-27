# Architectures

<!-- description: Which CPU architectures Cordial runs on, how the Roblox build is chosen, and what has and has not been checked on aarch64. -->
<!-- icon: microchip -->

Cordial runs Roblox's Android build **natively**: it loads the engine built for
the host's own architecture and never translates machine code. There is no
translation layer, and none is planned
([ADR-043](adr/ADR-043-the-roblox-build-is-the-binarys-architecture.md)).

| Host | Phone build | State |
|---|---|---|
| x86-64 | `lib/x86_64/` from the APK | Supported. Needs SSE4.1; see [older processors](#older-x86-64-processors) |
| aarch64 | `lib/arm64-v8a/` from the APK | Packages are published. Users have played games on it; [see below](#aarch64) |
| Anything else | | Not supported |

The architecture is fixed when Cordial is built, so a Cordial built for aarch64
installs and runs the aarch64 build of Roblox. There is no
setting to choose the other architecture's Android build, because it would
change nothing Cordial can run. This page is about Cordial (android); Cordial
(rosemary) is x86-64 only for now and is greyed out in Settings on ARM. Builds are kept in
`~/.local/share/cordial/builds/<version>`, which is not keyed by architecture:
two architectures sharing one home directory and one version number would meet
in one directory. Cordial refuses a build whose engine differs from the one kept
under that version, by name, rather than overwriting it (INFERRED for two
architectures; not tried).

## Older x86-64 processors

Roblox's x86-64 build expects SSE4.2 and POPCNT. Intel's 45 nm Core 2
processors (the Q8400, for example) have SSE4.1 and neither of those, so Cordial
emulates the two missing instructions. `cordial --doctor` says whether yours is one,
and so does Roblox's log, on the line with `no SSE4.2 or POPCNT here`. Nothing
needs turning on.

Expect it to be slower: each emulated instruction costs about two microseconds
instead of a fraction of a nanosecond. **It has only been run under emulation
of such a processor, not on a real one**, and how well a game plays is untested.

Without SSE4.1 (65 nm Core 2, AMD before Bulldozer) Roblox cannot run, and Cordial
stops with a message that says so. Why:
[ADR-043](adr/ADR-043-the-roblox-build-is-the-binarys-architecture.md).

## aarch64

**What users have run.** None of this was measured by us.

| Machine | Package | Result |
|---|---|---|
| Raspberry Pi 5, Raspberry Pi OS (Debian 13), Mesa V3D | `.deb`, October 2026 | Signs in and plays a game with full 3D ([#123](https://github.com/luohoa97/cordial/issues/123)) |
| The same Pi | AppImage 0.34.0 | Blank window on Wayland, no sign-in; not retried since the AppImage's web windows were fixed |
| Nintendo Switch (Tegra X1), NVIDIA driver 32.7 | several, up to 0.34.0 | Joins games, then crashes inside NVIDIA's driver, often within seconds ([#71](https://github.com/luohoa97/cordial/issues/71), [#85](https://github.com/luohoa97/cordial/issues/85), [#485](https://github.com/luohoa97/cordial/issues/485)). Cordial now [works around it](nvidia.md#what-cordial-does-on-nvidia), not yet tried on a Switch |

**What we have checked.** The code builds for aarch64, and the packaging,
release and CI jobs have aarch64 legs. A real, Roblox-signed `arm64-v8a`
`libroblox.so` was fetched through Cordial's own mirror path, its signature
verified, and loaded under qemu-user emulation (4K pages) in a one-off session:
`cordial-run` got through the bionic linker, `JNI_OnLoad`, GameActivity native
init and the engine's own flag initialisation (139 flags) before the time bound
ended, with no crash and no undefined symbol. No command line for that session
was kept, so it cannot be repeated from here.

**What has not.**

- **16K-page kernels, by us.** The Raspberry Pi 5 above ran the `rpi-2712`
  kernel, which uses 16K pages (`INFERRED` from its name), and played. Asahi on Apple silicon is 16K, and recent Raspberry Pi OS
  defaults the Pi 5 to a 16K kernel; most postmarketOS phone SoCs and Graviton are
  4K. On 16K the linker maps the engine read-write-execute and never re-protects
  it, which bypasses the patch that makes the engine's text read-only
  ([ADR-001](adr/ADR-001-in-process-hooking.md)). Android 15 also requires 16 KB
  aligned libraries, so an `arm64-v8a` build may take that path even on a 4K host.
- **The `arm64-v8a` engine's `DT_TEXTREL` and `p_align`.** The `readelf` check
  has not been run against that binary.

## Known gaps

- **A Roblox version released only for ARM64 is not shown on x86_64 machines**,
  and on an aarch64 machine an ARM-only release newer than the current x86_64 one
  does not show as the newest. The mirror is queried for the x86_64 bundle shape
  on both architectures. Fixing it needs XAPK split-bundle support in the
  updater.
- **Arch is x86-64 only.** Arch Linux does not build for aarch64.

## VR is the one translated build

The Meta Quest build ships only `arm64-v8a`. The VR mode runs its engine under an
in-process translator (dynarmic) inside the x86-64 `cordial-run`, with the host's
own Vulkan driver and OpenXR runtime
([ADR-053](adr/ADR-053-vr-is-a-mode-of-the-android-runtime.md), [VR](vr.md)).
It is stored apart under `builds/arm64-v8a/`. It has been measured on Monado's
simulated headset only: 90 frames/s at 90 Hz on the landing panel, 44 to 65 in
game. Nothing has been measured on WiVRn or a real headset.

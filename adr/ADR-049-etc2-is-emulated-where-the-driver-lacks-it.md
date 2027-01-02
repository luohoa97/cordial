---
title: "ADR-049: ETC2/EAC uses RADV driver emulation or the CPU fallback where needed"
---
**Status:** accepted
**Supersedes:** the "nothing is translated" half of [ADR-042](/adr/ADR-042-texture-format-query-observability); its counters and the test-only mask stand
**Related:** [ADR-001](/adr/ADR-001-in-process-hooking), [ADR-042](/adr/ADR-042-texture-format-query-observability), [ADR-046](/adr/ADR-046-nvidia-is-gated-on-the-vendor-id)

## Context

ADR-042 measured the engine's per-format ETC2 queries on Intel, found them
unchanged by masking, and concluded that the premise "NVIDIA lacks ETC2, so
something is missing" did not hold. That conclusion was drawn from the wrong
signal. The mask only ever touched `vkGetPhysicalDeviceFormatProperties`. The
engine decides whether to use ETC from the `textureCompressionETC2` device
feature, which the mask never changed, so an unchanged caps line said nothing
about the feature.

A tester on an RTX 5070 supplied the missing data point. NVIDIA reports
`textureCompressionETC2` false, the engine's caps line reads `ETC1 0 ETC2 0`,
and ETC1 built-ins such as the plastic detail texture go missing. With the
emulation below the same line reads `ETC1 1 ETC2 1`. ADR-042 named that exact
observation as what would change its mind.

## Decision

Mesa RADV has a driver-side ETC2 emulation option, `vk_require_etc2`. When
this option is enabled on hardware without native ETC2 support, RADV exposes
ETC2 through its own emulation path. This is distinct from the CPU fallback
below: Cordial should prefer the RADV path where available rather than force
its own decoder. Mesa documents the option as implementing emulated ETC2 on
hardware that does not support it: https://docs.mesa3d.org/drivers/radv.html.

`cordial-run` sets `vk_require_etc2=true` once in `crates/cordial-runtime/src/bin/cordial-run/`,
before Vulkan probing or worker threads are started. It does not override an
explicit caller-provided `vk_require_etc2` value. `CORDIAL_NO_GPU_ETC2=1`
opts out of this RADV request. The existing `CORDIAL_NO_ETC_EMULATION=1` and
`CORDIAL_FORCE_ETC_EMULATION=1` controls continue to govern Cordial's CPU shim.
Other Vulkan drivers may ignore this Mesa-specific option.

On a physical device whose `textureCompressionETC2` is false, Cordial answers
as though it were true and serves the engine's ETC2 and EAC images itself:

- the feature is reported set in `vkGetPhysicalDeviceFeatures` and
  `Features2`, and cleared again in `vkCreateDevice` so the driver is never
  asked to enable what it lacks;
- format and image-format queries for the ten ETC2/EAC formats are answered
  from the matching RGBA8, R16 or RG16 format, for sampling and transfer only;
- `vkCreateImage` and `vkCreateImageView` use that substitute format, as does
  `vkGetDeviceImageMemoryRequirements` and its sparse variant, so the image
  the driver sizes and creates is the one that is used;
- `vkCmdCopyBufferToImage(2)` decodes each region on the CPU into a staging
  buffer and copies that instead, re-checking at submit that the source did not
  change after recording.

The decoder is `etc_decode.rs` and the shim is `etc_emulation.rs`.

**The source is read with streaming loads (#534).** The engine uploads from
`HOST_VISIBLE | HOST_COHERENT` memory without `HOST_CACHED`, so an ordinary
copy out of it goes to memory load by load. On x86-64 with SSE4.1 the copy uses
`MOVNTDQA`, the technique of Mesa's `util_streaming_load_memcpy`; arm64 and
older CPUs keep the ordinary copy. Measured on an RX 6800 XT (RADV) with
`CORDIAL_NO_GPU_ETC2=1`: the 312 copies of a signed-out login screen, 10.5 MB,
took 47.1 ms ordinary and 3.4 ms streaming, each done both ways in alternating
order with identical bytes. Each region is copied twice, at record and again at
submit. A standalone Vulkan program on the same card read 357 MB/s against
6,150 to 7,000 from that memory type, and saw no difference on cached types.

**The gate is the driver lacking the feature, and not the vendor id.** ADR-046
gates the other NVIDIA behaviour on `vendorID == 0x10DE` because those
workarounds are about one vendor's driver. This one is about a capability bit.
A non-NVIDIA driver without ETC2 (a software rasteriser, an older mobile-class
part) has the identical problem and should be served the same way, and an
NVIDIA driver that grows the feature should not be shimmed. The vendor id
would be right for the first reason and wrong for the second. It also means
the `CORDIAL_FORCE_GPU_VENDOR` switch does not turn this on.

**Device-level hooks are installed on a device only if its physical device is
emulating.** An Intel or AMD device resolves the driver's own function. The
instance-level lookup cannot know which device a pointer will be used on, so
it stays hooked, and each hook forwards straight through for a device that is
not emulating. With `CORDIAL_ANDROID_TRACE` set every device is hooked so that
the passthroughs are traced.

## Controls

- `CORDIAL_NO_GPU_ETC2=1` leaves `vk_require_etc2` unset; use this to compare
  RADV's driver emulation with Cordial's fallback.
- `CORDIAL_NO_GPU_ETC_COMPUTE=1` disables Cordial's Vulkan compute-shader
  transcoder and forces the CPU path.
- `CORDIAL_FORCE_ETC_BC=1` leaves it unset too, because only Cordial makes BC.
  `CORDIAL_NO_ETC_BC=1` wins over it.
- `CORDIAL_NO_ETC_EMULATION=1` turns it off; the engine then sees `ETC1 0
  ETC2 0` on NVIDIA again.
- `CORDIAL_FORCE_ETC_EMULATION=1` turns it on for a driver that has ETC2
  natively, so that native and decoded output can be compared on one machine
  without NVIDIA hardware (the same family as `CORDIAL_FORCE_GPU_VENDOR`). It
  is named in `cordial-run --help` and set by no packaging script. If both are
  set, `NO` wins.

## ETC2 is re-encoded as BC where the driver has BC (2026-12-21, issue #292)

Decoding to RGBA8 costs 32 bits a texel for a texture Roblox sent at 4 (RGB)
or 8 (with alpha). Where the CPU path is in use and the device has
`textureCompressionBC`, which every desktop driver without ETC2 has, the six
ETC2 formats are now created as BC1 (RGB and punch-through alpha) or BC3
(full alpha), sRGB kept, and each uploaded block is decoded and re-encoded on
the way through. The blocks are the same size as the ETC2 ones, so the staging
layout and the image memory match what Roblox meant. EAC stays on its 16-bit
substitute: BC4 and BC5 would cut it from 11 bits to 8. `textureCompressionBC`
is switched on in `vkCreateDevice` if the engine did not ask for it.

Telling the engine the truth instead (BC yes, ETC2 no) was tried first and
does not help: Roblox then sends PNG and uncompressed KTX2, not BC
([comment on #292](https://github.com/luohoa97/cordial/issues/292#issuecomment-7891261792)).

The encoder is `bc_encode.rs`: principal axis, one least-squares refit, exact
tables for single-colour blocks. On 976 real ETC2 textures from a Phantom
Forces asset cache (400 Mtexels) the original scalar encoder scored 38.2 dB PSNR
against the ETC2 decode overall, 41.1 median, 32.0 at the 5th percentile, and
cost 11.5 ns a texel single-threaded including the decode, against 3.7 for the
decode alone. On x86-64 with AVX2 and FMA, opaque four-colour blocks now use a
runtime-dispatched AVX2+FMA path (`bc1_opaque_avx2`), and `bc4` replaces its 16
per-block integer divisions with a bit-exact fixed-point reciprocal table. On
1,854 real ETC2 textures (600 Mtexels) from a Roblox asset cache on one thread
of a Ryzen 5 7600 (x86-64 baseline build), RGB8 to BC1 dropped from 11.24 to
4.98 ns/texel (PSNR 37.96 to 37.96 dB) and RGBA8 to BC3 from 11.17 to
5.32 ns/texel (PSNR 37.89 to 37.89 dB, worst texture -0.006 dB, alpha blocks
identical). On synthetic 1024x1024 random-block surfaces on a Ryzen 7 6800H
(single thread, release build), `transcode_region` dropped from 23.2 to
9.5 ns/texel for RGB8 (24.35 to 9.97 ms per surface), 21.4 to 12.5 ns/texel for
RGB8A1 (22.42 to 13.10 ms) and 29.4 to 13.2 ns/texel for RGBA8 (30.86 to
13.86 ms). The `DecodePool` parallel threshold for BC jobs is 128x128 (down
from 256x256, because BC re-encoding is heavier per texel than RGBA8 decoding).

Measured in the same session on an RX 6800 XT with the CPU path forced
(`CORDIAL_NO_GPU_ETC2=1`), Phantom Forces main menu, 120 to 150 s after the
join, engine VRAM from `fdinfo`:

| | Runs | Peak VRAM |
|---|---|---|
| BC | 4 | 314, 315, 326, 335 MiB |
| RGBA8 (`CORDIAL_NO_ETC_BC=1`) | 3 | 375, 392, 422 MiB |
| RADV `vk_require_etc2` | 2 | 371, 456 MiB |

One more run of each CPU arm in Free Camera, with the map loaded: 318 MiB as
BC, 335 MiB as RGBA8. Phantom Forces picks a map per server, so whole-process
VRAM is confounded by which one loaded; the exact figure is the client's own
count. The most any join reached was 130 MiB of ETC2 as RGBA8, held in 17 MiB
as BC. Phantom Forces is mostly flat colours, so a place with more texture
detail will gain more, and none has been measured.

At the first 64 MiB-of-RGBA8 mark the ETC2 images held 8 to 9 MiB as BC.
Converting them took 54 to 89 ms for 21 to 27 Mtexels, against 28 to 55 ms
for 27 to 36 Mtexels decoded to RGBA8: about twice the CPU time.

**BC is automatic only below 7 GiB of device-local memory.** Twice the CPU
time while textures load buys nothing on a card with memory to spare, and the
CPU path is already this project's main source of stutter. The cards it is
for are 2 to 6 GB; an 8 GB card reports a heap a little under 8 GiB and stays
on RGBA8. An unknown size counts as small. `CORDIAL_FORCE_ETC_BC=1` and
`CORDIAL_NO_ETC_BC=1` override it, `NO` winning, like the emulation switches.
The client logs which one is in use and why (`ETC2 textures are decoded to
RGBA8 (16368 MiB of video memory, BC below 7168 MiB)` on the RX 6800 XT), and
logs the live emulated texture size each time it passes another 64 MiB of
RGBA8. The 7 GiB line is a judgement, not a measurement: no card under it has
run this code.

**AMD keeps RADV's own emulation by default.** It holds both the ETC2 data
and a decoded copy, so BC would save more there, but it decodes on the GPU and
the 2026-12-19 stutter measurements found the CPU path stutters more.
`CORDIAL_FORCE_ETC_BC=1` selects the BC path instead, see
[below](#bc-on-amd-is-one-switch-and-not-the-default-2027-01-01-issue-724).

## The decoder paints from a palette (2026-12-27, issue #531)

Each colour block's four or eight colours are clamped once and then looked up
per texel, and planar blocks are stepped in four `i16` lanes the compiler can
vectorise. No intrinsics. The idea of the palette is from mocktail's pull
request 255; its speed was not compared with this one. EAC was left alone: a
palette there measured no gain.

`decode_region`, one thread of a Ryzen 5 7600, x86-64 baseline build as the
packages ship, on 8 to 9 Mtexels from that Phantom Forces cache, median
of 24 alternating rounds, ns a texel:

| | Before | After |
|---|---|---|
| RGB8 | 4.29 | 1.87 |
| RGBA8 | 4.54 | 2.87 |
| RGB8A1, random blocks | 8.18 | 1.96 |

`transcode_region`, the BC path, gains only about 1.2 times, because the encoder
is most of its cost. A `target-cpu=native` build gains about the same, so the
11.5 and 3.7 ns quoted above are now lower. The output is unchanged: the same
bytes as the old decoder on all 7,805 textures of that cache (decoded and
re-encoded), on 20 million random blocks in each of the seven formats and on
every value of the four header bytes of an RGB8 and RGB8A1 block. NVIDIA, which
is what this path is for, was not measured, and no stutter was measured.

Those RGB textures are 12% individual, 39% differential, 13% T, 6% H and 30%
planar blocks, so no mode is rare enough to leave slow.

## A card that runs out of video memory gets BC from then on (2026-12-26, issue #535)

Where Cordial converts the textures, it now sees the engine's
`vkAllocateMemory` and hands its answer on unchanged. A refusal for video memory
(`VK_ERROR_OUT_OF_DEVICE_MEMORY` on a type in the largest device-local heap, so
neither system memory nor the 256 MiB BAR window) is said once in the log. Where
BC would change anything, so the driver has it and the device is not on it
already, the card's `vendor:device` is written to
`$XDG_DATA_HOME/cordial/video-memory-ran-out`, and from the next start that card
is given BC whatever its size. Deleting the file forgets, and
`CORDIAL_NO_ETC_BC=1` overrides it. Nothing expires it: a card that ran out once
is likely to again, and a timer would be guessing at when it will not. One card
is held, so two cards that both run out in turn overwrite each other.

**Nothing is freed and tried again.** The only memory Cordial could give up is
its spare staging chunks, at most 64 MiB, and staging prefers host-cached memory
that is not device-local (`select_staging_memory_type`). On an RX 6800 XT it is
in the system heap, so freeing it returns no video memory, and NVIDIA offers the
same kind of type (`INFERRED`). It could have helped an integrated GPU, where
both share one heap, which is not the case this is for.

No card has run out under this code. In a signed-out client on an RX 6800 XT
with `CORDIAL_NO_GPU_ETC2=1` and one allocation refused on purpose (the 40th of
video memory, 2026-12-27), Roblox stopped with `RBXCRASH: OutOfMemoryGraphics`;
the card was already written by then, and the next start used BC.

## BC on AMD is one switch, and not the default (2027-01-01, issue #724)

`CORDIAL_FORCE_ETC_BC=1` did nothing on AMD by itself: RADV had been asked for
ETC2, so Cordial had nothing to convert. It now also leaves `vk_require_etc2`
unset. Cards that read ETC2 natively (Stoney, Vega 10, Raven and Raven 2 in
Mesa's `has_etc_support`) are unaffected either way.

What RADV 26.3.3 asks for per 1024x1024 texture with all its mips: 6208 KiB for
emulated ETC2 RGB against 704 KiB for BC1, and 6912 against 1408 KiB with alpha
(BC3). RGBA8 alone is 5504 KiB.

In-game on an RX 6800 XT and Ryzen 5 7600, same build, alternating order, peak
video and system memory of the client's GPU allocations together (on an
integrated GPU they are the same memory):

| | Pairs | Driver, MiB | BC, MiB |
|---|---|---|---|
| The Mystery of Duvall Drive, 2 cores | 3 | 885, 879, 888 | 545, 519, 538 |
| The same, all cores | 2 | 876, 855 | 533, 533 |
| Phantom Forces menu, 2 cores | 2 | 351, 335 | 277, 261 |

"2 cores" is the client held to two cores and four threads, with
`override_vram_size=3072` so that RADV reports a 3 GiB card. On it, Duvall Drive
ran at 196, 178 and 195 fps with the driver and 182, 178 and 186 with BC, p99 9.2
to 9.6 against 9.0 to 9.2 ms. Converting 300 to 420 Mtexels took 0.8 to 1.0 s in
all, 0.4 s with all cores. Frames over 50 ms in a whole run, nearly all while
loading: 14, 10 and 13 against 15, 19 and 16, so BC may add a few. Five of the
seven BC runs had at least one that was mostly conversion, 50 to 101 ms long;
no driver run did. Another Roblox client was running throughout, in both arms.

**The default stays with the driver.** This shows the memory saving, not that a
small AMD machine is better off. The simulation has a fast card, fast memory and
fast cores. It does not show what conversion costs a slow processor that shares
power and memory bandwidth with its GPU, what the driver's own decoding costs a
slow GPU, or what happens when memory really runs out, since nothing enforces the
3 GiB. No integrated GPU, Steam Deck or small card has run it.

A default chosen by size would also need more than the 7 GiB line. RADV reports
two thirds of video plus shared memory as video memory on an integrated GPU, so
one with 32 GB of RAM lands above that line (`INFERRED` from Mesa's source).

## GPU compute transcoding on emulated devices (2027-01-02)

Where Cordial emulates ETC2/EAC, `gpu.rs` compiles a Vulkan 1.0 compute shader
(`etc_transcode.comp` -> `etc_transcode.spv`, compiled with `glslc` from
`shaderc 2026.5` / `spirv-tools 1:1.4.370.0` using
`glslc --target-env=vulkan1.0 -O`) that decodes all seven ETC2/EAC formats to
RGBA8/R16/RG16 and re-encodes the three ETC2 formats directly to BC1/BC3
buffer-to-buffer on the GPU inside the engine's `vkCmdCopyBufferToImage(2)`
command buffer.

- `vkCreateBuffer` adds `VK_BUFFER_USAGE_STORAGE_BUFFER_BIT` to `TRANSFER_SRC`
  buffers (retrying unmodified if the driver rejects the extra flag, and
  leaving buffers with a `VkBufferUsageFlags2CreateInfo` `pNext` untouched) and
  `vkCreateCommandPool` records each pool's queue family.
  `vkGetDeviceBufferMemoryRequirements` is not hooked; the engine was not seen
  to use it.
- Eligible uploads run in one batched compute pass (one pre-barrier on the
  source buffer, cached `(src, scratch)` descriptor sets from pooled
  `VkDescriptorPool`s, 48 bytes of push constants, one post-barrier on pooled
  `DEVICE_LOCAL` scratch chunks) followed by `vkCmdCopyBufferToImage` into the
  substitute image.
- **Bound-state trade-off:** recording the dispatch overwrites the command
  buffer's compute pipeline binding, compute descriptor set 0 (and disturbs any
  higher compute descriptor sets bound under an incompatible pipeline layout),
  and 48 bytes of push constants. Because Vulkan shares push-constant storage
  across graphics and compute bind points unless pipeline layouts are
  compatible, any push constants the engine wrote before an upload may be
  undefined afterwards. Checked under `VK_LAYER_KHRONOS_validation` with
  `VK_LAYER_VALIDATE_SYNC=1` on both RTX 3060 (driver 620.85.02) and AMD Radeon
  680M (RADV, Mesa 26.3.3, with `CORDIAL_NO_GPU_ETC2=1 CORDIAL_FORCE_ETC_BC=1`):
  zero validation errors or sync hazards in all 26 `etc_emulation` tests
  (including batched 2-mip `try_dispatch_regions` into a `VkImage`), and zero
  new validation or sync messages on live Roblox `2.751.0.1608` compared to a
  `CORDIAL_NO_GPU_ETC_COMPUTE=1` control run.
- **Scratch in video memory:** each active command buffer with GPU uploads
  holds at least a 2 MiB `DEVICE_LOCAL` chunk until the command buffer or its
  pool is reset (pooled chunks capped at 16 MiB), whereas the CPU path stages
  in host memory. If a scratch or descriptor allocation fails, Cordial logs a
  trace line and falls back to the CPU path.
- Because the compute shader runs on the GPU after `vkQueueSubmit`, late host
  writes between recording and submit are seen automatically without CPU
  readback or `check_pending` re-hashing (`LIVE_PENDING` skips `check_pending`
  when all uploads ran on the GPU).
- Any transfer-only command pool, buffer over Vulkan 1.0's guaranteed 128 MiB
  `maxStorageBufferRange`, odd-width `EAC_R11`/`EAC_R11Signed` mip, unaligned
  offset, or `CORDIAL_NO_GPU_ETC_COMPUTE=1` falls back to the CPU path.

Measured on an NVIDIA GeForce RTX 3060 Laptop GPU (driver 620.85.02) and Ryzen
7 6800H (8 threads AVX2+FMA):

- Standalone 1024x1024 transcode (20 iterations, host-visible buffers with
  `vkQueueWaitIdle` each iteration):
  - `RGB8 -> BC1`: 249.1 us (0.238 ns/texel) GPU vs 1631.5 us (1.556 ns/texel)
    CPU MT (6.5x).
  - `RGBA8 -> BC3`: 412.6 us (0.393 ns/texel) GPU vs 1629.8 us (1.554 ns/texel)
    CPU MT (4.0x).
- Live Roblox `2.751.0.1608` (The Strongest Battlegrounds, 6 GiB BC path):
  106.8 Mtexels converted (106.8 M on GPU, 0 ms CPU), against 516 ms CPU at
  129.3 Mtexels on the AVX2 CPU path in an earlier session of the same game.

## Failure behaviour

If the engine was told ETC2 works and the state to serve it is missing, Cordial
fails by name rather than handing the driver a raw ETC format. A `vkCreateImage`
with an ETC2/EAC format on a device that is emulating but has no emulation
state (the host calls staging needs could not be resolved, or a second device
replaced the first) returns `VK_ERROR_FORMAT_NOT_SUPPORTED` and counts into
`ETC_UNHANDLED`. `CORDIAL_COUNT_GL=1` prints that counter, and a non-zero value
after joining a game is the thing to report.

A `VkPhysicalDeviceFeatures2` that is not the first node of the
`vkCreateDevice` chain cannot be copied, because the nodes ahead of it are
structures this code has no reason to size. Its one feature word is cleared in
place for the duration of the call and restored when the call returns. The
alternative, passing the feature through, is a driver that lacks it refusing to
create the device and a client that never starts.

## What is deliberately not handled

- `vkCmdBlitImage*` on an emulated image, `vkCmdCopyImageToBuffer*` from one,
  copies of an emulated image to a differently formatted one, and 3D copies
  are refused or counted rather than translated. The engine was not seen to
  make them, and `ETC_UNHANDLED` says so if that changes.
- An ETC2 format inside a `VkImageFormatListCreateInfo` is forwarded
  unchanged and counted.
- `check_pending` still decodes at submit with the shared state lock held, and
  `emulate_copy` decodes at record under it. Neither has been shown to cost a
  frame; both are known and not measured.

## Not an ADR-001 matter

Nothing here reads or writes the engine's memory or code. It is the same kind
of thing ADR-042 describes: the engine calls a function pointer Cordial handed
it, and Cordial answers at that boundary. What changed is that the answer is no
longer a pass-through, which ADR-042 said it would not be until the measurement
justified it.

## Provenance of the decoder

`etc_decode.rs` implements the ETC2 and EAC block formats as written in the
Khronos Data Format Specification (the "ETC2 Compressed Texture Image Formats"
section). It adds no third-party decoder to the dependency tree. The
intensity, distance and EAC modifier tables were read against the
specification by the reviewer from memory and not diffed against the
document. The test vectors in its `VECTORS` table, one per block mode, carry an
expected output that the test describes as produced by an independent decoder;
which decoder that was and how the vectors were generated has not been recorded
in the pull request, and is for the author to add here. Until it is, "matches
the specification" rests on the tables and the vectors agreeing with each
other, and has not been checked against real hardware output. Intel with
`CORDIAL_FORCE_ETC_EMULATION=1` against native decoding is the first such
check available without NVIDIA.

## Not yet established

- Which memory type the engine uploads from on NVIDIA, and the copy time of a
  game join there. `INFERRED` to be uncached as on RADV.
- That real NVIDIA output looks right: a before and after of the plastic
  detail texture on the RTX 5070, and `CORDIAL_COUNT_GL=1` after joining a
  game with `ETC_UNHANDLED` in it, are the author's to supply.
- Staging memory for a real join. Each command buffer that uploads ETC data
  holds at least one 8 MiB staging chunk until it is reset or freed; the peak
  across a join has not been measured.
- Compatibility with a driver that lacks ETC2 and is not NVIDIA's. The code
  does not depend on the vendor, and no such driver has run it.

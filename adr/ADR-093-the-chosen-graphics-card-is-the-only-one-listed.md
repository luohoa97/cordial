---
title: "ADR-093: The chosen graphics card is the only one Roblox is shown"
---
**Status:** accepted
**Date:** 2026-12-27
**Issue:** #536
**Related:** [ADR-001](/adr/ADR-001-in-process-hooking), [ADR-042](/adr/ADR-042-texture-format-query-observability), [ADR-071](https://github.com/luohoa97/cordial/blob/main/docs/adr/ADR-071-settings-that-every-runtime-gets.md)
**User page:** [`docs/settings.md`](/settings)

## Context

A PC with two cards, such as many laptops, had no setting for which one Roblox uses. `MESA_VK_DEVICE_SELECT`, which other launchers set, only reorders the list (ADR-042), needs Mesa's layer, cannot tell two identical cards apart and means nothing to NVIDIA's driver.

## Decision

1. **Settings → General → Graphics → Graphics card**, shown only when Vulkan lists more than one card that is not a CPU renderer. Vulkan is asked only when sysfs has a second display adapter. **Automatic** is the default and sets nothing.
2. **The card is stored as `vendor:device@PCI address`**, never as a position in a list, and passed as `CORDIAL_GPU`. The address tells two identical cards apart; without a match, a model present exactly once is still that card.
3. **Vulkan: the engine's `vkEnumeratePhysicalDevices` answers with that card alone.** This is Cordial's own answer at the import boundary, so nothing in the engine is patched (ADR-001). A card that is not listed leaves the driver's answer as it was, and the log says so. The list is never emptied.
4. **OpenGL ES has no list to filter**, so `cordial-run` sets `DRI_PRIME`, or `__NV_PRIME_RENDER_OFFLOAD` for NVIDIA's driver.
5. **The user's own variables win**: `CORDIAL_GPU`, `DRI_PRIME`, `MESA_VK_DEVICE_SELECT`, `MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE`, `__NV_PRIME_RENDER_OFFLOAD`, `__VK_LAYER_NV_optimus`, `VK_DRIVER_FILES`, `VK_ICD_FILENAMES`, `VK_LOADER_DRIVERS_SELECT`.
6. **Not in VR**, where the headset's runtime picks the card. Not in Cordial (rosemary) yet.

## Limits

- A card Roblox refuses for Vulkan is not swapped for another one: the engine takes OpenGL ES.
- The driver variable applies to the whole client process, so Cordial's own window and web windows are probably drawn on the chosen card too (`INFERRED`).
- No Cordial window reads the engine's images: the engine presents its own surface through the driver, which is what has to copy to the compositor's card, as it does under `DRI_PRIME` or `prime-run`. It has not been run on two cards here (`INFERRED`).
- A driver without `VK_EXT_pci_bus_info` reports no address, so two identical cards on it cannot be told apart and Automatic is used.
- `vkEnumeratePhysicalDeviceGroups` is not filtered. Roblox has not been seen to use it.

## Measured

RX 6800 XT, Mesa 26.3.3, Roblox 2.749.0.1427, signed out, hidden KWin, 2026-12-27. Mesa's software renderer was added as a second Vulkan device with `VK_ADD_DRIVER_FILES`.

| `CORDIAL_GPU` | What the log showed |
|---|---|
| unset (control) | the engine's device is the RX 6800 XT, no filter line |
| `1002:73bf@0000:03:00.0` | `showing Roblox only` the RX 6800 XT, `one of 2 Vulkan lists` |
| `10005:0000` | `showing Roblox only` llvmpipe, `one of 2`; the engine skips it as emulated and draws the landing page with OpenGL ES |
| `10de:2882@0000:01:00.0` (absent) | `not among the 2 Vulkan lists, so Automatic is used`; the RX 6800 XT |

With `DRI_PRIME` or `VK_DRIVER_FILES` set, the log says the choice is not applied. Two real cards, NVIDIA's driver and the Flatpak have not been tried.

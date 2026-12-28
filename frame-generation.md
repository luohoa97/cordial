---
title: "Frame generation"
description: "Optional third-party frame generation for people who want to try it: lsfg-vk, afmf-linux and NVIDIA Smooth Motion. Untested with Cordial."
icon: "film"
---
Frame generation puts invented frames between the ones the game draws, so motion looks smoother. The game itself does not run any faster. Cordial has no frame generation of its own and bundles none of the tools below.

<Warning>

**None of this has been tested with Cordial.** The steps come from each tool's own documentation and from reading Cordial's source, so treat them as **INFERRED**. You may get no extra frames, broken pictures or a crash.

</Warning>

Before you try it:

- **It adds input lag.** A real frame is held back so that an invented one can be shown first. That matters in anything where you aim or time jumps.
- **It can make a weak graphics card worse**, because making the frames costs GPU time. If the game is slow, lower [Render scale](/settings#render-scale) first.
- **The Roblox ban risk is unknown, not zero.** Each tool is third-party code loaded into the game's process. We know of no statement from Roblox either way. Do not try it on an account you would be upset to lose.
- **It needs Vulkan.** These tools do nothing when Roblox is drawing with OpenGL ES. Leave **Settings → General → Graphics → Renderer** on **Automatic** or **Vulkan**.

The instructions are for Cordial (android). Set variables in **Settings → General → Launch command → Environment variables** ([how that row works](/launch-wrapper)); they apply at the next launch. They reach the whole game process, so Cordial's own title bar and web windows may be affected too (INFERRED).

Use one tool at a time.

| Tool | Graphics card | Cost | Flatpak Cordial |
|---|---|---|---|
| [lsfg-vk](#lsfg-vk) | Any with a Vulkan driver, according to the project | Needs Lossless Scaling, paid | Has a Flathub extension |
| [afmf-linux](#afmf-linux) | Developed on AMD | Free | No package |
| [NVIDIA Smooth Motion](#nvidia-smooth-motion) | GeForce RTX 40 series and newer | In the NVIDIA driver | Not known |

## lsfg-vk

[lsfg-vk](https://lsfg-vk.dev) runs the frame generation of [Lossless Scaling](https://store.steampowered.com/app/993090/Lossless_Scaling/) on Linux. You must own Lossless Scaling on Steam (CA$8.99 before discounts, checked December 2026) and install it with its `lsfg-vk` branch selected.

lsfg-vk is licensed [CC BY-NC-ND 4.0](https://creativecommons.org/licenses/by-nc-nd/4.0/): no commercial use, and no sharing of modified versions. That is as of version 2.1.0; check the current licence.

1. Install it by following [its installation guide](https://lsfg-vk.dev/docs/installation/). For the Flatpak build of Cordial, you also need the layer inside the sandbox:

   ```bash
   flatpak install flathub org.freedesktop.Platform.VulkanLayer.lsfgvk//25.08
   ```

2. Flatpak only: let Cordial read lsfg-vk's config and your Lossless Scaling files, as [the Flatpak guide](https://lsfg-vk.dev/docs/installation/flatpak/) describes. This widens Cordial's sandbox. Change the second path if your Steam library is somewhere else.

   ```bash
   mkdir -p ~/.config/lsfg-vk
   flatpak override --user --filesystem="$HOME/.config/lsfg-vk:rw" io.github.luohoa97.Cordial
   flatpak override --user --filesystem="$HOME/.local/share/Steam/steamapps/common:ro" io.github.luohoa97.Cordial
   flatpak override --user --env=LSFGVK_CONFIG="$HOME/.config/lsfg-vk/conf.toml" io.github.luohoa97.Cordial
   ```

3. Create a profile, with `lsfg-vk-ui` or by editing the config ([getting started](https://lsfg-vk.dev/docs/getting-started/)). Start with a multiplier of 2.
4. In Cordial's **Environment variables**, add `LSFGVK_PROFILE="your profile name"`.

To turn it off, remove the variable. `DISABLE_LSFGVK=1` keeps the layer out altogether.

## afmf-linux

[afmf-linux](https://github.com/serialexperimentslainnnn/afmf-linux) is an MIT-licensed Vulkan layer that makes one extra frame between each pair. It is very new (the repository dates from September 2026) and written by one person. Its author tested it on AMD RX 9070 XT and RX 7800 XT cards; RX 6000 series and Intel cards are untested.

Build and install it on the host as [its README](https://github.com/serialexperimentslainnnn/afmf-linux#readme) describes, then add `AFMF_ENABLE=1` to **Environment variables**. It does not document a Flatpak build, and a layer installed on the host is not visible to Flatpak Cordial.

Do not combine it with lsfg-vk: its README says that hung the picture on the author's system.

## NVIDIA Smooth Motion

Smooth Motion is part of NVIDIA's proprietary driver, for [GeForce RTX 40 series and newer](https://download.nvidia.com/XFree86/Linux-x86_64/595.84/README/nvpresent.html). Add `NVPRESENT_ENABLE_SMOOTH_MOTION=1` to **Environment variables**. Whether it works inside the Flatpak has not been checked.

If it seems to do nothing, add `NVPRESENT_LOG_LEVEL=4` and start the game from a terminal to see the driver's messages. See [Cordial on NVIDIA](/nvidia) for everything else.

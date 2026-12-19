# Roadmap

What is shipped, what is next, and what is planned or optional. It mirrors the
"Roadmap / help wanted" issue (#243), which is the live copy; if they differ, the
issue is newer. Pick an item, say so on its issue, and open a pull request after
reading [CONTRIBUTING.md](../CONTRIBUTING.md).

Rosemary issues live in [luohoa97/rosemary](https://github.com/luohoa97/rosemary).

## Shipped

- Cordial (rosemary): the macOS client in a libadwaita window, downloaded and
  verified from the fork's releases ([ADR-066](adr/ADR-066-cordial-rosemary-runtime.md),
  [ADR-068](adr/ADR-068-cordial-downloads-rosemary.md)).
- Settings reach every runtime through one path ([ADR-071](adr/ADR-071-settings-apply-to-the-runtime-through-one-path.md)).
- A per-game session wrapper owns the plugin host ([ADR-070](adr/ADR-070-a-session-wrapper-owns-the-game-not-the-launcher-window.md)).
- No audio device picker and no recorder in the Android runtime ([ADR-072](adr/ADR-072-no-audio-picker-and-no-recorder.md)).

## Next

- [#238](https://github.com/luohoa97/cordial/issues/238) Land or close the split of #169 (#233 to #237).
- [rosemary#20](https://github.com/luohoa97/rosemary/issues/20) Frame-time spikes. On one Intel iGPU it holds 60 fps like Android ([numbers](cordial-rosemary.md#performance)); other hardware is unmeasured.
- [#241](https://github.com/luohoa97/cordial/issues/241) Super+H leaks a Left-GUI key press before minimising.
- [#239](https://github.com/luohoa97/cordial/issues/239) Host audio devices in Roblox's in-game picker.
- [#242](https://github.com/luohoa97/cordial/issues/242) AUR publishing off personal keys, and the checksums workflow setting.
- [rosemary#22](https://github.com/luohoa97/rosemary/issues/22) Signed fork releases while GitHub Actions is off.
- [#240](https://github.com/luohoa97/cordial/issues/240) Throttle-state trace line (good first issue).
- [rosemary#17](https://github.com/luohoa97/rosemary/issues/17) Shrink-drag overhang.
- [rosemary#21](https://github.com/luohoa97/rosemary/issues/21) aarch64 Rosemary build.
- [rosemary#19](https://github.com/luohoa97/rosemary/issues/19) Pipeline libraries or shader objects without extended dynamic state.
- Older open bugs: [#189](https://github.com/luohoa97/cordial/issues/189),
  [#174](https://github.com/luohoa97/cordial/issues/174),
  [#172](https://github.com/luohoa97/cordial/issues/172),
  [#171](https://github.com/luohoa97/cordial/issues/171),
  [#170](https://github.com/luohoa97/cordial/issues/170),
  [#163](https://github.com/luohoa97/cordial/issues/163),
  [#162](https://github.com/luohoa97/cordial/issues/162).

## Planned, optional

- [rosemary#18](https://github.com/luohoa97/rosemary/issues/18) Opt-in pipeline-state sharing through a Cloudflare
  Worker and R2, merged per Roblox version and downloaded by Cordial. Not
  started and not for now. Owned by LimesKey. The first step when building starts
  is access to the Cloudflare account, and whether hosting shader-derived data is
  acceptable has to be decided before anything is built.
- [rosemary#26](https://github.com/luohoa97/rosemary/issues/26) Profile the
  Metal-to-Vulkan call layer on a high-end PC with vsync off (the client's own
  cap is 240 fps). If it is the bottleneck, batch a frame's translated calls and
  submit them from a worker thread, DXVK-style, and skip redundant state. Low
  priority, behind rosemary#20. Owned by the community or LimesKey.

## Ideas, inspired by Nightcap

Written up in our own words after looking at what
[Nightcap](https://github.com/CoderDayton/nightcap) (Apache-2.0) does for its
users; nothing is copied from it. Owned by the community or LimesKey.

- [#250](https://github.com/luohoa97/cordial/issues/250) FastFlags editor v2: descriptions, disable without deleting, presets, a text mode that refuses invalid JSON (good first issue).
- [#251](https://github.com/luohoa97/cordial/issues/251) Plugin settings pages with full UI components under a plugin-name frame, safe because every outbound channel (network, Roblox API, Discord RPC text, writes outside the plugin folder, plugin-to-plugin messages) needs a permission granted at install. Replaces the old split with the preview-slot issue.
- [#255](https://github.com/luohoa97/cordial/issues/255) Discord Rich Presence plugin: custom text, buttons, per-game templates, live preview. Builds on #251.
- [#253](https://github.com/luohoa97/cordial/issues/253) A Settings control for where the session is stored. The keyring is already the default; what is missing is the control.
- [#254](https://github.com/luohoa97/cordial/issues/254) Paste-a-link join box, and an opt-in preferred region (good first issue).
- [#259](https://github.com/luohoa97/cordial/issues/259) Launch wrapper (`gamemoderun`, `prime-run`, `obs-gamecapture`) and custom environment variables, applied for every runtime.

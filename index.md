---
title: "Cordial"
description: "A Roblox launcher for Linux with two backends: Roblox's Android client, run natively, and the macOS client through Rosemary."
---
Cordial is a Roblox launcher for Linux with two backends. **Cordial (android)**
loads Roblox's official Android client directly, with no Android emulator or
container. **Cordial (rosemary)** runs Roblox's macOS client through Rosemary
([how](/cordial-rosemary)); it is experimental, opt-in and x86-64 only. Both
share one window, one set of settings and one plugin system. Cordial is experimental, and Roblox does not
support third-party clients, so test it with an account you would not mind
losing.

Installing it is covered in the
[README](https://github.com/luohoa97/cordial#install) and in
[Installing Cordial](/install). These pages cover what you can change once it
runs, and how to build on it.

<Columns cols={2}>
  <Card title="Plugins" href="/plugins-overview">
    Small programs that add features to Cordial, such as Discord status or FastFlag presets.
  </Card>
  <Card title="Asset overrides" href="/asset-overrides">
    Replace the app's own textures, fonts and interface images, without modifying any files.
  </Card>
  <Card title="Writing a plugin" href="/plugin-development">
    From an empty folder to a working plugin, and the full API reference.
  </Card>
  <Card title="Releases" href="/releases/v0.23.2">
    What each version changed, and what is still broken in it.
  </Card>
</Columns>

Questions, bug reports in progress, or plugins to share: join the
[Discord](https://discord.gg/qJzU3Xfr9b). Bugs and feature requests go on
[GitHub](https://github.com/luohoa97/cordial/issues).

# Cordial

<!-- description: A Roblox launcher for Linux with two backends: Roblox's Android client, run natively, and the macOS client through Rosemary. -->

Cordial is a Roblox launcher for Linux with two backends. **Cordial (android)**
loads Roblox's official Android client directly, with no Android emulator or
container. **Cordial (rosemary)** runs Roblox's macOS client through Rosemary
([how](cordial-rosemary.md)); it is experimental, opt-in and x86-64 only. Both
share one launcher, one set of settings and one plugin system. In the launcher you
can [search for a game and join it](join-box.md), or paste a link.

Cordial is experimental, and Roblox does not support third-party clients, so use
an account you would not mind losing. [Status](status.md) lists what works and
what is broken.

To install it, see [Installing Cordial](install.md). The other pages cover what you
can change once it runs, and how to build on it.

<!-- cards -->
- [Join a game from the launcher](join-box.md): Search by name, paste a link or a place ID, or go back to a game you played.
- [Settings and profiles](settings.md): Mouse acceleration, games in the background, and one profile per account.
- [Plugins](plugins-overview.md): Small programs that add features to Cordial, such as Discord status or FastFlag presets.
- [Asset overrides](asset-overrides.md): Replace the app's own textures, fonts and interface images, without modifying any files.
- [Writing a plugin](plugin-development.md): From an empty folder to a working plugin, and the full API reference.
- [Releases](releases/v0.37.2.md): What each version changed, and what is still broken in it.
<!-- /cards -->

Questions, bug reports in progress, or plugins to share: join the
[Discord](https://discord.gg/qJzU3Xfr9b). Bugs and feature requests go on
[GitHub](https://github.com/luohoa97/cordial/issues).

# Handoff

State of the repository when maintenance passed to
[@LimesKey](https://github.com/LimesKey) on 2026-12-18. Latest release is
`v0.34.2`. Nothing below was verified by running the client; the labels come
from titles, diff size, mergeability and what the git history already contains.
Read a pull request before you trust its label.

Labels:

- **easy merge**: small, mergeable, one concern. Still needs a read and a run.
- **needs work**: real, but too large, overlapping, failing CI, or missing detail.
- **stale**: no activity since before 2026-11-18, or too vague to act on.
- **close**: already fixed in a release, or superseded.

## Start here

1. #173 and #165 were merged on 2026-12-18 after a read of the diffs, with no CI and no run. #166 and #149 change runtime behaviour and need a run first.
2. Close the ones the releases already answered: PRs #159, #136, #142 and the
   `AImageReader` / `AMediaCodec` load failures listed below.
3. Pick between #168 and #137, which both fix the cold-start place link (#151).
4. Turn on branch protection for `main`. It has none.
5. Read the repository settings notes in the last section.

## Pull requests

| # | Label | Note |
|---|---|---|
| 166 | needs work | Wayland: lock the canvas subsurface on Hyprland 0.57+. Flips the default for all Hyprland users, so 0.56 and earlier need `CORDIAL_POINTER_LOCK_SURFACE=toplevel`. Not compiled or run. |
| 149 | needs work | Keep the engine's numbers in the C locale. Changes `setlocale` and disables GTK's; run it on a decimal-comma locale and check text entry. |
| 169 | needs work | RADV ETC2, fallback and input paths, GTK Inspector off. 17 files, several unrelated changes in one. Ask for a split. |
| 168 | needs work | Join a cold-start place link after the sign-in lands (#151). +253 lines. Overlaps #137. |
| 155 | needs work | Cairo on NVIDIA, C numerics. 9 files; the numerics part overlaps #149. |
| 124 | needs work | Gamepad buttons stick (#162). +305 lines in two files; read before merging. |
| 120 | needs work | AUR `cordial-bin` source filename. The `test (aarch64)` check failed; not checked whether it is related. |
| 148 | stale | Harness: choose a headless compositor instead of assuming sway. 12 files, last touched 2026-11-10. |
| 146 | stale | Build: use ccache and sccache when installed. 9 files, 2026-11-10. |
| 145 | stale | Wayland: hold the late post until the home page is interactive. 2026-11-10. |
| 144 | stale | Wayland: render at the output's physical resolution (HiDPI). 12 files, 2026-11-10. |
| 137 | stale | Join from Play and `--place-id` when signed in. Overlaps #168; 2026-11-05. |
| 159 | close | Answers `AMediaCodec_createCodecByName`. Already shipped in `v0.34.2`. |
| 136 | close | Answers the `AImageReader` imports. Already shipped in `v0.34.1`; also conflicts. |
| 142 | close | "superpatch" libmediandk plus Rust 2024. 76 files, conflicts, overlaps what shipped in 0.34.1 and 0.34.2. Ask for a rebase in pieces if the Rust 2024 part is wanted. |

## Issues

### Crashes and failures to launch

| # | Label | Note |
|---|---|---|
| 174 | needs work | SIGILL on Core 2 Quad: x86-64-v2 instructions not emulated by libbadcpu. New. |
| 172 | needs work | SIGSEGV at launch on 0.34.2: jump to null on `Main`, null deref on a worker. |
| 150 | needs work | SIGSEGV joining a server from the servers section. Wayland, NVIDIA, Vulkan. |
| 109 | needs work | Startup SIGSEGV on Arch with NVIDIA. 5 comments. |
| 63 | needs work | SIGSEGV after "engine initialised", seen 2 of 11 runs. Same family as 172, 109, 150. |
| 92 | needs work | Startup freeze on a signed-in profile. Gates 1.0 per the project notes. |
| 160 | stale | Exit code 1 crash. No logs given. |
| 143 | stale | "Stopped by the system (signal 11)" on launch. Opened by the issue bridge. |
| 141 | stale | "Stopped unexpectedly when trying to open." Opened by the issue bridge. |
| 88 | stale | Cordial does not start. 4 comments, 2026-10-15. |
| 85 | stale | Nothing happens on a Switch, then a crash log. 10 comments, 2026-10-15. |
| 38 | needs work | Window never appears on COSMIC, KWin, wlroots. 10 comments. |
| 164 | needs work | Black screen on CachyOS. No reply. |
| 153 | needs work | AppImage bundles an old libwayland; Vulkan breaks on Wayland 1.26. |
| 131 | close | Crashes at once after a Roblox update. Probably the `AImageReader` load failure fixed in 0.34.1; ask the reporter to confirm. |
| 130 | close | Launch bug after update. Same probable cause as 131. |
| 158 | close | "Updated Roblox and it no longer works." Same probable cause. |
| 140 | close | 2.746.0.1266 fails to launch. Fixed by `v0.34.1`, unconfirmed. |
| 139 | close | Titled "error", no detail. Same probable cause as 140. |
| 138 | close | 2.746.0.1266 missing `AImageReader` APIs. Fixed in `v0.34.1`. |
| 135 | close | Missing `AImageReader_delete`. Fixed in `v0.34.1`. 7 comments. |
| 133 | close | 2.746.0.1266 missing Android API symbols. Fixed in `v0.34.1`. |
| 132 | close | Missing `AImageReader_delete`. Duplicate of 135. |
| 157 | close | 2.748.0.1527 fails: `AMediaCodec_createCodecByName`. Fixed in `v0.34.2`. |

### Input

| # | Label | Note |
|---|---|---|
| 167 | needs work | X11: input events sit unread in xcb's queue, intermittent lag. |
| 162 | needs work | Gamepad A/Cross stays held. PR #124 probably fixes it. |
| 113 | needs work | Gamepad sticks not working properly. 6 comments. |
| 114 | needs work | Holding left click then right click stops the left. |
| 108 | stale | Cannot control the character in some situations. 2026-10-15. |
| 86 | needs work | Typed chat text not visible; R6 arms stay down. 4 comments. |
| 161 | stale | "Mouse dont work properly." No detail. |

### Rendering, performance, audio

| # | Label | Note |
|---|---|---|
| 170 | needs work | Home page thumbnails overlap after a resize right after launch. |
| 163 | needs work | Launcher UI very sluggish before Roblox starts. |
| 126 | stale | Unplayable after fullscreen more than once. |
| 122 | needs work | UI rendering glitches on Arch, 0.34.0. 7 comments. |
| 121 | stale | Constant stuttering and micro-freezes. |
| 98 | stale | Vulkan microstutters on KDE Wayland; Sober is smooth. |
| 94 | stale | Odd fonts in some games. 9 comments. |
| 112 | stale | ARM64 Chromebook: llvmpipe instead of Venus. |
| 152 | stale | Games think the device is a phone on aarch64. |
| 117 | stale | No background music in games. |
| 104 | stale | Sound problems (Portuguese). 3 comments. |

### Sign-in and web

| # | Label | Note |
|---|---|---|
| 151 | needs work | `--place-id` / `roblox://` link dropped on cold start. PR #168 targets it. |
| 156 | needs work | Problem logging in. 2 comments. |
| 83 | needs work | Security code / bot check blocks sign-in. 10 comments. |
| 129 | stale | Cannot launch through the web. |

### Requests and housekeeping

| # | Label | Note |
|---|---|---|
| 171 | needs work | Stop rendering or limit fps when minimised. |
| 154 | stale | VR does not work. No detail. |
| 128 | close | Asks for a dark mode inside Roblox. Not something Cordial controls. |
| 125 | needs work | Release musl-linked artifacts. |
| 118 | close | Titled "i dont know", no content. |
| 116 | stale | Allow several instances (PartyDeck). Profiles are locked per instance by design. |
| 115 | stale | Lower the frame-rate limits. |
| 101 | stale | Remove the 240 fps cap. 3 comments. |
| 55 | stale | Thin the FFI edge: validate, convert, delegate. Internal refactor. |

## Dependencies

Nothing was upgraded. Checked 2026-12-18.

- **Rust:** `cargo deny check advisories` reports one finding: `zvariant`
  5.13.1 and `zvariant_derive` are unmaintained (RUSTSEC-2026-0370). The fix is
  moving to `zbus` 6 or `zgvariant`; no safe in-place upgrade exists. No
  `deny.toml` is checked in, so this was run with defaults. `cargo update
  --dry-run` shows 123 lockfile entries that could move within their semver
  ranges, for example `zvariant_utils` 3.5.0 to 4.2.0.
- **Issue bridge (`tools/discord-bridge`):** `npm audit` reports 6 findings, 5
  high, all through `wrangler` (a direct dev dependency) and its `miniflare`,
  `sharp`, `undici` and `ws`. Upgrading `wrangler` from 4.128.0 to 4.176.0
  would likely clear them. `yaml` 2.9.0 has 2.9.1 available.
- **GitHub Actions:** now pinned to commit SHAs with the version in a comment.
  Dependabot is not configured for them, so they will not update on their own.
- GitHub's Dependabot alerts are disabled on the repository.

## Repository settings worth a look

These need an admin and were not changed.

- `main` has no branch protection.
- The `staging` environment has no protection rules and no secrets.
- Secret scanning and push protection are on. Dependabot alerts and security
  updates are off.
- `publish-arch-packaging.yml` reads `PACKAGING_REPO_TOKEN`, which is not set
  on the repository. That workflow will fail until it exists or the workflow
  is removed.

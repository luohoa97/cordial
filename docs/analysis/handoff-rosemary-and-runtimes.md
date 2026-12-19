# Handoff: Cordial (rosemary) and the runtime split

For the maintainer taking this over. Written 2026-12-18 against Cordial 0.35.3
and the fork at `rosemary: 0.5.19`. It lists what exists and what has never been
watched working; it is not a roadmap.

## Pieces

- **Cordial (android)**: the original runtime, `cordial-runtime`.
- **Cordial (rosemary)**: Roblox's macOS client under Rosemary. Crates
  `cordial-rosemary` (spawning), `cordial-update::mac` (Roblox's build) and
  `cordial-update::rosemary` (the fork's AppImage), plus `cordial-session`, the
  per-game wrapper that outlives the launcher (ADR-070).
- **Cordial (android VR)**: a row on the Version page; its build comes from a
  headset.
- **The fork**: `luohoa97/rosemary`, default branch `cordial`, a patch series on
  `microlift/rosemary`. `cordial-release.yml` builds the AppImages;
  `cordial-upstream-sync.yml` rebases weekly (Mondays 04:17 UTC), opening a PR
  when the rebase is clean and an issue naming the patch when it is not.

Settings reach every runtime through one path (ADR-071); a setting a runtime
cannot use is greyed out with the reason.

## What nobody has watched working

Everything in the 0.35.2 and 0.35.3 notes' "still broken" sections: quit on
leave, MangoHUD and vkBasalt under Rosemary, quitting the launcher mid game,
Discord presence beyond "started", the VR runtime on a headset, and the
Sign-in seeding from an Android profile into the macOS cookie jar (marked
INFERRED in `rosemary_login.rs`).

Not implemented for Cordial (rosemary): audio device choice, GameMode,
controllers, recording, mouse acceleration, join links, a shader cache warmed at
install. Test channels cannot be offered: Roblox answers 401 to anonymous
requests for them.

## Accounts and ownership

- `luohoa97/cordial` and `luohoa97/rosemary` are in the original author's
  account. Move both to the maintainer, or give admin, before relying on them.
  The Rosemary download is trusted because of who can publish the fork's
  releases (see `rosemary-sigstore-review.md`).
- No release builds of the fork run on the author's machines; CI does them.
- Fork commits carry no AI trailers; keep it that way.

## Rules worth keeping

Settings are defined once and apply to every runtime; runtimes share Android's
windows and dialogs rather than growing their own. Test only on a throwaway
Roblox account, one client at a time.

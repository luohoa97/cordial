# Handoff

State of the repository when maintenance passed to
[@LimesKey](https://github.com/LimesKey) on 2026-12-18. Latest release is
`v0.34.2`. Nothing below was verified by running the client.

## Start here

1. Read the Backlog notes below, then the open pull requests on GitHub.
2. The Cloudflare deploy token (scoped to one Cloudflare account, Workers only)
   and the Discord webhook (release announcements) stay in the repository on
   purpose. Anyone with write access can read them by editing a workflow, so
   keep write access to people you trust.
3. Read the repository settings notes in the last section.

## Backlog

The open pull requests and issues are on GitHub and are the only current list;
a copy here went stale within a day. Notes that GitHub does not hold:

- **Already shipped, safe to close:** PRs #159 (`AMediaCodec_createCodecByName`,
  in `v0.34.2`), #136 (`AImageReader` imports, in `v0.34.1`) and #142 (conflicts,
  overlaps both). The matching load-failure issues (#132, #133, #135, #138,
  #140, #157) were fixed by those releases; ask reporters to confirm.
- **Overlapping pairs, take one:** #149 or #155 (C locale), #168 or #137
  (cold-start place link, #151). #166, #144, #145 and #169 all edit
  `wayland.rs` and `load.rs` and will conflict with each other.
- **#169 bundles unrelated changes** (an epoll timeout cut from 50 ms to 2 ms, a
  Hyprland socket probe, a pointer-lock default). Ask for a split.
- **#166 and #149 change runtime behaviour** and were not merged: #166 flips the
  pointer-lock default for every Hyprland user, #149 changes `setlocale`. Run
  both before merging.
- **#146 adds a `rustc-wrapper` script** that runs on every build. Re-read it
  whenever it changes.
- **#173 and #165 were merged** on 2026-12-18 after a read of the diffs, with no
  CI and no run.
- **Crashes at launch** (#172, #150, #109, #63, #92) look like one family and
  gate a 1.0, per the project notes.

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

## Repository settings

- `main` is protected: changes need a pull request (no approvals required),
  force-pushes and deletion are blocked. Admins are not held to it. Anyone with
  write access can still read every Actions secret by editing a workflow.
- The `staging` environment was empty and unused, and was deleted.
- Secret scanning and push protection are on. Dependabot alerts and security
  updates are off.
- `publish-arch-packaging.yml` reads `PACKAGING_REPO_TOKEN`, which is not set
  on the repository. That workflow will fail until it exists or the workflow
  is removed.

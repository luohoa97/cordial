# Handoff

Maintenance passed to [@LimesKey](https://github.com/LimesKey) on 2026-12-18. Open
pull requests and issues are on GitHub. The backlog notes written that day are in
[docs/analysis/handoff-2026-12-18.md](docs/analysis/handoff-2026-12-18.md).

The Cloudflare deploy token (one account, Workers only) and the Discord webhook
stay in the repository on purpose. Anyone with write access can read them by
editing a workflow, so keep write access to people you trust.

The two sections below were checked on 2026-12-18 and not since.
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

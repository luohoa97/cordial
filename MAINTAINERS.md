# Maintainers

| GitHub | Role | Status |
|---|---|---|
| [@LimesKey](https://github.com/LimesKey) | Maintainer | Active. Reviews and merges pull requests, cuts releases, answers issues. |
| [@luohoa97](https://github.com/luohoa97) | Original author | Inactive. No longer reviews, merges or releases. |

Send pull requests, bug reports and questions through the repository as usual.
Do not wait on the original author for a review; none will come.

Security reports go through GitHub's private vulnerability reporting, as
described in [SECURITY.md](SECURITY.md). [docs/HANDOVER.md](docs/HANDOVER.md) has the
handover notes.

## When a Roblox update breaks Cordial

Add the build to [`known-broken-builds.json`](known-broken-builds.json) on `main`:

```json
{ "roblox": "2.738.0.1397" }
```

Use the version as **Settings → Version** shows it, all four numbers. Installed copies see it
at their next check and stay on the last build that loaded for them, until Roblox refuses it.
No release is needed, and `cargo test -p cordial-update broken` checks the file.

When a release runs the build, add that release and leave the entry in place, because older
copies of Cordial still need it:

```json
{ "roblox": "2.738.0.1397", "fixed_in": "0.38.0" }
```

Take entries out once Roblox no longer accepts the build before them. Why:
[ADR-106](docs/adr/ADR-106-a-list-of-builds-known-not-to-work.md).

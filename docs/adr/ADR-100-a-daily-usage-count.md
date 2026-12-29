# ADR-100: One anonymous event a day counts the users, unless they turn it off

**Status:** proposed, 2026-12-28.
**Related:** [ADR-016](ADR-016-per-profile-network-egress.md) (profiles that need a VPN), [ADR-054](ADR-054-cordial-owns-its-roblox-builds.md) (what else uses the network)
**User page:** [`docs/usage-count.md`](../usage-count.md)

## Context

Nobody knows how many people use Cordial. The AUR publishes votes only. GitHub counts
downloads of release files, not of the Flatpak, apt, dnf and pacman repositories,
which are on GitHub Pages, and a download is not a user.

## Decision

On the first start of a UTC day the launcher sends one event to Aptabase's EU server.
`event` in `crates/cordial-shell/src/usage.rs` is all of it, and a test compares it
whole. The user page lists the fields.

**On by default, with a switch.** `usage_count` in `shell.json`, the last row of
Settings > General. Nothing announces it in the launcher: the event holds little enough
that a dialog at the first start was judged not worth its interruption. A dialog was
built and removed. The cost is that the first event leaves before most people can know
of it, so the README and the user page say so, and the notes of the release that brings
it must too.

**No identifier.** Aptabase cannot count monthly users, because its own hash of the IP
address changes daily. The launcher keeps the last day, week and month it was counted
and says whether this is the first in the week and the month. Weekly users are the
events with `first_this_week`, monthly users those with `first_this_month`.

**Not sent** by a checkout, with `DO_NOT_TRACK` set (the container image sets it, as it
has nobody at it), when `shell.json` is damaged and may have said no, or for a
`vpn-required` profile whose check fails. A copy outside a build tree but built in debug
mode marks its events as debug, which Aptabase shows separately.

Games started together ([ADR-058](ADR-058-partydeck-and-gamescope.md)) send one between
them: the state file is locked while one is sent.

**A new field** means changing the user page and this ADR.

## Reading the numbers

- Count events, not Aptabase's "users". Its hash is of the IP address and the system
  description, so two PCs with the same distribution behind one address are one user.
- Machines that are offline or have it turned off are missing.
- The app key is in the source, so anybody can add false events, and a fork that keeps
  it is counted as Cordial. A GitHub secret would not hide it, since every published
  binary holds it, and packages built from source (AUR, Nix) would have no key.
- `arch cordial` is both the AUR's source package and the `.pkg.tar.zst` of a release.
- Aptabase's free plan takes 20,000 events a month, about 650 users a day. Past that
  it stops counting until the next month.

## Alternatives

- **TelemetryDeck.** 50,000 free events, but it expects an identifier that stays the
  same for each user, and its server is not public.
- **Counting downloads of a small release file.** No third party, but no distribution,
  desktop or graphics card, and a poor use of releases.
- **A server of our own.** Aptabase's is AGPL-3.0 and can be moved to later. Installed
  copies keep sending to the address they were built with.

## Unverified

- Whether EU law allows this without asking first. Nobody qualified has looked.
- That the events are recorded: Aptabase answers 200 to one it drops, with the reason in
  the body, which `recorded` reads. Its dashboard is the check.
- That Aptabase does not store IP addresses is its own statement. Its public code
  hashes them with a daily salt; what the hosted service runs has not been checked.

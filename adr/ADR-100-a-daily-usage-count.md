---
title: "ADR-100: One anonymous event a day counts the users, unless they turn it off"
---
**Status:** proposed, 2026-12-28.
**Related:** [ADR-016](/adr/ADR-016-per-profile-network-egress) (profiles that need a VPN), [ADR-054](/adr/ADR-054-cordial-owns-its-roblox-builds) (what else uses the network)
**User page:** [`docs/usage-count.md`](/usage-count)

## Context

Nobody knows how many people use Cordial. The AUR publishes votes only, and GitHub does
not count installs from the Flatpak, apt, dnf and pacman repositories.

## Decision

On the first start of a UTC day the launcher sends one event to Aptabase's EU server.
`event` in `crates/cordial-shell/src/usage.rs` is all of it. A new field means changing
the user page and this ADR.

**On by default**, with a switch last in Settings > General. A dialog at the first start
was built and removed: the event holds too little to be worth the interruption. So the
first event leaves before most people know of it, and the README, the user page and the
release notes have to say so.

**No identifier.** Aptabase's own hash of the IP address changes daily, so it cannot count
monthly users. The launcher keeps the last day, week and month it was counted, and marks
the first event of each: `first_this_week`, `first_this_month`.

**Not sent** by a checkout, with `DO_NOT_TRACK` set (as the container image does), when
`shell.json` is damaged and may have said no, or for a `vpn-required` profile whose check
fails. Games started together ([ADR-058](/adr/ADR-058-partydeck-and-gamescope)) send one
between them, as the state file is locked meanwhile.

**The processor architecture** (`arch`, added after 0.37.9) is the one the binary was built
for, to see how many use the ARM builds.

## Reading the numbers

- Count events, not Aptabase's "users": two PCs with the same distribution behind one
  address are one user to it.
- Machines that are offline or have it turned off are missing.
- The app key is public, so anybody can add false events, and a fork that keeps it counts
  as Cordial. A GitHub secret would not hide it, since every binary holds it, and
  packages built from source (AUR, Nix) would have none.
- `arch cordial` is both the AUR's source package and the `.pkg.tar.zst` of a release.
- The free plan stops at 20,000 events a month, about 650 users a day.

## Alternatives

- **TelemetryDeck** expects an identifier that stays the same for each user, and its
  server is not public.
- **Counting downloads of a small release file** says nothing about the system.
- **A server of our own** is possible later, as Aptabase's is AGPL-3.0, but installed
  copies keep sending to the address they were built with.

## Unverified

- Whether EU law allows this without asking first. Nobody qualified has looked.
- That Aptabase does not store IP addresses. It says so, and its public code hashes them
  with a daily salt, but what the hosted service runs has not been checked.
- That an accepted event is recorded. Aptabase answers 200 to one it drops, with the
  reason in the body, which `recorded` reads. Its dashboard is the check.

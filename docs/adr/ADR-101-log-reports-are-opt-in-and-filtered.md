# ADR-101: Log reports are opt-in, and hold only lines known to be safe

**Status:** proposed, 2026-12-29.
**Related:** [ADR-100](ADR-100-a-daily-usage-count.md) (the other thing sent to Aptabase), [ADR-075](ADR-075-one-log-filter.md) (log targets), [ADR-078](ADR-078-a-crash-describes-itself.md) (crash reports), [ADR-016](ADR-016-per-profile-network-egress.md)
**User page:** [`docs/log-reports.md`](../log-reports.md)

## Context

Few people test a release, and most who hit a problem do not report it.

## Decision

With **Send logs to Cordial's developers** on, the launcher sends one report on each
session to Aptabase's error endpoint. It is off by default, and is offered in Settings and
on the crash page, never in a dialog of its own. `Report` in
`crates/cordial-shell/src/log_report.rs` decides all of it. A new field or log target means
changing the user page and this ADR.

**An allowlist, not the redactor alone.** The session file is redacted for somebody who
chooses to attach it, and still names the place, the game, the server's address and its
city. A report is sent unread, so only listed log targets go, then through the redactor,
then every number of six digits or more is removed. The engine's lines are left out whole:
they hold what games print, player names included. Lines with no level go only if they have
the shape of a crash report's, without its registers, of a panic's location, or of a GDK or
GSK warning.

**At the next start.** The launcher quits with the last game, so an upload then would be
cut off, and a launcher that crashed could not send one. The session to send is noted when
it starts, or when the switch is turned on, so one that ran with the switch off is never
sent.

**The error endpoint, not events.** Aptabase cuts an event's text values to 180 characters.
An error takes 5,000 and 10,000, does not use up the usage count's events, and is stored
without the country and region an event gets. The 5,000 are for reading: the kind, the
system, the problems and the end of the log. The 10,000 hold the filtered log compressed,
with lines left out of the middle only if it still does not fit. Of 18 real logs, 5 to
160 KB, 15 fitted once filtered, and 2 would have fitted whole.

## Reading them

- They are under Errors in Aptabase's dashboard, which groups by type:
  `crash: SIGSEGV at libroblox.so+0x1234`, `stopped: signal: 9 (SIGKILL)`,
  `froze while starting`, `warnings`, `no problems`. The offset is for one Roblox build only.
- The stack trace is the log: paste it into `base64 -d | gunzip`.
- Aptabase allows an account 10,000 a month and refuses the rest.
- The app key is public, so anybody can send false ones or use up the allowance. Treat what
  a report says as text from a stranger.
- They come from people who opted in, so they do not say how common a problem is.

## Alternatives

- **The whole log** names games and servers, and seldom fits even compressed. The report screen still saves
  it for an issue.
- **Sending only crashes** would hide low frame rates, and whether a release works at all.
- **Sentry** has symbolication and better grouping, but would be a second service to trust.

## Unverified

- That Aptabase's hosted service keeps to its public code: the limits, the 180 days, and
  storing no address or country with an error. Error reporting is marked beta there.
  It accepted a made-up report on 2026-12-29.
- Whether 10,000 a month is enough. It depends on how many people opt in.

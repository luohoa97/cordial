---
title: "ADR-101: Log reports are opt-in, and hold only lines known to be safe"
---
**Status:** proposed, 2026-12-29.
**Related:** [ADR-100](/adr/ADR-100-a-daily-usage-count) (the other thing sent to Aptabase), [ADR-075](/adr/ADR-075-one-log-filter) (log targets), [ADR-078](/adr/ADR-078-a-crash-describes-itself) (crash reports), [ADR-016](/adr/ADR-016-per-profile-network-egress)
**User page:** [`docs/log-reports.md`](/log-reports)

## Context

Few people test a release, and most who hit a problem do not report it.

## Decision

With **Send crash and performance reports** on, the launcher sends one report on each
session to Aptabase's error endpoint. It is off by default, and is offered in Settings and
on the crash page, never in a dialog of its own. `Report` in
`crates/cordial-shell/src/log_report.rs` decides all of it. A new field or log target means
changing the user page and this ADR.

**An allowlist, not the redactor alone.** The session file is redacted for somebody who
chooses to attach it, and still names the place, the game, the server's address and its
city. A report is sent unread, so only listed log targets go, then through the redactor,
then every number of six digits or more is removed. The engine's lines are left out whole:
they hold what games print, player names included. The `hitch` lines are left out for room, up to
ten hitches a minute and the thread lists of long ones, and the health line has their counts. A frame of 5 s or more is also said, with its cause, under
`looper`, which is sent. Lines with no level go only if they have
the shape of a crash report's, without its registers and addresses, of a panic's location,
or of a GDK or GSK warning. So do glibc's fixed messages about damaged memory, matched whole,
and the first line of Cordial's report on a Roblox assertion, an uncaught C++ exception or a
stubbed symbol, without what Roblox wrote below it. GDK and Xlib exit with status 1 when the
display fails, and their messages about that go too. Xlib's `X connection to ... broken` does
not, as it names the display and with it perhaps a computer. Of Roblox for macOS no line goes,
so Cordial says how far it got. An address can hold six characters of whatever was in memory.

**The health line says what frame rate was asked for** (`target`, with `display`, `setting` or
`plugin` and no plugin's name), the limit Roblox's own menu saved (`roblox_cap`) and whether a
game was running (`in_game`, not which). Without them a low frame rate cannot be told from a
limit.

**A detail is left out where the line is written.** The filter cannot know a server's id, a
short place id, a sound device's name or a flag's value by its shape. So a line under a listed
target says "a chosen server" or "the chosen output device", and a flag's name without its
values. Up to 0.37.8 some of them held the value. Those lines are dropped by their wording, for
the session of an older version that is sent after an update.

**A fact is logged under a listed target without its details.** Where a target is left out
for what some of its lines hold, the few lines that matter move to a listed one, or are said
there a second time in fixed words. What keeps a web window from opening, and a web process
that crashed or hangs, are under `window`, and `webview`, with hosts and paths, stays out.
A nearly full disk, and a database of Roblox's that cannot be read, are under `launch`
without the path that `disk` gives. Why a client was refused its profile, its build or its
network is under `profile`, as it can name a program or a path, and its cause under `launch`.
`assets`, `jni`, `integrity` and `media` name files, plugins, codecs and Roblox's own
classes, and stay out: their failures are said under `launch`, `linker` and `graphics`.
A sign-in that could not be saved, or a saved file that could not be read, is said under
`secrets`, as no line of `cookies` or `identity` reaches even the saved log.
The VR translator prints addresses, registers and the headset's name to stderr, and logs the
kind of fault, offsets into `libroblox.so` and stub names under `xr`.

**An error is sent as one of a fixed set of phrases.** Why a download, an install or a
start failed can hold a path, an address or a file's name, so `cause` in
`crates/cordial-host-core/src/cause.rs` turns it into "disk full", "timeout" and the like,
and the log has the error itself under a target that is left out (`update`, `dialog`). Up to
0.37.8 the first line of an error dialog was sent with a game's session. It goes by the error's
wording, so some come out as "another cause".

**At the next start.** The launcher quits with the last game, so an upload then would be
cut off, and a launcher that crashed could not send one. A session to send has a `.log.due`
file beside its log, made when it starts or when the switch is turned on, so one that ran
with the switch off is never sent. Turning the switch off deletes them all. The launcher
holds a lock on its own, so another one started meanwhile (ADR-058) does not send half a
session. The file goes once the report is accepted; until then each start tries again, as
long as the log is kept. It lists the profiles Play was pressed on, because each one's VPN
check has to pass, and not only that of the profile in use at the next start.

**Only a session with a game, a crash or a failed Play.** A warning printed at every start
would otherwise send a report each time the launcher is opened. What it costs: a launcher
that only warns, about a missing secret service for example, is not heard of until a game
runs. A Play that starts no game counts since 0.37.9, as nothing else tells of a Cordial
that does not work at all. These do not count: a profile in use, a VPN check that did not
pass, VR that is not set up, and having no build, unless downloading or copying one failed.
So does a launcher whose window takes more than 20 seconds to appear, from the line and
stack that `startup_watch.rs` logs, as nobody can press Play in it. Of the display variables
in that line only usual values are given, since `DISPLAY` can name a computer. If a game ran
anyway the launcher was hidden on purpose, and it does not count. A launcher that hangs
before it has read its settings is still not heard of: it does not know yet whether reports
are on.

**At most one a day on sessions that went well or only warned, and ten on crashes, freezes
and failed starts,** for each PC. The rest are dropped. Aptabase refuses whatever comes after 10,000 in
a month, crashes too, and the usage count saw 347 PCs on its first day (2026-12-29). What it
costs: the frame rates of a day's other sessions.

**A count of launches and failures**, so that a crash rate can be worked out, which reports
alone cannot give: those over the day's limit are dropped. Each report says how many sessions
there were since the last one sent, itself included, and how many of them crashed, froze or
failed to start. A session here is one that would be reported: a game, a crash or a failed
Play. It is two numbers in a file beside the logs, sent only inside a report, and deleted with
the switch off. No identifier joins one report's numbers to another's.

**`hardware: PS4`** is said when the board is named `PlayStation 4` or the kernel's release
contains `ps4`, in the report and in saved logs. A PS4 running Linux otherwise looks like any
PC with an AMD card. No other hardware is named. A PS4 kernel with neither is not recognised.

**The error endpoint, not events.** Aptabase cuts an event's text values to 180 characters.
An error takes 5,000 and 10,000, does not use up the usage count's events, and is stored
without the country and region an event gets. The 5,000 are for reading: the kind, the
system, the problems with the crash first, and the end of the log. The 10,000 hold the filtered
log compressed, with as few lines left out as it takes. Every second health line goes first,
then the oldest of the rest. The beginning, the crashes, freezes and stops, and the 30 lines
before each go last: of 87 reports from 0.37.8, 27 had lines left out and 10 of those had lost
the crash or freeze they were about. Of 18 real logs, 5 to
160 KB, 15 fitted once filtered, and 2 would have fitted whole.

## Reading them

- A failure rate is the sum of `failed` over the sum of `Launches` in the summaries, counting
  each session id once. Launches dropped after a PC's last report are not in it, and a count
  can include sessions of the version before an update.
- They are under Errors in Aptabase's dashboard, which groups by type:
  `crash: SIGSEGV at libroblox.so+0x1234`, `panic at crates/...`,
  `froze: the main loop stopped`, `froze: no new picture`, `stopped: signal: 9 (SIGKILL)`,
  `could not start: build refused (signature)`, `VR stopped: Breakpoint at libroblox.so+0x1234`,
  `froze: launcher window never appeared (building the window)`, or `appeared late`,
  `froze while starting`, `froze for a while`, `warnings`, `no problems`. The first that fits
  is used. The offset is for one Roblox build only.
- A crash inside a system library is named by the nearest Roblox address on the stack,
  `crash: SIGSEGV in libc.so.6, from libroblox.so+0x1234`, because the library's own offset
  differs between distributions. That address can be a leftover (ADR-078).
- The session id is made from the log. A report is sent again when the answer to it was lost,
  so two with the same id are one session counted twice.
- The stack trace is the log: paste it into `base64 -d | gunzip`.
- Aptabase allows an account 10,000 a month and refuses the rest.
- The app key is public, so anybody can send false ones or use up the allowance. Treat what
  a report says as text from a stranger.
- They come from people who opted in, and each PC's are limited by the day, so they do not
  say how common a problem is.

## Alternatives

- **The whole log** names games and servers, and seldom fits even compressed. The report screen still saves
  it for an issue.
- **Sending only crashes** would hide low frame rates, and whether a release works at all.
- **Sentry** has symbolication and better grouping, but would be a second service to trust.

## Unverified

- That Aptabase's hosted service keeps to its public code: the limits, the 180 days, and
  storing no address or country with an error. Error reporting is marked beta there.
  On 2026-12-29 it took the report on a real crash, sent from a Flatpak, and the log pasted
  back from its dashboard was the one sent.
- Whether 10,000 a month is enough. It depends on how many people opt in.

# Log reports

<!-- description: An optional report on each session that shows Cordial's developers crashes and slowdowns, and what is in it. -->
<!-- icon: file-waveform -->

Cordial can send its developers a short report on each session, so that they see crashes
and slowdowns nobody has told them about. It is off unless you turn it on.

**To turn it on**, use **Send logs to Cordial's developers** at the bottom of **Settings →
General**, or on the page Cordial shows after a crash. The session you turn it on in is the
first one reported, that crash included.

A report is sent the next time Cordial starts. If you want an answer, or have something to
explain, [open an issue](https://github.com/luohoa97/cordial/issues/new/choose) instead:
nobody can reply to a report.

## What is sent

- Whether the game crashed or froze, and where in the code
- Cordial's and Roblox's versions, and how Cordial was installed
- Your distribution, desktop, graphics card, driver and monitors' refresh rates
- Warnings, and what Cordial logged about graphics, sound, input and windows, with the
  time of day. If a plugin changed one of those settings, its name can be in there
- Frame rate and memory use, every 30 seconds

## What is left out

- Your Roblox account, and the games and servers you join
- What you type, and chat
- Everything Roblox itself, web pages and plugins print
- Your user name, home folder and profile names

This is done by rules, and a rule can miss something. What the last report said is kept in
`~/.local/state/cordial/last-log-report.txt`. For the Flatpak it is
under `~/.var/app/io.github.luohoa97.Cordial/.local/state/cordial/`.

## Where it goes

To [Aptabase](https://aptabase.com/legal/privacy), the service the
[usage count](usage-count.md) uses, on its EU servers. Its public code keeps reports for
180 days. Nobody can delete yours on request, because nothing in them says which are yours.

## When nothing is sent

A session with no game and no warning, a copy run from a build checkout, `DO_NOT_TRACK=1`,
or a `vpn-required` profile whose check does not pass. A report that cannot be sent is
dropped.

Why it works this way: [ADR-101](adr/ADR-101-log-reports-are-opt-in-and-filtered.md).

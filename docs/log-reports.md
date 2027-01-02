# Crash and performance reports

<!-- description: Optional reports that show Cordial's developers crashes and slowdowns, and what is in them. -->
<!-- icon: file-waveform -->

Cordial can send its developers short reports on your sessions, so that they see crashes,
slowdowns and failed starts nobody has told them about. It is off unless you turn it on.

**To turn it on**, use **Send crash and performance reports** at the bottom of **Settings →
General**, or on the page Cordial shows after a crash. The session you turn it on in is the
first one reported, that crash included.

A report is sent the next time Cordial starts, and tried again at later starts if that
fails. Turning the switch off also drops the ones not sent yet, and the count of runs.

If you want an answer, or have something to explain,
[open an issue](https://github.com/luohoa97/cordial/issues/new/choose) instead: nobody can
reply to a report.

## What is sent

- Whether the game crashed or froze, where in the code and on which thread, and the system's
  own message about damaged memory or a lost display if there was one
- If Roblox could not be downloaded, installed or started, at which step and the kind of
  cause, such as a full disk or no connection. Never the error message itself
- If Cordial's own window took more than 20 seconds to open, what it was doing, and whether
  variables such as `GDK_BACKEND` have one of the usual values
- Cordial's and Roblox's versions, and how Cordial was installed
- Your distribution, desktop, graphics card, driver and monitors' refresh rates
- `hardware: PS4` on a PS4, told from the kernel's and the board's name. Nothing for other hardware
- How many times Cordial was run since the last report, and how many of those runs crashed,
  froze or failed to start. Runs over the day's limit are counted here, though no report is
  sent on them
- Whether the disk had less than 2 GB or 512 MB free, but not how much or which disk
- Whether Roblox's files could be opened, unpacked and started, and what kind of error
  stopped it, but not where they are
- Whether your sign-in could be saved and read back, and what kind of error stopped it, but nothing of the
  sign-in itself
- In VR, what stopped Roblox and where in its code, and which OpenXR calls failed, but not
  which headset you have
- Whether one of Roblox's web pages could not open, crashed or stopped responding, but not
  which page
- Warnings, and what Cordial logged about graphics, sound, input and windows, with the
  time of day. If a plugin changed one of those settings, its name can be in there
- The frame rate asked for (and whether the display, a setting or a plugin asked), the limit
  saved in Roblox's own menu, and whether a game was running
- Frame rate, how many frames came late and what held them up (such as the graphics card or
  the processor), and memory use, every 30 seconds

## What is left out

- Your Roblox account, and the games and servers you join
- What you type, and chat
- Everything Roblox itself, web pages and plugins print
- Your user name, home folder and profile names. A user name that is an ordinary word, such as
  `user`, is left out only in folder names

This is done by rules, and a rule can miss something. What the last report said is kept in
`~/.local/state/cordial/last-log-report.txt`. For the Flatpak it is
under `~/.var/app/io.github.luohoa97.Cordial/.local/state/cordial/`.

## Where it goes

To [Aptabase](https://aptabase.com/legal/privacy), the service the
[usage count](usage-count.md) uses, on its EU servers. Its public code keeps reports for
180 days. Nobody can delete yours on request, because nothing in them says which are yours.

## When nothing is sent

- You opened Cordial and its window appeared in time, you did not press Play and it did not
  crash
- You pressed Play and no game started because the profile was in use or its VPN check did
  not pass, or there was no Roblox build yet and you did not download one
- This PC has already sent one report today on a session that went well, or ten on crashes,
  freezes and failed starts
- You run Cordial from a build checkout, or with `DO_NOT_TRACK=1`
- The check of a `vpn-required` profile does not pass, for the profile in use or one you
  pressed Play on in that session. The report waits until it does

Why it works this way: [ADR-101](adr/ADR-101-log-reports-are-opt-in-and-filtered.md).

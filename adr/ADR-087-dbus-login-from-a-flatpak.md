---
title: "ADR-087: Cordial logs in to D-Bus itself inside a Flatpak"
---
**Status:** accepted, 2026-12-24.
**Related:** [#481](https://github.com/luohoa97/cordial/issues/481), [ADR-012](/adr/ADR-012-profiles-and-instances) (the keyring), [ADR-007](/adr/ADR-007-host-resources-are-brokered) (portals)

## Decision

Everything that is not async reaches D-Bus through `cordial-bus`: `session()`,
`system()`, `at()` for a bus by its address, and `call()`. Inside a Flatpak those
log in one line at a time and give zbus a socket that is already logged in.
Elsewhere zbus logs in by itself.

## Why

zbus 6 replaced three crates that are no longer maintained, and has no blocking
API, only `zbus::block_on`. It also sends its whole login in one write. zbus 5 did
not do that inside a Flatpak, and zbus 6 dropped the exception and asks for
`xdg-dbus-proxy` 0.1.6 on the host.

A Flatpak cannot choose that: the proxy belongs to the host. Ubuntu 24.04 has
0.1.5, Debian 12 has 0.1.4 and Ubuntu 22.04 has 0.1.3. Each hangs up on the zbus 6
login, and Cordial would lose the keyring, so the saved sign-in too, and
notifications, links from plugins and GameMode.

## Measured

Each distribution's own `xdg-dbus-proxy` binary, in front of a private
`dbus-daemon`, given the bytes of each login:

| Proxy | zbus 6 | zbus 5 in a Flatpak | One line at a time |
|---|---|---|---|
| Ubuntu 22.04, 0.1.3-1ubuntu0.2 | dropped | works | works |
| Debian 12, 0.1.4-3+deb12u1 | dropped | works | works |
| Ubuntu 24.04, 0.1.5-1ubuntu0.3 | dropped | works | works |
| Arch, 0.1.9 | works | works | works |

Then Cordial itself, in a sandbox with `/.flatpak-info` behind each proxy, against
a scratch gnome-keyring, gamemoded and accessibility bus, a stand-in portal and the
real NetworkManager. The keyring, notifications, links, GameMode, accessibility,
start at login and the metered check all worked behind all four. Without
`/.flatpak-info`, so that zbus logged in by itself, every one of them failed behind
the three older proxies.

The accessibility bus came later. The Flatpak was granted the host's, which let the
sandbox list every accessible application on the desktop. It now uses the filtered
one Flatpak gives every application. In `flatpak run` with no accessibility grant,
behind each of the four proxies, the bridge was listed and its nodes could be read
from outside. The code from before never appeared there.

## Limits

- Proxies before 0.1.6 also want each message's serial number to be higher than the
  last. `call()` sends one message and waits, which keeps that true on a connection
  one thread uses at a time. Do not share one between threads without a lock.
- The login asks to send file descriptors, for the Secret portal
  ([ADR-099](/adr/ADR-099-a-flatpak-keeps-sign-ins-in-an-encrypted-file)). One sent to
  Cordial is dropped. That login was run behind 0.1.9 and 0.1.4 only.
- zbus does not know its own name on a connection it did not log in, so
  `Connection::unique_name` is `None`. `at()` returns the name beside the connection.
- Debian 12's proxy loses about 1 reply in 60 when 16 programs call the bridge at
  once, and the connection survives. A plain GLib program behind it loses as many. One
  reader at a time, such as a screen reader, lost none in 800 calls.
- When the oldest supported host has 0.1.6, delete `cordial-bus/src/flatpak.rs`.

## What was not done

- **Staying on zbus 5.** It works, and its notices are about maintenance and not a
  vulnerability, but nobody will fix the next problem in it.
- **GLib's D-Bus.** It has blocking calls with a time limit and logs in a line at a
  time, but it would bring GLib into crates that have none.

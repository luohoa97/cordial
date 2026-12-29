# Usage count

<!-- description: The one anonymous message a day that counts Cordial's users, what is in it, and how to turn it off. -->
<!-- icon: chart-simple -->

Cordial sends one anonymous message a day, so the people who make it know how many
use it and on what. It is on by default.

**To turn it off**, use **Anonymous usage count** at the bottom of **Settings →
General**. The first message goes out when Cordial first starts. To send none at all,
set the variable `DO_NOT_TRACK=1` before that. For the Flatpak:

```bash
flatpak override --user --env=DO_NOT_TRACK=1 io.github.luohoa97.Cordial
```

## What is sent

The first time Cordial starts on a day (UTC):

| Field | Example |
|---|---|
| Cordial's version | `0.37.6` |
| Package | `flatpak`, `appimage`, `deb`, `arch cordial-bin` |
| Distribution and its version | `fedora`, `44` |
| Desktop | `KDE` |
| Session type | `wayland` |
| Graphics card's make | `amd` |
| First time this week, first time this month | `true`, `false` |
| The time, and a random number used once | |

Nothing about your Roblox account, the games you play or how long you play is sent,
and no name, file or hardware serial number. Cordial makes no ID for you or your PC.
It keeps the last day it was counted in `~/.local/state/cordial/usage-count` (in a
Flatpak, `~/.var/app/io.github.luohoa97.Cordial/.local/state/cordial/usage-count`), so
that it can say whether this is the first time this month.

## Where it goes

To [Aptabase](https://aptabase.com/legal/privacy), a statistics service, on its
servers in the EU. Like any website, Aptabase sees your IP address. It works out your
country and region from it, and a code that changes every day, and says it does not
store the address.

Aptabase keeps the messages for up to 5 years. Yours cannot be deleted on request,
because nothing in them says which are yours.

## When it is never sent

- The variable `DO_NOT_TRACK` is set to `1`.
- Cordial was built from a checkout and runs from there.
- Cordial runs in the [container image](container.md), which sets `DO_NOT_TRACK`.
- Cordial's settings file is damaged, as it may have had the count turned off.
- The profile needs a VPN (`vpn-required`) and its check does not pass.

Without a connection the day is not counted, and nothing is kept to send later.

Why it works this way: [ADR-100](adr/ADR-100-a-daily-usage-count.md).

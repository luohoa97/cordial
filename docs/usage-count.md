# Usage count

<!-- description: The one anonymous message a day that counts Cordial's users, what is in it, and how to turn it off. -->
<!-- icon: chart-simple -->

Cordial sends one anonymous message on the first start of each day, to count its users.
It is on by default.

**To turn it off**, use **Anonymous usage count** at the bottom of **Settings →
General**. To stop even the first message, set `DO_NOT_TRACK=1` before you first start
Cordial. For the Flatpak:

```bash
flatpak override --user --env=DO_NOT_TRACK=1 io.github.luohoa97.Cordial
```

## What is sent

- Cordial's version and package, such as `0.37.6` and `flatpak`
- Your distribution and its version, desktop, session type (`wayland` or `x11`) and
  graphics card's make
- The processor architecture Cordial was built for, such as `x86_64` or `aarch64`
- Whether this is the first message this week and this month
- The time, and a random number used once

Nothing about your Roblox account or games is sent, and no ID for you or your PC.

## Where it goes

To [Aptabase](https://aptabase.com/legal/privacy), a statistics service, on its EU
servers. From your IP address it works out your country and region, and a code that
changes every day. It says it does not store the address. It keeps messages for up to 5
years, and cannot delete yours on request because nothing in them says which are yours.

## When nothing is sent

A copy run from a build checkout, the [container image](container.md), a damaged
settings file, or a `vpn-required` profile whose check does not pass.

Why it works this way: [ADR-100](adr/ADR-100-a-daily-usage-count.md).

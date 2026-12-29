---
title: "ADR-098: The launcher can join the server with the fewest players"
---
**Status:** accepted, 2026-12-28

## Context

Players asked to choose where they join servers (#254, #555). Countries and the
lowest ping were built first and dropped; see below.

## Decision

1. **One choice** (`server`), titled "Server to join": Roblox decides (the
   default) or Fewest players.
2. **Fewest players is one request without a login**, to
   `games.roblox.com/v1/games/<place>/servers/Public?sortOrder=Asc`, which answers
   guests. The server with the fewest players is joined by `gameInstanceId`. One
   with nobody in it is passed over, as it may be closing.
3. **It covers what goes through `win.join` as a place**: a search result, a
   pasted game link or place ID, and a game played before. A private server link
   and a `roblox:` link are joined as they are. So are links clicked in a
   browser, and the engine starts the joins made inside Roblox itself.
4. **Without an answer the game starts as usual**, with a line in the log and a
   toast: Roblox picking the server is the default anyway. A profile whose VPN
   check fails sends nothing (ADR-016), and its launch is refused anyway.
5. **A link that names its server keeps it**, and a server found for a launch that
   did not start is forgotten, since it can be full or gone by the next try.

## What was dropped

**Countries.** Each server's address had to be looked up through Roblox's join API
and ADR-083's table: up to 40 requests a join, a question for when no server was
found, and only the nine countries in the table.

**The lowest ping** (#612), with `orderBy=BestLatency` and the profile's login. It
was no better than Roblox's own choice. Real joins on 2026-12-28 with one test
account on one connection, five a cell, median ping of the first server joined:

| Game | Lowest ping | Roblox decides |
|---|---|---|
| Brookhaven | 30 ms | 19 ms |
| Phantom Forces | 29 ms | 40 ms |

In Brookhaven the two ranges did not overlap. The `ping` in the list is Roblox's
estimate for a whole site, and the site it put first was not the closest. Phantom
Forces moved the player to another server in all ten joins. In the nine where that
was timed it took under 7 seconds and the new one was over 200 ms away, so the
first server hardly mattered there.

## Measured

- Signed out, for the same two games, `sortOrder=Asc` listed the servers from 1
  player up, and `Desc` from 30 and 31 of 30 and 32 places down.
- A launch that names a server lands on it: 10 of 10 on Cordial (android), signed
  in, by the engine's own join log.
- Cordial's ordinary User-Agent was accepted. The answer's headers allow 60
  requests a minute.

## Not established

- Fewest players in a real join. What follows the lookup is what was measured.
- Any of it on Cordial (rosemary).
- What the client shows when that server fills up or closes while it starts.
- That Roblox keeps answering. The list is not documented for this.

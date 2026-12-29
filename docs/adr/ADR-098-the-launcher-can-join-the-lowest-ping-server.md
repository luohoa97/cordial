# ADR-098: The launcher can join the server with the lowest ping

**Status:** accepted, 2026-12-28

## Context

Players asked to choose where they join servers (#254, #555). A first version
offered countries, looking each server's address up through Roblox's join API and
ADR-083's table. It took up to 40 requests a join, needed a question for when no
server was found, and could only offer the nine countries in the table, so not
Canada. What people want from a country is a low ping, and Roblox lists that.

## Decision

1. **One switch, Lowest ping, off by default** (`lowest_ping`). No countries.
2. **One request, with the profile's saved login**, to
   `games.roblox.com/v2/games/<place>/servers/Public?orderBy=BestLatency`, which
   refuses guests. The server with the lowest `ping` is joined by
   `gameInstanceId`, and among equals the one with the most free places. No
   server's address is asked for or known.
3. **It covers what goes through `win.join` as a place**: a search result, a
   pasted game link or place ID, and a game played before. A private server link
   and a `roblox:` link are joined as they are. So are links clicked in a
   browser, and the engine starts the joins made inside Roblox itself.
4. **Without an answer the game starts as usual**, with a line in the log: Roblox
   picking the server is what happens with the switch off. A profile whose VPN
   check fails sends nothing (ADR-016), and its launch is refused anyway.
5. **A link that names its server keeps it**, and a server found for a launch that
   did not start is forgotten, since it can be full or gone by the next try.

## What `ping` is

Measured 2026-12-28 with a throwaway account from one home connection,
on Phantom Forces (292439477) and Brookhaven (4924922222).

Signed in, every server at one site has the same `ping`. Signed out, the numbers
differ from server to server and say nothing about whoever asks. The sites
of a few servers were found through the join API, and timed as ADR-083 does.

`ping` is Roblox's estimate for a site. It told sites on the same continent from
those overseas, and it is not exact: the site listed first was 8 ms further by TCP
connection than the second, and one overseas site was listed at more than twice
its connection time. That is accepted, since doing better needs an address for
each site, which is the first version again.

In Brookhaven the 100 servers listed first were all at one site, with 3 to
10 places free. In the default order all 100 had one place free, and about half
gave no address when asked, so the order matters for more than the ping.

Cordial's ordinary User-Agent was accepted. The answer's headers allow 60
requests a minute.

## Not established

- That the client lands on the server it was sent to. The Servers list inside
  Roblox does with the same `gameInstanceId` (8 of 8,
  `docs/analysis/deep-links.md`), but a launcher join with one has not been
  watched on a signed-in client, on Android or on Cordial (rosemary).
- What the client shows when that server fills up or closes while it starts.
- How much this gains over Roblox's own choice, which has not been compared.
- That Roblox keeps answering. The list is not documented for this.

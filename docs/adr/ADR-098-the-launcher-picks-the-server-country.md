# ADR-098: The launcher can pick a server by country, by asking Roblox's join API

**Status:** accepted, 2026-12-28

## Context

Players asked to choose the countries they join servers in (#254, #555).
Roblox's server list has no location. Its join API gives a server's address to
somebody signed in, and ADR-083's table turns most addresses into a country.

## Decision

1. **Off by default.** Settings → Roblox → Server country holds up to three
   countries in order (`server_countries`). Only countries the table has are
   offered.
2. **It covers what goes through `win.join` as a place**: a search result, a
   pasted game link or place ID, and a game played before. A private server link
   and a `roblox:` link are joined as they are. So are links clicked in a
   browser, and the engine starts the joins made inside Roblox itself.
3. **Roblox is asked, with the profile's saved login, and nobody else is.** One
   request to `games.roblox.com/v2/games/<place>/servers/Public` lists up to 100
   servers with room. Then `gamejoin.roblox.com/v1/join-game-instance` is asked
   about them one at a time, at most 40 and for at most 12 seconds, ending at the
   first server in the first country. Redirects are not followed, and no answer
   is logged: they hold join tickets and the player's address.
4. **One server of each site is asked about before a second of any.** In the
   signed-in list, `ping` is the distance from whoever asks to the server's site,
   the same number for every server there. Two sites can share a number, so it
   only decides the order.
5. **Cordial says it is Cordial.** The User-Agent is
   `Cordial/<version> (Linux) RobloxApp`. See below for why the last word is there.
6. **It asks before joining anywhere else**, also when nobody is signed in,
   Roblox refuses or the VPN check fails (ADR-016). Play during the search joins
   any server.

RoValra's API was the fallback in #555. It is not used: this did not need it, and
it would have told a third party which games somebody plays.

## Measured

2026-12-28 with a throwaway account, from one home connection, on Phantom Forces
(292439477) and Brookhaven (4924922222):

- **User-Agent.** With "Roblox" somewhere in it, lookups answered: `Roblox/WinInet`,
  `RobloxApp/2.738.1397(GlobalDist; Cordial)` and
  `Cordial/0.31.0 (Linux) RobloxApp` alike. Without it, `Cordial/0.31`, a
  Firefox one and `Cordial/0.31.0 (Linux)` got `status: 12`, "Unable to join Game
  311", 6 of 6.
- **Statuses.** 2 is ready, with the address in `joinScript.UdmuxEndpoints`. 22
  came with no address, for 13 of 24 servers in Brookhaven, all listed one player
  short of full. That it means full is `INFERRED`.
- **Limits.** The join API's headers say 10 a second, the signed-in list's 60 a
  minute, and the signed-out list's 3 a minute. About 55 lookups in half an hour
  got no 429. A lookup took about 0.25 s. No CSRF token was needed.
- **The account** was still shown as on the website after ten lookups and
  after six more, not in a game. Whether a lookup holds a place in the server is
  not known.
- **`v2/join-game-instance`** answered 404.
- **`orderBy=BestLatency`** lists the nearest servers first. In Brookhaven all 100
  were at one site, so it is not used. The list without it had 19 different pings.
- **Coverage.** All the addresses were in `128.116.0.0/16`, and all but one range
  (2, which ADR-083 leaves out) were in the table.

## Not established

- That the client then lands in the server it was sent to. The Servers list
  inside Roblox reaches the exact server with the same `gameInstanceId` (8 of 8,
  `docs/analysis/deep-links.md`), but a launcher join with one has not been
  watched on a signed-in client, on Android or on Cordial (rosemary).
- What the client shows when the server fills up or closes while it starts. A
  busy game's servers are listed with one place free, so this will happen.
- That Roblox keeps answering. None of this is documented.
  `tools/probe-join-countries.py` asks the same questions again.

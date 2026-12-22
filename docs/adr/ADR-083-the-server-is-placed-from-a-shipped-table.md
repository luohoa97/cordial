# ADR-083: Where the game server is comes from a table Cordial ships

**Status:** accepted, 2026-12-22

## Context

The engine logs the address of the server it joins, and `game_log` reads it.
People choose servers by distance, and Roblox does not say where one is.
`cordial_plugins::state` had ruled a location out, because it meant sending the
address to a geolocation service.

## Decision

1. **A table is compiled in and nobody is asked.** Roblox (AS22697) announces
   each `128.116.x.0/24` separately and each is one site, so it is one entry per
   range (`crates/cordial-runtime/src/server_place.rs`).
2. **The places are DB-IP City Lite's** (2026-12), CC BY 4.0, which allows
   shipping them with credit. The credit is in `NOTICE` and
   `THIRD-PARTY-NOTICES.md`. Places are named by region where that is the name
   people know: Sterling and Reston are Virginia, Chiba is Tokyo, Barueri is
   São Paulo.
3. **A range is listed only when a second source agrees.** DB-IP was wrong or
   unsupported for several, below. No location is better than a wrong one.
4. **The distance is a TCP connection** to `.3` port 443 in the same range, the
   quickest of three, or to another range at the same place when that one is
   silent. Game servers answer neither ping nor TCP. It says "about", since the
   game's own ping is to another machine and includes the server's frame.
5. **Whichever is known is shown, and nothing when neither is.**
6. **It is a popover on the game window.** That is a surface above the engine's,
   so the canvas stays where it is (ADR-047). It has an empty input region and no
   grab, so it takes no click, key or pointer lock.

   Hyprland 0.56.2 and 0.57.2 are the exception: a click on the note is lost for
   the four seconds it is up. 0.57.2 tests a window popup's box and never its input
   region (`CPopup::at`), so no region helps. A click beside it, and a pointer
   already locked, are not affected. Hyprland's main branch tests the region
   (`CPopup::surfaceAt`); that it fixes this is `INFERRED` from its source.
   Nothing works around it here.

Plugins still get only the address. A guess that goes out of date is not
something to build on.

## Evidence

Checked on 2026-12-22 against the MaxMind GeoLite answer RIPEstat publishes, and
by connection times from one machine. Left out:

| Range | DB-IP | Why not |
|---|---|---|
| 47 | New York | More than ten times as far as the other New York ranges; the other source says Mumbai |
| 55 | New York | The other source says Tokyo |
| 95 | Chicago | Twice as far as another Chicago range; the other source says Dallas |
| 33 | Virginia | Six times as far as the other Virginia ranges |
| 14 | Chicago | Twice as far as another Chicago range |
| 2, 64 | Atlanta, New York | The other source has no city |

DB-IP gives "Sterling, Virginia" for every address Roblox owns and does not
announce, so that answer alone means nothing. The Virginia ranges are listed
because the other source names Ashburn.

The note was clicked with a virtual pointer, windowed and fullscreen, and the
engine's own log read for the press and release. KWin and sway pass both. Hyprland
0.57.2 loses both and 0.56.2 the windowed one (fullscreen was not tried there),
and clicks work again when the note goes. The same spot without a note passes on
all four.

Not established: that every listed range is right. Two databases can share a
mistake. Roblox can also move a range, and nothing here would notice.

## To check a range again

Compare DB-IP's current City Lite with
`https://stat.ripe.net/data/maxmind-geo-lite/data.json?resource=128.116.x.0/24`,
and time a connection to `128.116.x.3:443`. A time shorter than light needs to
the claimed place and back, or far longer than its neighbours', settles it.

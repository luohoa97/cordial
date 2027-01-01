---
title: "ADR-083: The launcher shows the games played, and places their servers from a shipped table"
---
**Status:** accepted, 2026-12-22

## Context

The engine logs the address of the server it joins, and `game_log` reads it.
People choose servers by distance, and Roblox does not say where one is.
`cordial_plugins::state` had ruled a location out, because it meant sending the
address to a geolocation service.

The launcher's page (ADR-081) also had nothing on it about the games somebody
plays, and nothing said how well the last one ran.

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
4. **The ping is a TCP connection** to `.3` port 443 in the same range, the
   quickest of three, or to another range at the same place when that one is
   silent. Game servers answer neither ping nor TCP. It says "about", since the
   game's own ping is to another machine and includes the server's frame.
5. **What is not known is left out.** A server that was measured and is not in
   the table shows its ping alone.
6. **It is shown in the launcher and never in the game.** The page has the last
   eight games in a row along the bottom, each with its wide picture, the players
   now, the total time played and the day of the last session. That session's
   server, ping, average FPS and 1% lows are in the tooltip and read aloud. A small
   window has only the last game (ADR-081, decision 7). Search results show only
   the time played. A game is joined through `win.join`, like a pasted place ID.

   Until 2026-12-23 they were cards that turned past, one in front. A row shows
   several games at once, does not move by itself, and is GTK's own scrolling.
7. **The history is one file in the profile**, `play-history.json`. It is per
   account, is deleted with the profile, and has its own Clear in Settings.
   Nothing sends it anywhere and plugins cannot read it. The launcher asks Roblox
   about the games in the row, without the account, and a profile that
   requires a VPN asks nothing until its check passes (ADR-016). It asks for the
   pictures, the names now, the players now and the day of the last update, again
   every five minutes while its window is in front.
8. **The client writes it**, since only the client knows when a game starts and
   how it ran. It saves when a game is left, when the run ends and every minute,
   because closing the window in a game never reports leaving. A crash loses a
   minute at most.
9. **FPS is counted over the whole session**, from ten seconds after the join so
   that loading is not in it. "1% lows" is the rate that 99 of 100 frames kept up
   with. The engine drops to one frame a second when nobody touches anything;
   those frames are in neither number. Nor is a gap of five seconds or more,
   which is a hidden window far more often than a freeze.

10. **The pictures are kept in the cache folder**, `game-icons/<profile>`, and asked
    for again after a week. They show what was played, so clearing the history or
    deleting the profile deletes them, and one goes when its game leaves the
    row. Only the wide picture is asked for. A small window, and a played game among
    the search results, show the middle of it. Without one the place stays empty
    and the name is under it.
11. **"Updated" means only that Roblox dates an update after the last session.**
    It does not document what counts as one, so the card does not say more.
12. **Frostbite's sleigh carries the player's own character.** The picture is
    public and asked for by the saved user ID, without the account and under the
    same VPN rule. The sleigh is Cordial's own art, rendered by `tools/sleigh`.
    Since ADR-084, decision 12, the picture is only for where 3D is off or fails.

13. **A game has a menu** (2027-01-01): add it to the desktop's application menu,
    copy its link, remove it. The launcher now writes the history too, so it and
    the client take a lock on the profile's folder around each change.
    The entry runs `--profile=X --place-id=N`. The name is the game creator's own
    text, so it goes only into `Name`, on one line and escaped by `GKeyFile`,
    never into `Exec`. A Flatpak asks the DynamicLauncher portal, because it has no
    access to the host's menu and should not. The entry and its picture are the
    user's, and stay when the history or the profile goes.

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

Not established: that every listed range is right. Two databases can share a
mistake. Roblox can also move a range, and nothing here would notice.

## To check a range again

Compare DB-IP's current City Lite with
`https://stat.ripe.net/data/maxmind-geo-lite/data.json?resource=128.116.x.0/24`,
and time a connection to `128.116.x.3:443`. A time shorter than light needs to
the claimed place and back, or far longer than its neighbours', settles it.

## Changed before it shipped

The place and ping were first a popover over the game for four seconds after a
join. That was the wrong place for them. Two things it established, for whoever
wants to put something over the game: a popover is a surface above the engine's,
so the canvas can stay where it is (ADR-047), and Hyprland up to 0.57.2 ignores a
window popup's input region, so a click on one never reaches the game there.

## Not covered

- Cordial (rosemary) writes the game and the time played, and no server, ping or
  FPS. It reads the client's join and leave lines from the output Rosemary passes
  through, checked in two real games on 2026-12-23. It does not ask Roblox for the
  name. The launcher does that for the games in the row, so an older one that was
  only played there is not found by name in the search.

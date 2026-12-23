# Join a game from the launcher

<!-- description: Search for a game in the launcher, or paste a link or a place ID, and join it. -->
<!-- icon: link -->

Press **Join** in the launcher, or just start typing or paste (Ctrl+V) with the launcher in front. Type a game's name and pick a result with the arrow keys or the mouse, or put in a link you were sent. Press Enter, and Cordial starts the selected profile on that place. It goes through the same launch as **Play**, so it works the same for Cordial (android) and Cordial (rosemary). Esc clears the bar, then closes it; Enter in an empty bar is Play.

## Search

- The results are Roblox's own, up to six, without the advertised ones.
- What you type is sent to Roblox while you type, without your account. Links, place IDs and anything that may be a private server's code (a run of 20 or more letters and digits) are not sent. What Roblox answered is kept in memory while Cordial is open, and not written anywhere.
- A profile that requires a VPN searches only while its check passes. Choosing another profile stops the search and starts it again for that one.
- Roblox does not document this search, so it can stop working. Links and place IDs do not depend on it.
- A name made only of digits is read as a place ID.

Why: [ADR-082](adr/ADR-082-the-launcher-searches-games.md).

## Links and place IDs

| Paste | Joins |
|---|---|
| `https://www.roblox.com/games/<placeId>/<name>`, with or without `www`, a regional subdomain such as `de.roblox.com`, a language in the path, or a query string | That place |
| The same with `?privateServerLinkCode=<code>` | That private server |
| A bare place ID, such as `1818` | That place |
| A `roblox-player:` or `roblox://` link | What the link says |

- The text is read, not fetched: Cordial makes no request to the page you paste. It rebuilds a `roblox://experiences/start?placeId=...` link from the place ID and the private server code and refuses anything else, including other sites, extra lines, spaces and anything over 2048 bytes. A refusal appears as a message over the launcher.
- A `roblox-player:` link pasted with its sign-in ticket loses the ticket first.
- You still sign in as the profile you selected. A link does not choose the account (browser clicks can: [Browser account routing](browser-account-routing.md)).
- Roblox share links (`roblox.com/share?code=...`) are not read yet. Open one in a browser, or paste the game page link instead.
- Only the launcher can use this. Plugins have no way to reach it ([ADR-003](adr/ADR-003-plugin-isolation.md), [ADR-007](adr/ADR-007-host-resources-are-brokered.md)).
- Whether a pasted private server link lands in that server rather than a public one is not checked here: it needs a signed-in account.

A preferred-region option, also asked for in [#254](https://github.com/luohoa97/cordial/issues/254), is not built.

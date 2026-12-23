---
title: "Join a game from the launcher"
description: "Search for a game in the launcher, paste a link or a place ID, or go back to a game you played. The 3D logo with your character is here too."
icon: "link"
---
Press **Join** in the launcher, or just start typing or paste (Ctrl+V) with the launcher in front. Type a game's name and pick a result with the arrow keys or the mouse, or put in a link you were sent. Press Enter, and Cordial starts the selected profile on that place. It goes through the same launch as **Play**, so it works the same for Cordial (android) and Cordial (rosemary). Esc clears the bar, then closes it; a click outside the bar and the results closes it at once; Enter in an empty bar is Play.

## Search

- Games you played on this profile come first, up to three, as soon as what you type matches the beginnings of words in their names. They also work when Roblox's search does not answer.
- The other results are Roblox's own, without the advertised ones. There are up to six rows together.
- When the profile is signed in, games you cannot play are under **not available**, below the results. Click it to see them and why: made for another device, private, or restricted by Roblox. For this the launcher sends Roblox the IDs of the games it found, with your saved login. When signed out, they are among the results. Paid games always are.
- What you type is sent to Roblox while you type, without your account. Links, place IDs and anything that may be a private server's code (a run of 20 or more letters and digits) are not sent. What Roblox answered is kept in memory while Cordial is open, and not written anywhere.
- A profile that requires a VPN searches only while its check passes. Choosing another profile stops the search and starts it again for that one.
- Roblox does not document this search, so it can stop working. Links and place IDs do not depend on it.
- A name made only of digits is read as a place ID.

Why: [ADR-082](/adr/ADR-082-the-launcher-searches-games).

## Games you played

The launcher shows a card for each of the last eight games you played on the selected profile. Click the front card to join that game again, or a card behind it to bring it to the front. With the keyboard, Tab to the card, then use the Left and Right arrows and Enter. The cards move on by themselves every twelve seconds, but not under the pointer or the keyboard focus, for 20 seconds after you moved them, or behind a running game. The cards are hidden while the bar is open and when the window is too small for them.

Each card shows how long you have played the game, when you last did, and the ping and FPS of that session. Hold the pointer over it for the rest, such as where the server was (left out when Cordial cannot place it):

| On the card | What it is |
|---|---|
| Played | Your time in every session together, and when you last played. |
| ms | The time to a Roblox machine near the server. That is not exactly the ping the game shows. |
| Playing, on the picture | How many people are in the game now. |
| Updated, on the picture | Roblox lists an update to the game since you last played. It can be a small one. |
| FPS | The average over the whole session, without the loading, the time you touched nothing and the time the window was hidden. "1% lows" means 99 of 100 frames were at least that fast. |

Search results also show how long you have played a game.

- The history stays on this computer, in the profile's folder. To delete it and the pictures kept with it, go to Settings → Roblox → **Clear play history**. If a game is running, it is added again with the time played after that.
- The launcher asks Roblox for the games' icons, names, players and last updates, without your account. A profile that requires a VPN asks only while its check passes.
- Cordial (rosemary) does not record games yet, and there is no FPS with OpenGL ES.

Why: [ADR-083](/adr/ADR-083-the-server-is-placed-from-a-shipped-table).

## Your character on the logo

When the profile is signed in, the launcher shows its logo in 3D and your Roblox character comes in and sits down on it. To turn it off, go to Settings → General → Theme → **3D logo**.

- Roblox only gives the character's 3D model to somebody signed in. So the launcher sends your saved login to one address, `thumbnails.roblox.com`, when it has no copy of your character yet or you changed it, at most once every ten minutes (up to four tries while Roblox prepares the model). The copy is kept in `~/.cache/cordial/character` and is deleted with the profile.
- When it starts, the launcher also asks Roblox for the public picture of your character, without your account, to see whether it changed. A new look shows up the next time you start the launcher, another account as soon as you close the game you signed in with.
- A profile that requires a VPN asks for nothing while its check does not pass, and the logo stays flat.
- On [Frostbite](/launch-wrapper#frostbite) days the 3D logo has winter colours, and your character rides in a sleigh on it, also in 3D. The same login request is used for that.
- The character stands still while a game runs and while the bar is open.
- The logo stays flat without a graphics card that can draw it quickly, in a small window, in power saver mode, when your desktop's animations are off and in right-to-left languages. A graphics card that was too slow, or whose driver crashed the launcher twice in a row while the logo was first drawn, is tried again after a Cordial update.

Why: [ADR-084](/adr/ADR-084-the-logo-is-drawn-in-3d-with-the-players-character).

## Links and place IDs

| Paste | Joins |
|---|---|
| `https://www.roblox.com/games/<placeId>/<name>`, with or without `www`, a regional subdomain such as `de.roblox.com`, a language in the path, or a query string | That place |
| The same with `?privateServerLinkCode=<code>` | That private server |
| A bare place ID, such as `1818` | That place |
| A `roblox-player:` or `roblox://` link | What the link says |

- The text is read, not fetched: Cordial makes no request to the page you paste. It rebuilds a `roblox://experiences/start?placeId=...` link from the place ID and the private server code and refuses anything else, including other sites, extra lines, spaces and anything over 2048 bytes. A refusal appears as a message over the launcher.
- A `roblox-player:` link pasted with its sign-in ticket loses the ticket first.
- You still sign in as the profile you selected. A link does not choose the account (browser clicks can: [Browser account routing](https://github.com/luohoa97/cordial/blob/main/docs/browser-account-routing.md)).
- Roblox share links (`roblox.com/share?code=...`) are not read yet. Open one in a browser, or paste the game page link instead.
- Only the launcher can use this. Plugins have no way to reach it ([ADR-003](/adr/ADR-003-plugin-isolation), [ADR-007](/adr/ADR-007-host-resources-are-brokered)).
- Whether a pasted private server link lands in that server rather than a public one is not checked here: it needs a signed-in account.

A preferred-region option, also asked for in [#254](https://github.com/luohoa97/cordial/issues/254), is not built.

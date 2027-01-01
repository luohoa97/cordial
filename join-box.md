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

The last eight games you played on the selected profile are in a row along the bottom of the launcher, under **Jump back in**. Click one to join it again. If they do not all fit, scroll with the mouse wheel or swipe. With the keyboard, Tab to a game, then use the Left and Right arrows and Enter.

That is the default layout. In the [others](#layouts) the games are in a list or in a row of small pictures. A window narrower than 700 pixels shows only the last game, under **Join**. It shows none if it is also lower than about 660 pixels, and neither does any window lower than 600. The games are also hidden while the bar is open, except Sidebar's list.

Each game says how long you have played it and when you last did. Sidebar's list only says when, and Backdrop's small pictures have no words. Hold the pointer over a game for the rest, such as where the server was (left out when Cordial cannot place it):

| Shown | What it is |
|---|---|
| Played | Your time in every session together, and when you last played. |
| ms | The time to a Roblox machine near the server. That is not exactly the ping the game shows. |
| Playing | How many people are in the game now. |
| Updated | Roblox lists an update to the game since you last played. It can be a small one. |
| FPS | The average over the whole session, without the loading, the time you touched nothing and the time the window was hidden. "1% lows" means 99 of 100 frames were at least that fast. |

Shelf marks Playing and Updated on the picture. Sidebar and Backdrop write how many are playing beside the chosen game.

Search results also show how long you have played a game.

Right-click a game for its menu, or hold a finger on it. With the keyboard, go to the game and press Shift+F10 or the Menu key. Backdrop has the last game's menu on **Play**.

- **Add to App Menu** puts the game in your desktop's application menu, with its picture. It starts that game on this profile, without opening the launcher. Adding it again replaces the entry. In the Flatpak your desktop asks you to confirm first, and you can change the name there. To delete an entry, use your desktop's menu editor or delete its file, `io.github.luohoa97.Cordial.GamePLACE_PROFILE.desktop` in `~/.local/share/applications`. Clearing the history or deleting the profile leaves it.
- **Copy Link** copies the address of the game's page on roblox.com.
- **Remove from History…** deletes your time in that game and its pictures. If you are in the game, it is added again with the time played after that.

- The history stays on this computer, in the profile's folder. To delete it and the pictures kept with it, go to Settings → Roblox → **Clear play history**. If a game is running, it is added again with the time played after that.
- The launcher asks Roblox for the games' pictures, names, players and last updates, without your account. A profile that requires a VPN asks only while its check passes.
- For games played in Cordial (rosemary) there is no server, ms or FPS.

Why: [ADR-083](/adr/ADR-083-the-server-is-placed-from-a-shipped-table).

## Layouts

To arrange the launcher differently, go to Settings → General → Appearance → **Launcher layout**. The launcher changes at once.

| Layout | What it looks like | Play |
|---|---|---|
| Shelf (default) | The large logo, with the games you played along the bottom. | Opens Roblox |
| Sidebar | Your games in a list, and the one you choose large beside it. | Joins the chosen game |
| Backdrop | The last game you played fills the window, with the others along the bottom. | Joins that game again |
| Player card | Your character, name and time played, beside your games. | Opens Roblox |

- In Sidebar, click a game to choose it and double-click it to join. In the others one click joins.
- In Sidebar and Backdrop, **Home** opens Roblox without joining a game. Both look like Shelf until you have played a game on the profile.
- While a link from your browser is waiting, **Play** opens that link in every layout, and **Home** leaves it waiting. Clicking a game joins the game instead. A game that could not start waits the same way, so **Play** tries it again even after you choose another.
- A window narrower than 700 or lower than 600 pixels has one column in every layout.
- In the three others your character stands and waves instead of sitting on the logo. With **3D logo** off it is Roblox's flat picture of you.
- Player card asks Roblox for your public name, without your account. A profile that requires a VPN asks only while its check passes.

Why: [ADR-081](/adr/ADR-081-the-launcher-is-play-and-join).

## Your character on the logo

When the profile is signed in, the launcher shows its logo in 3D and your Roblox character comes in and sits down on it. To turn it off, go to Settings → General → Appearance → **3D logo**.

- Roblox only gives the character's 3D model to somebody signed in. So the launcher sends your saved login to one address, `thumbnails.roblox.com`, when it has no copy of your character yet or you changed it, at most once every ten minutes (up to four tries while Roblox prepares the model). The copy is kept in `~/.cache/cordial/character` and is deleted with the profile.
- When it starts, the launcher also asks Roblox for the public picture of your character, without your account, to see whether it changed. A new look shows up the next time you start the launcher, another account as soon as you close the game you signed in with.
- A profile that requires a VPN asks for nothing while its check does not pass, and the logo stays flat.
- On [Frostbite](/launch-wrapper#frostbite) days the 3D logo has winter colours, and your character rides in a sleigh on it, also in 3D. The same login request is used for that.
- The character stands still while a game runs and while the bar is open.
- The logo stays flat without a graphics card that can draw it quickly, in power saver mode and when your desktop's animations are off. A window that is too low for the logo has none. A graphics card that was too slow, or whose driver crashed the launcher twice in a row while the logo was first drawn, is tried again after a Cordial update.

Why: [ADR-084](/adr/ADR-084-the-logo-is-drawn-in-3d-with-the-players-character).

## Links and place IDs

| Paste | Joins |
|---|---|
| `https://www.roblox.com/games/<placeId>/<name>`, with or without `www`, a regional subdomain such as `de.roblox.com`, a language in the path, or a query string | That place |
| The same with `?privateServerLinkCode=<code>` | That private server |
| `https://www.roblox.com/share?code=<code>&type=Server` | That private server |
| The same with `type=ExperienceInvite` or `type=ExperienceDetails` | What the invite or game link leads to, which can be the game's page |
| A bare place ID, such as `1818` | That place |
| A `roblox-player:` or `roblox://` link | What the link says |

- The text is read, not fetched: Cordial makes no request to the page you paste. It rebuilds a `roblox://` link from the place ID, or from the code and type of a share link, and refuses anything else, including other sites, extra lines, spaces and anything over 2048 bytes. A refusal appears as a message over the launcher.
- A `roblox-player:` link pasted with its sign-in ticket loses the ticket first.
- You still sign in as the profile you selected. A link does not choose the account (browser clicks can: [Browser account routing](https://github.com/luohoa97/cordial/blob/main/docs/browser-account-routing.md)).
- A share link needs a signed-in profile. Cordial gives Roblox the same link that roblox.com does, and Roblox says so if the link no longer exists. A share link to a game's page opened that page in Cordial (android). **INFERRED:** one to a private server joins it, which nobody has tried yet. Share links to a profile or an item are refused.
- Only the launcher can use this. Plugins have no way to reach it ([ADR-003](/adr/ADR-003-plugin-isolation), [ADR-007](/adr/ADR-007-host-resources-are-brokered)).
- Whether a pasted private server link lands in that server rather than a public one is not checked here: it needs a signed-in account.

## Choose the server

Settings → Roblox → **Server to join** chooses which server a game starts on.

| Choice | What you join |
|---|---|
| Roblox decides (default) | The server Roblox picks |
| Fewest players | The emptiest one Roblox lists. It can be far away |

- It covers games you start from the launcher: a search result, a pasted game link or place ID, and a game you played before. Private server links, `roblox:` links, links you click in your browser and games you open inside Roblox are not covered.
- Cordial asks `games.roblox.com` for the list of servers, without your login. A profile that requires a VPN asks only while its check passes.
- If Roblox gives no list within a few seconds, the game starts as usual and Roblox picks the server.
- In Cordial (android), a game started on a chosen server landed there in 10 of 10 tries. Not checked: **Fewest players** itself in a real game, and Cordial (rosemary).
- The wait is at most about 5 seconds, and up to 10 more for a profile's VPN check. Press **Play** to start without waiting.
- A link that names its server keeps it. If the game could not start, **Play** tries again on a server Roblox picks; click the game again to look for one.

There is no choice of country, region or lowest ping. Why: [ADR-098](/adr/ADR-098-the-launcher-can-join-the-emptiest-server).

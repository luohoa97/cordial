---
title: "ADR-082: The launcher's bar searches games through Roblox's own search"
---
**Status:** accepted, 2026-12-22

## Context

The bar in ADR-081 took a link or a place ID, so joining a game by name meant
finding its page in a browser first. The search the Roblox website uses,
`apis.roblox.com/search-api/omni-search`, answers without signing in. It is not
documented, so it can change or stop without notice.

## Decision

1. **Text that is not a link or a place ID is a search**, 300 ms after the last
   key: Roblox answers four searches a second (`x-ratelimit-limit: 4, 4;w=1`,
   2026-12-22). A chosen row hands its place ID to `win.join`, the same action a pasted
   link goes through, so there is still one launch path.
2. **Links and place IDs never depend on it.** `deep_link::from_pasted` reads
   them first and makes no request. When the search does not answer, the page
   says so and says that a link still works.
3. **Nothing that looks like a link is searched for**, including one Cordial
   cannot read. It may carry a private server's code, which is all it takes to
   get in. A run of 20 or more letters and digits with a digit in it is taken for
   such a code pasted alone. The query stays out of the log too.
4. **The search is signed out.** It carries no cookie and a new session ID each
   time. Roblox sees the text and the machine's address. One request after it is
   signed in, decision 10.
5. **A profile that requires a VPN sends nothing until its check passes**
   (ADR-016). The check runs before every search, since a connection can drop,
   and one at a time: a search waits for a check that is still running. One that
   takes over ten seconds is killed and counts as failed, for the search only: a
   launch waits for it as before. Choosing another profile cancels what was asked
   for the one before.
6. **Two rounds.** The search answers with names, votes and player counts. It
   names the creator of the first game only, as a rule (11 of 14 answers), and
   leaves the rest empty. Those creators and the icons come from `games.roblox.com` and
   `thumbnails.roblox.com`, and the rows are shown before they arrive. Each one
   appears when it comes, so a slow icon holds back nothing else.
7. **Return waits for the answer.** While a search is running the old rows are
   dimmed and nothing is selected, so a fast Return cannot join a game found for
   an earlier word. A played game that matches is the exception, below.
8. **Played games come first, at once.** Up to three games from the play history
   whose name has every typed word at the beginning of a word are shown before
   Roblox answers, and also when it does not. They match what is typed now, so
   Return may join them. When the answer comes they stay where they are and it
   goes under them, or Return would mean another game a moment later. Matching
   makes no request.
9. **Connections are kept for 15 seconds** after a request
   (`cordial_update::http`), so one search after another does not begin with a
   new one. A profile that requires a VPN gets new ones after each check: one
   opened before the VPN was up would go around it. ureq 3.3.0 has a limit of
   its own on idle connections that never applies, so this one is Cordial's.
10. **Games that cannot be played are folded away under the results**, with the
    reason, and are not joined from there. They are not left out: somebody who
    looks for a game should see that it exists and why it is not above. Only
    those that would have been among the results are listed.

    Roblox says so only to an account (`GuestProhibited` otherwise), so the
    profile's saved session goes to `games.roblox.com`, and nowhere else, with the
    IDs of up to twelve games found. The typed text is not in it. Signed out, or
    without an answer in two seconds for each request, all games stay in the
    results. An answer is kept for ten minutes, so typing on asks only for new
    games. After no answer nothing is asked for a minute. Paid games stay in the results, since they can be bought, and so do
    played ones, which are there before the answer (decision 8).

    Roblox judges the device by the User-Agent. Of 454 games on 2026-12-22 it
    refused 5 to Cordial's own name, 4 of them made for phones, and 12 to the same
    name with "Android" added, among them Phantom Forces, which runs here. Only
    the console edition was refused to both, and only that counts: a row too many
    is better than hiding a game that works. What the client itself is taken for
    when it joins is not established.

11. **A request gets five seconds, and few get a second try.** An icon is asked
    for again once, after an HTTP 503, which the image servers now and then answer
    for no reason. A search that Roblox refuses with 429 is sent once more after
    the pause it asks for (five seconds when this was written, and not at all over
    ten), if the text is still the same.

12. **Answers are kept, in memory only.** The answer to a search for a minute, as
    it has the numbers of players in it, and the creators and icons of the last
    200 games until Cordial closes. Every few letters typed is a search for mostly
    the same games, so only the ones not seen before are asked about. A kept
    answer is not waited for, so going back a few letters is immediate. The VPN
    check still comes first: without it a kept answer is not shown either.

Advertised games in the answer are left out. Roblox's order is kept otherwise.

## Changed later

This said that Cordial keeps no play history. It does since
[ADR-083](/adr/ADR-083-the-server-is-placed-from-a-shipped-table), decision 7. A
result that is in it also shows how long it has been played on this profile. The
history is not sent with the search.

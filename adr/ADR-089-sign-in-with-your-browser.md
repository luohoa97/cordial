---
title: "ADR-089: The browser's sign-in can become a profile's, if the user says so"
---
**Status:** accepted, 2026-12-25. Confirmed with one real account.
**Supersedes:** one sentence of [ADR-035](/adr/ADR-035-browser-account-routing), "It is never copied into a saved profile".
**Related:** [ADR-012](/adr/ADR-012-profiles-and-instances), [ADR-013](/adr/ADR-013-per-profile-configuration), [ADR-007](/adr/ADR-007-host-resources-are-brokered), [ADR-058](/adr/ADR-058-partydeck-and-gamescope)
**User page:** [Profiles](/settings#sign-in-with-your-browser)

## Decision

When the browser's Play arrives for an account that no profile is signed in as,
Cordial asks whether to sign that account in. On yes it keeps the session the ticket
was redeemed for as the profile's saved sign-in, and joins the game. On no, nothing
is kept and the link waits for a profile, as before.

The launcher also says how to start this: a banner while nobody is signed in on the
profile, and **Sign In with Browser…** in the profile menu. Both open roblox.com.
Then the banner says to press Play in the browser, until a link comes or the user
cancels. Without it the first person to try this saw Roblox's home page, a launcher
that showed nothing, and took the button for broken.

## Why ADR-035's sentence goes

ADR-035 redeemed the ticket only to learn whose it was, and threw the session away,
because a profile it could match already had one. That left out the person with no
sign-in at all. They got a list of profiles to choose from, none of which could help,
and then Roblox's sign-in page, where the "press and hold" check has refused real
people (see [status](/status#what-is-broken)). They are already signed in, in
the browser that sent the link.

Roblox's own desktop client signs in with this ticket. Nothing new is asked of
Roblox: ADR-035 already redeems it on every Play. What changes is what happens to
the answer.

The other choice was to read the browser's cookies. That is refused for good. It
would take a session nobody handed over, and the code that does it is what an
account stealer is made of.

## A page signing you in to somebody else's account

This is the main threat. Any page can open a `roblox-player:` link with a ticket of
the attacker's own. Whoever is then signed in as the attacker may type, buy or chat
on an account that somebody else reads. The link carries nothing that Cordial could
check to learn who opened it: the ticket and the place are all Roblox puts in it. So
Cordial **cannot prove** that the user pressed Play, and the question is the only
defence:

- Nothing is written before a yes. `Offer::accept` is the one place that writes, and
  the question's button is the one caller.
- It names the **@username**, which is one of a kind, and the profile. The display
  name is left out, because an attacker can choose the victim's. A username with
  anything but visible ASCII is not offered at all.
- Cancel is the default and what Escape does. Yes cannot be pressed for the first
  second, so that a page cannot time its link to land under a click.
- A newer link, Discard, or starting Roblox by hand takes the question away, answered
  no. A yes to one account cannot count for the next.

What is left is somebody who reads another person's name and presses Sign In anyway.

## A sign-in that is already there

It is never replaced. `secrets::signed_out` has to be certain, twice: when the
profile is chosen and again under its lock. A keyring that is locked, slow or broken
is "not certain". `snapshot`, which ADR-035 uses, cannot answer this, because it
returns nothing for "no sign-in" and for "could not look" alike.

- An account goes back to the profile it was signed out of, then to the selected
  profile if nobody is signed in there, then to a new one named after the username.
- If a profile already belongs to the account and its session was refused, or could
  not be checked, Cordial does not offer. A second profile would be no answer.
- Without a usable keyring, `auto` keeps sign-ins in files. A file written there is
  taken over the keyring's copy later (ADR-012), so a profile that has ever been used
  is not certain either and a new one is made. On a computer that never had a keyring
  that costs one extra profile, once.
- Cordial (rosemary) keeps its own login inside the profile, where Cordial does not
  look. So a profile it has been used on is never certain either.
- The bar follows the same rule, so it never says that nobody is signed in when the
  keyring did not answer. Without a keyring it shows on an unused profile only. The
  menu item is there in every case.
- A profile that is open keeps its lock. Its client would save its own signed-out
  cookies over the new ones, so Cordial asks for its window to be closed first.

## How it is kept

In the same store and the same format as the client's own (`cookies.rs`,
`identity.rs`), and read back before it counts. If the second half cannot be saved,
the first is removed. The cookies that name the device stay, as they do when somebody
signs in inside Roblox.

Only the ID, username and display name are saved, which is what
`/v1/users/authenticated` says. The client also keeps an age group, a country and a
membership. Roblox's `age-bracket` answer is a number with no published meaning, so
Cordial does not guess: those fields are left out, and the client writes them itself
when Roblox tells it who signed in, which it does on every signed-in launch
([sign-in](https://github.com/luohoa97/cordial/blob/main/docs/design/sign-in.md) 9.2). Until then it reads them as a signed-out client
does, which for the age group is "not under 13". What an account may do is decided
by Roblox's servers, not by this.

Kept from ADR-035: the ticket leaves the link before it is sent anywhere, answers
have a size limit, redirects are not followed, and neither the ticket nor the session
reaches a command line, an environment, a log or a report. The types that hold them
have no `Debug`.

`CORDIAL_BROWSER_ACCOUNT_ROUTING=0` turns all of it off, the banner included.

## Measured

All with made-up accounts and local servers, on 0.37.3:

- Each of these was taken out in turn, and a test failed each time: checking after a
  yes that the link is still the one waiting, the second before yes, no as the
  default, settling what a deleted profile owes, a silent keyring being "not
  certain", and looking again under the lock.
- A made-up login as the launcher writes it, given to the client with no network:
  the client starts "as a signed-in user", copies the session to its API hosts and
  stays up without the age group and country. The same run on an empty profile starts
  "as nobody signed in" and shows Roblox's Sign In page.

- A page's own link, without a ticket, went from Chrome through `xdg-open` to a
  launcher already running, and a real click there answered it.

- One real account, already signed in in Firefox on another computer, 2026-12-25:
  after the yes the client started "as a signed-in user", showed Home and joined the
  game of the link, with no check. On the same profile half a minute earlier it had
  started "as nobody signed in".

Not known: whether the session lasts, and whether the client meets a check later.
One try with a test account, also on 2026-12-25, never got as far as Play: roblox.com showed its own "press and hold" check when signing
in, in a new and automated Chrome profile. So the check is not only Cordial's, and
this helps somebody who is already signed in in their browser more than somebody who
is not.

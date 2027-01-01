# ADR-106: A list in the repository names Roblox builds that do not work with Cordial

**Status:** proposed, 2026-12-31.
**Extends:** [ADR-033](ADR-033-roblox-versions-are-a-keyed-store.md), [ADR-054](ADR-054-cordial-owns-its-roblox-builds.md) (what Latest runs, what is collected)
**Related:** [ADR-015](ADR-015-fetching-the-roblox-build.md), [ADR-100](ADR-100-a-daily-usage-count.md) (the other request that is not for Roblox)
**User page:** [Builds that do not work yet](../install.md#builds-that-do-not-work-yet)

## Context

Cordial downloads a new Roblox build by itself, and a new build can need something Cordial
does not have yet. Until a Cordial release adds it, everybody on Latest has a game that does
not start, while the build from the day before is still in the store.

## Decision

`known-broken-builds.json` at the root of `main` names those builds. The launcher gets it
from raw.githubusercontent.com with each check for a new build, and keeps it in the store.

```json
{
  "format": 1,
  "builds": [
    { "roblox": "2.738.0.1397" },
    { "roblox": "2.740.0.5", "fixed_in": "0.38.0" }
  ]
}
```

`roblox` is the engine's version as the Version page shows it. `fixed_in` is the first Cordial
release that runs the build: without it, an entry would hold that release back too, and
removing the entry would give older copies of Cordial the broken build.

**What an entry does.** Latest passes over a listed build for the newest one that is not
listed, has loaded here (`.loaded-by`) and can still be launched. A listed build is not offered
as an update or downloaded in the background. That is all.

**What it cannot do.** The list holds versions and nothing else: no address, flag, setting,
text to show or code. An unknown field refuses the whole list, so adding one needs a new format
and a change to this ADR. So a wrong or hostile list, or somebody answering in GitHub's place,
can at worst keep a user on an older build that is already installed and already ran:

- No build older than what is installed is ever fetched.
- If every build here is listed, or none of the others has loaded, the newest runs as before.
- A pin always wins, and a listed build can be pinned or downloaded by hand.
- Collection ignores the list when it picks what to remove. It then spares the newest build
  that has loaded, and the newest of those not listed, so the list can only keep a build.

**No list is no list.** Offline, an error, more than 16 KiB or 64 builds, or anything that does
not parse leaves Cordial as it was without one, and drops the list kept before. A launch itself
never waits for the network (ADR-054): it uses the list from the last check.

**The user is told** on the launcher page, the build button and its window, the Version page
and in `cordial --doctor`.

**On by default, with a switch** under Settings > Version > Updates. Off means no request, and
the kept list is deleted. Roblox updates set to *Only when I check* makes no request either
until the user checks.

## Consequences

- It buys time and no more. Roblox refuses old builds when it chooses, and holding one back
  does not change that.
- A build that loads and then fails in a game counts as one that loaded. Cordial cannot tell
  without the list, which is why the list exists.
- Whoever already has the broken build open keeps it until the next Play.
- One failed request, as on a laptop that starts before its Wi-Fi, drops the list until the
  next check. Keeping the old answer would cover that, and would let a list that was taken back
  hold on for as long as GitHub cannot be reached.
- If the newest build is listed and the one before it was never downloaded, the user stays
  where they are. The Version page can download it.
- GitHub sees an IP address and `Cordial/<version>` at each check.
- The Quest and macOS builds have stores of their own, and the list does not cover them.
- `cordial --update-roblox` still downloads the newest build, as asked. With no window there is
  no check, so a machine without one never has a list.

## Alternatives

- **Shipping the list in a release** is a release, which is what this avoids.
- **A signature on the file.** Whoever can write to `main` can release Cordial, and the worst
  the list can do is above.
- **Version ranges.** One wrong character would name every build.

## Unverified

- That a real broken build is held back for real users: none has been listed yet.
- How soon raw.githubusercontent.com serves a change. It sends `max-age=300`.

#!/usr/bin/env python3
"""Answers the "test first" questions of issue #555 about Roblox's join API.

    tools/probe-join-countries.py PLACE_ID [--lookups N] [--user-agent UA]

Use a THROWAWAY account. The cookie is typed at a prompt, sent to roblox.com
hosts only, and never stored or printed. Join answers hold tickets and your IP
address, so only the server's address and data centre are printed.

--lookups is how many servers to ask about (default 3). Raise it in steps to
find the limit; the probe stops at the first 429.
"""

import argparse
import getpass
import json
import urllib.error
import urllib.request
import uuid


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def call(url, cookie=None, body=None, agent="Roblox/WinInet", csrf=None):
    """(status, parsed JSON or None, headers). Redirects are not followed."""
    headers = {"User-Agent": agent, "Accept": "application/json"}
    if cookie:
        headers["Cookie"] = f".ROBLOSECURITY={cookie}"
    if body is not None:
        headers["Content-Type"] = "application/json"
    if csrf:
        headers["x-csrf-token"] = csrf
    data = None if body is None else json.dumps(body).encode()
    try:
        with urllib.request.build_opener(NoRedirect).open(
            urllib.request.Request(url, data, headers), timeout=20
        ) as answer:
            status, raw, got = answer.status, answer.read(), answer.headers
    except urllib.error.HTTPError as error:
        status, raw, got = error.code, error.read(), error.headers
    token = got.get("x-csrf-token")
    if status == 403 and token and not csrf:
        return call(url, cookie, body, agent, token)
    try:
        return status, json.loads(raw), got
    except ValueError:
        return status, None, got


def summary(answer):
    """The parts of a join answer that are safe to paste into the issue."""
    answer = answer or {}
    script = answer.get("joinScript") or {}
    return {
        "status": answer.get("status"),
        "DataCenterId": script.get("DataCenterId"),
        "MachineAddress": script.get("MachineAddress"),
        "UdmuxEndpoints": [e.get("Address") for e in script.get("UdmuxEndpoints") or []],
        "errors": [e.get("message") for e in answer.get("errors") or []],
        "joinScript keys": sorted(script),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("place", type=int)
    parser.add_argument("--lookups", type=int, default=3)
    parser.add_argument("--user-agent", default="Roblox/WinInet")
    args = parser.parse_args()

    games = "https://games.roblox.com"
    status, listed, _ = call(
        f"{games}/v1/games/{args.place}/servers/Public?limit=100&excludeFullGames=true",
        agent=args.user_agent,
    )
    servers = [s["id"] for s in (listed or {}).get("data", [])]
    print(f"public list, signed out: HTTP {status}, {len(servers)} servers")
    if not servers:
        return

    cookie = getpass.getpass(".ROBLOSECURITY of a THROWAWAY account: ").strip()

    status, nearest, _ = call(
        f"{games}/v2/games/{args.place}/servers/Public?limit=10&orderBy=BestLatency",
        cookie,
        agent=args.user_agent,
    )
    print(f"v2 orderBy=BestLatency, signed in: HTTP {status}")
    for server in (nearest or {}).get("data", [])[:10]:
        print("   ", {k: server.get(k) for k in ("id", "ping", "playing")})

    for version in ("v1", "v2"):
        for n, server in enumerate(servers[: args.lookups], 1):
            status, answer, headers = call(
                f"https://gamejoin.roblox.com/{version}/join-game-instance",
                cookie,
                {"placeId": args.place, "gameId": server, "gameJoinAttemptId": str(uuid.uuid4())},
                args.user_agent,
            )
            print(f"{version} lookup {n}: HTTP {status} {json.dumps(summary(answer))}")
            if status == 429:
                print("    retry-after:", headers.get("retry-after"))
                return
            if status != 200:
                break

    print("For the exact-server question, join this with --join-url and read the join log:")
    print(f"  roblox://experiences/start?placeId={args.place}&gameInstanceId={servers[0]}")


if __name__ == "__main__":
    main()

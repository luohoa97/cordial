#!/usr/bin/env python3
"""Say in an issue that the newest Roblox build fails the signed-out test.

    client_report.py RESULTS_DIR RUN_URL

client.yml runs this after a daily run whose client failed, never for a failed
download. One issue stays open at a time, and a client is named in it once per
Roblox version, however many days it keeps failing. RESULTS_DIR has one
directory for each client that failed, named after it: `roblox`, the version,
beside what tools/signed-out-client.py left, `steps.txt` and `client.log`.
Nothing is reported if it is empty or missing.
"""

import json
import pathlib
import re
import subprocess
import sys

TITLE = "The newest Roblox build fails the daily test"
BOT = "app/github-actions"
LOG_LINES = 60
# Four of these fit in an issue, which holds 65,536 characters.
LOG_CHARS = 12000


def gh(*args, stdin=None):
    return subprocess.run(["gh", *args], input=stdin, check=True, capture_output=True, text=True).stdout


def read(path):
    return path.read_text(errors="replace") if path.exists() else ""


def section(result):
    log = read(result / "client.log")
    missing = sorted(set(re.findall(r'cannot locate symbol "?([\w.@$]+)', log)))
    # Four backticks, so that nothing in the log can end the block early.
    parts = [f"### {result.name}", "````text\n" + read(result / "steps.txt").strip() + "\n````"]
    if missing:
        parts.append("**Missing symbols:** " + ", ".join(f"`{name}`" for name in missing))
    tail = "\n".join(log.splitlines()[-LOG_LINES:])
    parts.append(f"<details><summary>End of Cordial's log</summary>\n\n````text\n{tail[-LOG_CHARS:]}\n````\n\n</details>")
    return "\n\n".join(parts)


def report(version, failed, run_url):
    return "\n\n".join([
        f"Roblox {version} failed the daily signed-out test: [run, with the full log and pictures]({run_url}).",
        "Failed with: " + ", ".join(f"**{result.name}**" for result in failed) + ".",
        *map(section, failed)])


def main(results, run_url):
    failed = sorted(path.parent for path in pathlib.Path(results).glob("*/roblox"))
    if not failed:
        print("no client failed")
        return
    version = read(failed[0] / "roblox").strip()
    # By title and author, so that nobody else's issue is ever commented on. Not
    # with `--author`, which finds nothing for an app.
    found = json.loads(gh("issue", "list", "--state", "open", "--limit", "1000",
                          "--json", "number,title,author,body,comments"))
    issue = next((i for i in found if i["title"] == TITLE and i["author"]["login"] == BOT), None)
    if issue is None:
        body = report(version, failed, run_url)
        print(gh("issue", "create", "--title", TITLE, "--body-file", "-", stdin=body).strip())
        return
    said = [text for text in [issue["body"], *(c["body"] for c in issue["comments"])]
            if f"Roblox {version} failed" in text]
    new = [result for result in failed if not any(f"**{result.name}**" in text for text in said)]
    if not new:
        print(f"#{issue['number']} already has Roblox {version}")
    else:
        body = report(version, new, run_url)
        print(gh("issue", "comment", str(issue["number"]), "--body-file", "-", stdin=body).strip())


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])

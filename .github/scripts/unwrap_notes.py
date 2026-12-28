#!/usr/bin/env python3
"""Print a Markdown file with its hard-wrapped paragraphs and list items joined.

GitHub shows a single newline as a space in a repository file, but as a line
break in a release body. The notes in docs/releases are wrapped, so they go
through this before they become a release page.

Only newlines inside running text change. Code fences, tables, headings,
lists, callouts and explicit line breaks stay as they are. Relative links become
links to the file at the tag.

    unwrap_notes.py docs/releases/v1.2.3.md > body.md
"""

import re
import sys
from pathlib import Path
from urllib.parse import urljoin

FENCE = re.compile(r" *(?:[-*+] +|\d+[.)] +)?(`{3,}|~{3,})")
# Lines that stand alone: headings, table rows, HTML, link definitions, rules.
ALONE = r"#{1,6} |\||</?[a-z]+[ >]|<!--|\[[^\]]+\]: |[-=*_]{3,} *$"
# Never joined to the line above.
STARTS = re.compile(rf" *(?:[-*+] |\d+[.)] |`{{3}}|~{{3}}|{ALONE})")
# Never joined to the line below.
ENDS = re.compile(rf" *(?:\[!\w+\] *$|{ALONE})")


def unwrap(text: str) -> str:
    out: list[str] = []
    fence = ""  # the marker that opened the code block we are in
    joinable = False  # whether the last line in `out` is running text
    quoted = False
    for line in text.split("\n"):
        quote = re.match(r" *> ?", line)
        inner = line[quote.end() :] if quote else line
        mark = FENCE.match(inner)
        if fence:
            out.append(line)
            if mark and mark[1].startswith(fence) and not inner.strip(" `~"):
                fence = ""
            continue
        starts = STARTS.match(inner)
        # Four spaces after a blank line may be indented code. Leave it alone.
        code = not joinable and not starts and inner.startswith("    ")
        if joinable and inner.strip() and not starts and quoted == bool(quote):
            out[-1] += " " + inner.lstrip()
        else:
            out.append(line)
        fence = mark[1] if mark else ""
        quoted = bool(quote)
        joinable = bool(
            inner.strip()
            and not mark
            and not code
            and not ENDS.match(inner)
            and not inner.endswith(("  ", "\\"))
        )
    return "\n".join(out)


def absolute(text: str, tag: str) -> str:
    """Point relative links at the tagged files. A release page has no folder."""
    base = f"https://github.com/luohoa97/cordial/blob/{tag}/docs/releases/"
    return re.sub(
        r"\]\((?![a-z]+:|#)([^)\s]+)\)",
        lambda m: f"]({urljoin(base, m[1])})",
        text,
    )


if __name__ == "__main__":
    with open(sys.argv[1], encoding="utf-8", newline="") as notes:
        sys.stdout.write(absolute(unwrap(notes.read()), Path(sys.argv[1]).stem))

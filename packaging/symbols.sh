#!/usr/bin/env bash
# The function names and addresses of Cordial's programs, to name the
# `cordial-run+0x1234` of a report (ADR-110).
#
# symbols.sh OUT.gz PROGRAM_OR_DEBUG_FILE...
#
# Fails on a file with no build id or no functions, so that a package cannot be
# released with reports that match nothing.
set -euo pipefail

out=$1
shift

for f in "$@"; do
    # cordial-run-0.37.9-1.fc44.x86_64.debug is cordial-run.
    name=${f##*/}
    name=${name%.debug}
    name=${name%%-[0-9]*}
    id=$(readelf -n "$f" | awk '/Build ID:/ {print $3}')
    [ -n "$id" ] || { echo "error: $f has no build id" >&2; exit 1; }
    # A report's offset is from the load address, which is an nm address only
    # while the first segment is at 0.
    first=$(readelf -lW "$f" | awk '$1 == "LOAD" && !seen++ {print $3}')
    [[ $first =~ ^0x0+$ ]] || { echo "error: $f loads at $first, not 0" >&2; exit 1; }
    functions=$(nm -n -C --defined-only "$f" | awk '$2 ~ /^[tTwW]$/')
    [ -n "$functions" ] || { echo "error: $f has no function names" >&2; exit 1; }
    printf '== %s build %s\n%s\n' "$name" "$id" "$functions"
done | gzip -9n >"$out"

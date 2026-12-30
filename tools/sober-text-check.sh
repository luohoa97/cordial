#!/usr/bin/env bash
# Does Sober patch the engine's code, or run it unmodified?
#
# This decides whether docs/analysis/flag-init.md §30 is right that the value RbxStorage fails on
# cannot be reached through any host interface, leaving only the memory write ADR-001 rules out.
# Sober reaches `RbxStorage::init [INIT] user: flagLoaded`, so:
#
#   0 differing bytes  -> a legitimate route exists and §30 is wrong.
#   anything above 0   -> Sober patches, §30 stands, and the decision is ADR-001's.
#
# **Zero is not proof of innocence**: a data byte can be forced without touching text. Zero only
# rules out code patching.
#
# ## Why it needs root
#
# Sober is a Flatpak whose engine runs in the sandbox's PID namespace, so no host /proc/<pid>/maps
# shows the mapping and `flatpak enter` needs CAP_SYS_ADMIN. `nsenter -p -m` crosses it. Check the
# control first, without privileges:
#
#     tools/engine-text-diff.py            # against a running cordial-run
#
# ## Usage
#
#     tools/sober-text-check.sh            # launches Sober if it is not running
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DIFF="$HERE/engine-text-diff.py"
[ -x "$DIFF" ] || { echo "missing $DIFF" >&2; exit 1; }

pid_of_sober() { pgrep -f 'bwrap.*sober' 2>/dev/null | head -1; }

PID="$(pid_of_sober)"
if [ -z "$PID" ]; then
    echo "Sober is not running; starting it. Wait for the landing page, then"
    echo "come back to this terminal and press Enter."
    flatpak run org.vinegarhq.Sober >/dev/null 2>&1 &
    # The engine takes a few seconds to map; a prompt is more honest than a
    # fixed sleep that is wrong on a slow disk.
    read -r -p "Press Enter once Sober has reached its landing page... " _
    PID="$(pid_of_sober)"
fi

[ -n "$PID" ] || { echo "could not find Sober's bwrap process" >&2; exit 1; }
echo "Sober bwrap pid $PID — entering its namespaces (this is the sudo prompt)"

# `--mount-proc` is an `unshare` option, not an `nsenter` one; `-m` already
# brings the sandbox's /proc along with its mount namespace.
#
# The script is fed on stdin rather than by path: inside Sober's mount namespace
# this repository does not exist, so a path argument would resolve to nothing.
# The redirect is performed by this shell, on the host, before nsenter runs.
sudo nsenter -t "$PID" -p -m /usr/bin/python3 - < "$DIFF"

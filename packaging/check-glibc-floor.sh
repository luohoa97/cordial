#!/usr/bin/env bash
# Refuse to ship a binary that needs a glibc newer than the floor.
#
# Building on a newer host silently binds new symbol versions (`std::log10` on a float becomes
# `log10f@GLIBC_2.43`), and the package or AppImage then refuses to run on every older system. A
# build container's version bump is invisible in a diff, hence a check.
set -euo pipefail

# The oldest glibc Cordial claims to run on. Raise this deliberately, in a
# commit that says which distribution it drops, never to make this script pass.
FLOOR="${CORDIAL_GLIBC_FLOOR:-2.39}"

fail=0
for bin in "$@"; do
  if [ ! -f "$bin" ]; then
    echo "check-glibc-floor: $bin does not exist" >&2
    exit 2
  fi
  # `objdump -T` lists the versioned symbols this binary imports. The version
  # node names are what rpm turns into `libc.so.6(GLIBC_x.y)` requirements, so
  # reading them here asks the same question the package manager will.
  highest=$(objdump -T "$bin" | grep -oE 'GLIBC_2\.[0-9]+' | sort -uV | tail -1 || true)
  if [ -z "$highest" ]; then
    echo "  $bin: no versioned glibc imports"
    continue
  fi
  want="GLIBC_$FLOOR"
  if [ "$(printf '%s\n%s\n' "$want" "$highest" | sort -V | tail -1)" != "$want" ]; then
    echo "  $bin: needs $highest, floor is $want" >&2
    echo "    symbols responsible:" >&2
    objdump -T "$bin" | grep "$highest" | awk '{print "      " $NF, $(NF-1)}' | sort -u >&2
    fail=1
  else
    echo "  $bin: highest is $highest, within $want"
  fi
done

if [ "$fail" -ne 0 ]; then
  cat >&2 <<'WHY'

A symbol above the floor makes the .rpm uninstallable and the AppImage
unportable. Two ways out, in order of preference:

  1. Stop using the symbol. It is usually one call, and usually a float
     variant of a maths function whose double version has been GLIBC_2.2.5
     since forever -- `log10f` was exactly that.
  2. Build in a container whose glibc is the floor, so the compiler binds to
     the older version node.

Do not raise CORDIAL_GLIBC_FLOOR to make this pass.
WHY
  exit 1
fi

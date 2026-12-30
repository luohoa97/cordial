# Investigating

The incidents behind the investigating rules in [AGENTS.md](../../AGENTS.md), and
a few traps.

## Why the trace comes before the binary

Over one long session, **nine consecutive conclusions drawn from reading the
stripped binary were wrong**, and every conclusion drawn from running something
held up. Agents are unusually prone to this, because reasoning from a binary feels
like progress. The capture in `docs/traces/` turns most questions about what the
engine expects into a lookup.

## Why Sober's tracker comes first

"Characters are invisible until the box loses focus" was being investigated from
first principles. Sober #987 reported it word for word and was closed by
inactivity, with a comment that it went away on KDE Plasma. Sober #1026, still
open when read on 2026-08-24, narrowed it: only in fullscreen, only on Wayland, on
Sway, DWL and Hyprland but not KDE, and one reporter pinned it to the surface
being as large as the output. None of that was going to come from reading our own
code. Read the comments, and remember that an issue closed unfixed is still
evidence about the symptom.

## Instruments that cannot tell two states apart

On 2026-09-16 seven conclusions were reached and retracted in a day, all of one
shape. `grep -i quest` matched `Request`. A grep on `main`, with the work on
another branch, read as "nothing there". `df` straight after `rm -rf` on btrfs
with `discard=async` had not reclaimed yet. `grep -c` exiting 1 on zero matches
ended an `&&` chain early. `head -4` cut the exception off a traceback.
**Before believing a negative, ask what the instrument prints when the answer is
yes.** Cumulative counters are the same trap: `pgsteal_kswapd` integrates since
boot, and one read as a rate gave a confident, wrong diagnosis of thrashing.

`CORDIAL_LOG=linker::paths=trace` traces filesystem calls and not `dlopen`, which
is `linker::dlopen`. Its silence was once reported as proof that the engine never
tried to open a VR runtime.

## A hook that registers and never binds

libjnivm binds by descriptor and a mismatch is silent: the hook registers, the
symbol resolves, and the engine still reports `Constructed Unresolved symbol`, or
calls a default and gets zero. If a method returns a Java class, the C++ return
type has to be that class; `Object` is not a wildcard. Static against instance
comes from the dex's `ACC_STATIC` bit, not from a JNI trace line with a
`java/lang/Class` receiver. `tools/hook_descriptors.py` checks every hook against
the dex.

After changing a shared Java class, check that the run started: an abort at
`JNI_OnLoad` reports zero unanswered methods, which looks like a total fix.

## Symbols

Why a missing libc import is no longer a blocker, and why a symbol nothing can
answer still stops the client:
[ADR-034](../adr/ADR-034-symbol-resolution-asks-the-library.md).

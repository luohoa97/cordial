#!/usr/bin/env python3
"""Compare a process's in-memory engine text against the file it was loaded from.

Executable pages of a PIE carry no relocations on x86-64, so a faithful loader
leaves `.text` byte-identical to the file it mapped. A non-zero difference count
is code patching. Zero is not proof of innocence -- a data byte can be forced
without touching text, which is exactly what mocktail's own flags-loaded patch
does -- but it does rule out the 116 `PatchCode` sites that sit beside it there.

Written for one question `docs/analysis/flag-init.md` §22.1 could not answer: is
the engine's flags-loaded state reachable through the interface Roblox exposes to
its host application, or does every implementation that reaches it force it?
Cordial cannot reach it, after fifteen eliminated candidates. Sober reaches it.

**"mocktail forces it" was wrong on this build, and this docstring said so for
months.** `ForceNativeFlagsLoadedForTaskScheduler` is gated behind
`MOCKTAIL_PATCH_NATIVE_FLAGS_LOADED`, which `IsEnabled` refuses unless
`g_allow_legacy_binary_patches` is set, and that comes from a per-Build-ID
profile enabling it for 2.721.1108 only. On 2.734.917 -- the build in
`~/.cache/cordial/lib/x86_64`, byte-identical Build ID -- mocktail prints
`legacy binary patches: disabled` and its store comes up anyway. So there are
three implementations reaching this state legitimately, not two, and mocktail
is a *better* control than Sober for Cordial's purposes: same Build ID, same
host, not an Android environment. See `docs/analysis/flag-init.md` §45.

Usage:

    tools/engine-text-diff.py [--pid PID] [--lib /path/to/libroblox.so]

Cordial is its own control: run it against a live `cordial-run` and it must
report zero differing bytes, because Cordial does no patching -- ADR-001 makes
the primitive absent rather than disabled. **A non-zero reading against Cordial
means this script is wrong, not that Cordial is.** Run that control before
believing any reading taken against anything else.

**Sober needs root and a namespace hop**, because it is a Flatpak and its engine
runs inside the sandbox's PID namespace -- no host `/proc/<pid>/maps` contains
the mapping at all, and `flatpak enter` needs `CAP_SYS_ADMIN`:

    flatpak run org.vinegarhq.Sober &     # let it reach the landing page first
    sudo nsenter -t $(pgrep -f 'bwrap.*sober' | head -1) -p -m --mount-proc \\
        /usr/bin/python3 /path/to/tools/engine-text-diff.py

`nsenter -p -m` joins Sober's PID and mount namespaces, which makes the inner
processes visible and Sober's own copy of the engine readable at the path its
mapping names.

## Naming, and a correction

An earlier version of this docstring said Cordial maps the engine anonymously.
**That is wrong** -- running the tool shows Cordial's mapping does name its file,
and the tool now prefers that name as its own reference, which removes any
question of whether the process loaded the same build as `--lib`. The claim came
from the mapping being invisible in a host-side scan while Sober was running,
which was the PID namespace, not the naming.

The size fallback stays for the case where a loader really does map
anonymously. It matches the executable `PT_LOAD` size read out of the reference
ELF rather than "any large executable anonymous mapping", because the first
version of this script did the latter and confidently selected a 512 MB JIT
arena belonging to Chrome.
"""

import argparse
import glob
import os
import struct
import sys

DEFAULT_LIB = os.path.expanduser("~/.cache/cordial/lib/x86_64/libroblox.so")


def exec_segment(path):
    """The (file offset, memory size) of the ELF's executable PT_LOAD.

    Read by hand rather than with pyelftools, which is not a dependency this
    repository has and is not worth adding for sixteen bytes of header.
    """
    with open(path, "rb") as f:
        data = f.read(64)
        if data[:4] != b"\x7fELF" or data[4] != 2:
            raise SystemExit(f"{path} is not a 64-bit ELF")
        e_phoff, = struct.unpack_from("<Q", data, 0x20)
        e_phentsize, e_phnum = struct.unpack_from("<HH", data, 0x36)
        f.seek(e_phoff)
        table = f.read(e_phentsize * e_phnum)
    for i in range(e_phnum):
        p = table[i * e_phentsize:(i + 1) * e_phentsize]
        p_type, p_flags = struct.unpack_from("<II", p, 0)
        if p_type != 1:  # PT_LOAD
            continue
        if not p_flags & 0x1:  # PF_X
            continue
        p_offset, = struct.unpack_from("<Q", p, 0x08)
        p_filesz, = struct.unpack_from("<Q", p, 0x20)
        return p_offset, p_filesz
    raise SystemExit(f"{path} has no executable PT_LOAD")


def joined(lines):
    """The executable mappings in `lines`, with neighbours of one file as one.

    Changing the protection of one page splits its mapping in three, and they
    stay split after it is put back. Comparing only the first piece reported a
    patched engine as unpatched.
    """
    out = []
    for line in lines:
        fields = line.split()
        if len(fields) < 5 or "x" not in fields[1]:
            continue
        lo, hi = fields[0].split("-")
        if out and out[-1][0].split("-")[1] == lo and out[-1][5:] == fields[5:]:
            out[-1][0] = f"{out[-1][0].split('-')[0]}-{hi}"
        else:
            out.append(fields)
    return out


def candidates(pid_filter):
    for m in sorted(glob.glob("/proc/[0-9]*/maps")):
        pid = m.split("/")[2]
        if pid_filter and pid != pid_filter:
            continue
        # No point selecting a mapping whose memory cannot then be read.
        if not os.access(f"/proc/{pid}/mem", os.R_OK):
            continue
        try:
            with open(m) as fh:
                for fields in joined(fh):
                    yield pid, fields, " ".join(fields)
        except OSError:
            continue


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pid", help="restrict to one process")
    ap.add_argument("--lib", default=DEFAULT_LIB, help="the engine the process loaded")
    ap.add_argument(
        "--tolerance",
        type=int,
        default=0x200000,
        help="how far a mapping's size may sit from the segment's, in bytes",
    )
    args = ap.parse_args()

    # The reference is optional, because inside another process's mount
    # namespace the host's copy of the library is not on the filesystem. When it
    # is missing the size-matching fallback cannot run, but the named-mapping
    # path below can — and that path is better anyway, since it reads the file
    # the process actually mapped rather than one we hope is the same build.
    if os.path.exists(args.lib):
        seg_off, seg_size = exec_segment(args.lib)
        print(f"reference {args.lib}: executable PT_LOAD at 0x{seg_off:x}, {seg_size} bytes")
    else:
        seg_off, seg_size = 0, -1
        print(f"no reference at {args.lib}; relying on the mapping naming its own file")

    # A named mapping is its own reference and is preferred: it removes any
    # question of whether the process loaded the same build as `--lib`. Sober
    # and Cordial both map anonymously, so this is the unusual case, but when it
    # happens the file is read through /proc/<pid>/root so a sandboxed path
    # still resolves.
    found = None
    for pid, fields, line in candidates(args.pid):
        lo, hi = (int(x, 16) for x in fields[0].split("-"))
        named = fields[-1] if fields[-1].startswith("/") and "libroblox" in fields[-1] else None
        if named:
            sandboxed = f"/proc/{pid}/root{named}"
            ref = sandboxed if os.path.exists(sandboxed) else named
            try:
                off, size = exec_segment(ref)
            except SystemExit:
                continue
            print(f"mapping names its file; using {ref} as the reference")
            found = (pid, lo, hi, line, ref, int(fields[2], 16), size)
            break
        # Only when a reference actually exists. With `seg_size` at -1 the
        # comparison below matches almost any mapping, and it did: the first
        # run of this inside Sober's namespace selected a 73 KB region and then
        # died trying to read a reference that was never there.
        if seg_size > 0 and abs((hi - lo) - seg_size) <= args.tolerance:
            found = (pid, lo, hi, line, args.lib, seg_off, seg_size)
            break

    if not found:
        # Say what *was* mapped, rather than only that nothing matched. Without
        # a reference the only usable route is a mapping that names its file,
        # and if none does then that is the thing to report.
        print("candidate executable mappings over 8 MB, for whoever reads this next:")
        for pid, fields, line in candidates(args.pid):
            lo, hi = (int(x, 16) for x in fields[0].split("-"))
            mb = (hi - lo) / 1e6
            if mb >= 8:
                print(f"  pid {pid}  {fields[0]}  {mb:8.1f}MB  {fields[-1]}")
        print(
            "no readable process has a mapping matching that segment.\n"
            "Sober's engine lives in the Flatpak PID namespace and needs\n"
            "`sudo nsenter` -- see the module docstring."
        )
        return 1

    pid, lo, hi, line, ref, seg_off, seg_size = found
    size = min(hi - lo, seg_size)
    print(f"pid {pid}  {fields_of(line)}")

    with open(f"/proc/{pid}/mem", "rb", 0) as mem, open(ref, "rb") as f:
        mem.seek(lo)
        live = mem.read(size)
        f.seek(seg_off)
        disk = f.read(size)

    n = min(len(live), len(disk))
    diffs = [i for i in range(n) if live[i] != disk[i]]
    print(f"compared {n} bytes of executable text")
    if n < seg_size:
        print(f"INCOMPLETE: the segment is {seg_size} bytes, so {seg_size - n} were not compared")
    print(f"DIFFERING BYTES: {len(diffs)}")
    for i in diffs[:12]:
        print(f"  +0x{seg_off + i:x}: file {disk[i]:#04x} -> memory {live[i]:#04x}")
    if len(diffs) > 12:
        print(f"  ... and {len(diffs) - 12} more")
    return 1 if n < seg_size else 0


def fields_of(line):
    parts = line.split()
    return f"{parts[0]} {parts[1]}"


if __name__ == "__main__":
    sys.exit(main())

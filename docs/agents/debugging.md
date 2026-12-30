# Debuggers

Why the debugger comes first, why both of them, and how to install one. The rules
are in [AGENTS.md](../../AGENTS.md#ask-a-debugger-before-you-theorise).

On 2026-08-21 a stuck client took most of a session of guessing: four theories,
three of them scored with instruments that read the same in every run. One
`thread apply all bt` settled more in thirty seconds than any of it.

## Attaching

`cordial_backtrace` in `tools/cordial-mcp.py` is the short way: it quotes the
process's CPU beside the stacks and retries with gdb when lldb cannot unwind.
`cordial_debugger` runs arbitrary commands
([ADR-019](../adr/ADR-019-development-control-surface.md)). By hand:

```bash
ps -o pid,args -p "$(pidof cordial-run)"      # which client is yours
lldb -p PID -b -o 'thread backtrace all -c 12'
gdb -p PID -batch -ex 'thread apply all bt 12'
```

lldb is the default because the build already requires Clang, not because it is
faster.

## Why gdb stays installed

On 2026-08-22 a deadlocked client gave lldb one frame for every thread:

    frame #0: libc.so.6`__syscall_cancel_arch_end

gdb walked the same process and named both halves of the deadlock. The return
address sat on a zero-size label at the end of glibc's cancellable-syscall region,
so lldb found no function bounds and no unwind plan. That is one address, not a
weaker unwinder in general.

## Reading the main thread

It normally sits in `epoll_wait` under `looper::pump`, and the same stack appears
whether it is polling or blocked. Low CPU alone does not mean stuck either, since
the idle backoff puts the engine's empty polls to sleep. `cordial_loopers` says
when each looper last found anything.

A thread in `zbus::block_on` is waiting for the answer to a D-Bus call, and
`cordial_bus::call` has no time limit. A lock that is still held sixty seconds
later is a different claim from one seen once.

## Installing

One maintainer's host is an immutable Fedora, so check what yours has. There
`dnf install gdb` needs `rpm-ostree` and a reboot, and a containerised gdb
installs and then cannot attach (`ptrace: Operation not permitted`, whatever
flags it is given, because rootless podman's user namespace is not an ancestor of
the tracee's). `brew install gdb` puts a working one in `$HOME`:

```bash
export PATH=/home/linuxbrew/.linuxbrew/bin:$PATH
```

`eu-stack` comes the same way and needs no symbols, but leaves `libroblox` frames
as bare addresses.

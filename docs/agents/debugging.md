# Debuggers

Attaching, reading a backtrace, and installing a debugger.
The host described here is one maintainer's immutable Fedora machine; check what yours has.
The rules themselves are in [AGENTS.md](../../AGENTS.md). This page is the long form
it was trimmed from: the explanations and the incidents behind them.

## Ask a debugger before you theorise

**lldb attaches to a running Cordial, and on a frozen one it is the fastest
answer in this repository.** A stuck client took most of a session of guessing
on 2026-08-21 -- four theories, three of them scored with instruments that were
constant across every run -- and one `thread apply all bt` settled more in
thirty seconds than any of it.

```bash
export PATH=/home/linuxbrew/.linuxbrew/bin:$PATH
ps -o pid,args -p "$(pidof cordial-run)"      # which client is yours
lldb -p PID -b -o 'thread backtrace all -c 12'
```

Not `pgrep -f`: it matches the shell running it as well.

lldb rather than gdb because Cordial is a Clang project by necessity -- AOSP's
bionic does not build with GCC -- so it is the toolchain already required.
**Not for speed:** attach-and-backtrace measured 1.63 s and 1.56 s against gdb's
1.64 s and 1.65 s here, which is a tie. gdb still works and the equivalent is
`gdb -p PID -batch -ex 'thread apply all bt 12'`.

**Keep gdb to hand, because lldb cannot unwind every stack.** This paragraph
used to say both resolved Cordial frames to file and line, which is true of an
ordinary address and false of the one that mattered. On 2026-08-22 a genuinely
deadlocked client gave lldb nothing but

    frame #0: libc.so.6`__syscall_cancel_arch_end

for every thread, twice, including with disassembly display off. gdb walked the
same process and named both halves of the deadlock. Without it the bug would
not have been found.

The cause is specific and worth knowing rather than generalising from: the
return address landed on `__syscall_cancel_arch_end+0`, a bare zero-size label
marking the end of glibc's cancellable-syscall region. At offset zero of a
symbol with no size there are no function bounds and so no unwind plan, and the
walk stops; gdb gets past it on its own heuristics. **lldb is not the weaker
unwinder in general** -- on a `sleep(300)` stopped mid-function it produced five
correct frames to gdb's four. Nor is it a missing-symbol problem: gdb reported
debuginfod off, this host has no glibc debuginfo, and it still unwound from
`.eh_frame` alone.

`cordial_backtrace` now notices a stack that did not unwind and retries with
gdb, saying so. **A one-frame backtrace is not an answer**, and reporting one as
though it were is the broken instrument this file's opening rule is about.

Easier still, and preferred, is to let the development MCP do it:
`tools/cordial-mcp.py` exposes `cordial_backtrace` (which quotes the process's
CPU beside the stack, because that is the reading everyone gets wrong) and
`cordial_debugger` for arbitrary commands. It also screenshots the client out of
its own swapchain and drives its input, which is how a freeze should be
investigated now -- see [ADR-019](../adr/ADR-019-development-control-surface.md).

Installation is the part worth writing down, because two other routes look
obvious and both fail. This host is immutable ostree, so `dnf install gdb` needs
`rpm-ostree` and a reboot. Containerised gdb is worse: it installs fine and then
cannot attach at all -- `ptrace: Operation not permitted` even with `--pid=host
--privileged --cap-add=SYS_PTRACE --security-opt seccomp=unconfined`, because
rootless podman puts the tracer in a user namespace that is not an ancestor of
the tracee's, and no flag fixes that. `yama/ptrace_scope` is already 0 here, so
that is not the obstacle either. **Homebrew is, and it needs neither root nor a
reboot:** `brew install gdb` drops a working gdb 17.2 in `$HOME`. `eu-stack`
comes from the same place and is a decent second best -- it needs no symbols and
is a single command -- but it leaves libroblox frames as bare addresses and, more
importantly, printed a contended lock (async-io's, since removed) as an
unresolved frame where gdb named `Mutex<polling::Events>` and the source line.

What to read first, and what each answer means:

- **The main thread.** Healthy, it sits in `epoll_wait` inside
  `looper::pump` and spins -- about 2.5 M polls a second with the census on. The
  same stack at 0.4% CPU means it is *blocking* rather than polling, so the
  engine asked for a blocking wait and nothing woke it. That distinction is
  invisible in a backtrace alone: **always quote the process's CPU beside the
  stack**, or the two states look identical.
- **A thread named `zruntime`** is zbus's, one for each thread that has opened a
  D-Bus connection still in use. Idle, it sits in `epoll_wait` inside
  `zruntime::driver::helper` and uses no CPU: two of them, 0 ticks over five
  seconds. A thread stopped in `zbus::block_on` is waiting for an answer to a
  D-Bus call, and `cordial_bus::call` has no time limit.
- **A thread in `Mutex::lock_contended`** is worth a second look. Up to 0.37 it was
  usually innocent, because zbus 5 ran on async-io, whose driver thread waits its
  turn on `Mutex<polling::Events>`. Nothing in Cordial uses async-io since zbus 6.
- **Zero CPU does not disprove a deadlock.** A thread blocked on a futex burns
  nothing; that is what blocking is. This was got backwards once already, and it
  killed a live lead for an afternoon.

Sample twice. A single `bt` catches transient states, and a lock that is still
held sixty seconds later is a different claim from one seen once.

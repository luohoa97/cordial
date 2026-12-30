---
title: "ADR-078: A crash describes itself, and then happens as before"
---
**Status:** proposed, 2026-12-21.
**Related:** [ADR-001](/adr/ADR-001-in-process-hooking) (no in-process hooking), [ADR-075](/adr/ADR-075-one-log-filter) (the log this writes into)

## Decision

`cordial-run` handles `SIGSEGV`, `SIGBUS`, `SIGILL`, `SIGFPE`, `SIGTRAP` and
`SIGABRT`. The handler prints a report to stderr, which the launcher shows on
the crash page and writes to the session file:

- the signal, its code, and the fault address or the process that sent it
- the thread's name and id, and its registers
- the program counter as `libroblox.so+0x1234`
- up to 24 code addresses found on the stack, in the same form

Then it puts back the action it replaced and queues the same signal again, so
the exit status, the core dump and Rust's "has overflowed its stack" message are
what they were. Every engine thread gets an alternate signal stack, or its own
stack overflow could not be reported.

A Rust panic, in every Cordial program, is followed by its backtrace. Setting
`RUST_BACKTRACE` to anything puts Rust's own behaviour back.

## Why this is not what ADR-001 rejects

It changes nothing the engine does. No engine code or memory is written, no
engine function is replaced, and the handler runs only once the process is
already ending. It never resumes the engine, skips the instruction or retries.
What it reads is the crashing thread's registers and stack and the process's
memory map, all of which are in the core dump the kernel writes anyway.

Three things keep it there, and a change to any of them needs this record changed:

- No plugin, setting or message can reach the handler or supply one.
- It does not return to the engine, unlike `old_cpu`'s `SIGILL` handler, which
  exists to do that and stays in front of this one where it is needed.
- The engine's own `sigaction` calls are obeyed. If a Roblox build installs a
  crash handler, that one wins and this report is lost. The x86-64 engine
  2.749.0.1427 installed none in 75 seconds signed out: it only set `SIGPIPE`.

## Why it is written the way it is

The handler can run with any lock held and the heap broken, so it uses no
allocation, no locks and no `tracing`. That is also why it has its own reader of
`/proc/self/maps`: `dladdr` does not know a library that Cordial's own linker
loaded.

The stack is scanned for code addresses rather than unwound. glibc's
`backtrace()` can take the loader's lock, and `INFERRED`, it would stop at the
first engine frame, because it only finds unwind tables for libraries glibc
loaded. The scan can list an address left over from
an earlier call, and the report says so.

The report stays in the user's own log until they share it. If they turned on
[log reports](/adr/ADR-101-log-reports-are-opt-in-and-filtered), it is sent without the
registers. A register can hold up to eight bytes of anything, part of a typed password
included; that was judged a fair price for knowing which pointer was bad.

# Driving and inspecting the client

The development MCP and what each tool answers.
The rules themselves are in [AGENTS.md](../../AGENTS.md). This page is the long form
it was trimmed from: the explanations and the incidents behind them.

## Reach for the MCP first

**`tools/cordial-mcp.py` is how this client is driven, inspected and debugged.
Prefer it to anything you would otherwise write yourself.** Start the client and
attach:

```bash
just dev --play      # opens the window and starts playing, no button press
just mcp             # what an agent's MCP configuration runs; finds the socket itself
```

`just dev` and `just client` turn the control surface on by default, and `just
mcp` finds whichever client bound a socket most recently, so there is no pid to
look up.

It searches only `$XDG_DATA_HOME/cordial`, with its own `XDG_DATA_HOME`. A test
client with its own data root is somewhere else, so an MCP server started with the
normal environment does not see it and attaches to the user's client if one is
running. Start the server with the client's `XDG_DATA_HOME`, or give it the socket
with `just mcp --socket PATH`.

What it gives you, and why each one exists:

- **`cordial_screenshot`** reads the frame out of Cordial's own Vulkan
  swapchain, so it is unaffected by occlusion, by another window covering the
  client, or by the window being off-screen. It is also the only thing on this
  host that can photograph a Wayland window at all — five other routes were
  tried and every one was refused by the compositor or the kernel.
- **`cordial_info`** returns the present count. **Called twice a few seconds
  apart it is the single best test for a wedged client**, because a wedged
  engine leaves it fixed while everything else keeps running. That reading — 42
  presents against 74 million polls — is what finally characterised the
  2026-08-21 freeze, in seconds, after a day of guessing. It counts
  `vkQueuePresentKHR` and nothing else: on OpenGL ES it stays at 0 however healthy
  the client is, and in VR the count to read is `xr_frames`.
- **`cordial_fps`** measures a frame rate. It drives pointer motion for the whole
  measurement and reports the input rate beside the result, because without input
  the engine throttles itself to one present a second.
- **`cordial_click` / `cordial_move` / `cordial_key` / `cordial_text` /
  `cordial_scroll`** drive Cordial's own input entry points. Never synthesise
  input at the compositor; see the caution near the end of this file.
- **`cordial_loopers`** reports every `ALooper` in the process: the thread that
  owns it, how many descriptors it has registered, its poll and event counts,
  and how long since a poll last found anything. **This is what separates a
  client that is stuck from one that is merely idle** -- a backtrace shows
  `epoll_wait` either way, and `fds=0` means nothing but a wake can ever make
  that poll return. It is also how the engine's busy-poll was quantified: 9.7
  million polls a second at 99.7% of a core with the idle backoff off, 3,261 a
  second at 1.2% with it on, same frame rate.
- **`cordial_log_filter`** changes what the running client logs, in `CORDIAL_LOG`
  syntax, so an intermittent bug does not have to survive a restart to be
  traced.
- **`cordial_textbox`** is the only readback of typed text there is. The editor
  on a focused Roblox TextBox is a GTK widget, and `cordial_screenshot` reads
  the engine's swapchain, which cannot see one -- so before this verb existed,
  every check of typing asserted that the *path* worked and left "did the right
  characters end up in the box" to a human squinting at a screenshot. It reports
  the editor's real rectangle and which source placed it, plus the character
  count; the text itself is withheld unless
  `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS` is set on the client, because a focused
  field is as often a password box as a search bar.
- **`cordial_backtrace`** attaches lldb and quotes the process CPU beside the
  stacks, because a spinning pump and a blocked one produce identical
  backtraces. **`cordial_debugger`** runs arbitrary debugger commands.

**Write a bespoke harness only when the MCP genuinely cannot answer the
question, and say why in the commit.** Every ad-hoc script written here in one
day scored something that turned out to be constant across all runs —
`mainWorkCallback`, which fires exactly twice in healthy runs too;
`onFlagsLoaded`'s byte count, which never varies; present counts taken without
input, which the idle throttle pins to 1.0/s. The MCP's tools are the ones whose
readings have been checked against a control.

It works in coordinates and pixels. There is no element tree, because Roblox
publishes no accessibility tree at all — measured four ways, see
`native/accessibility.cpp` — and getting one would mean engine introspection,
which ADR-001 and ADR-003 rule out permanently.
[ADR-019](../adr/ADR-019-development-control-surface.md) records the whole
design.

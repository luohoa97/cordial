# Driving and inspecting the client

Why `tools/cordial-mcp.py` comes before anything you would write yourself. The
commands and the tool list are in
[AGENTS.md](../../AGENTS.md#reach-for-the-mcp-first), the design in
[ADR-019](../adr/ADR-019-development-control-surface.md).

`just dev` and `just client` turn the control surface on by default. A
`cordial-run` started by hand needs `CORDIAL_DEV_CONTROL=1`.

## Why not your own script

Every ad-hoc script written in one day scored something that turned out to be
constant across all runs: `mainWorkCallback`, which fires twice in healthy runs
too; `onFlagsLoaded`'s byte count; present counts taken without input. The MCP's
readings have been checked against a control. Write a harness only when the MCP
cannot answer the question, and say why in the commit.

## What the readings are worth

- `cordial_screenshot` reads the engine's own swapchain. It was the only way found
  to photograph a Wayland window on the development host: five other routes were
  refused by the compositor or the kernel.
- `cordial_info`'s present count, read twice, characterised the 2026-08-21 freeze
  in seconds: 42 presents against 74 million polls. It counts Vulkan presents and
  OpenGL ES buffer swaps; in VR read `xr_frames`.
- `cordial_loopers` reports each `ALooper`'s owner, descriptors, poll and event
  counts and the time since a poll last found anything. `fds=0` means only a wake
  can end that poll. What the idle backoff saves was measured with it
  ([startup and idle cost](../analysis/startup-and-idle-cost.md)).
- `cordial_textbox` exists because every earlier check of typing showed that the
  path worked and left the contents of the box to a person squinting at a
  screenshot. It withholds the text unless the client has
  `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS`, because a focused field is as often a
  password box.
- `cordial_click`, `cordial_move`, `cordial_key`, `cordial_text`, `cordial_paste`,
  `cordial_settext` and `cordial_scroll` use Cordial's own input entry points.
  Nothing is injected at the compositor.

It works in coordinates and pixels. Roblox publishes no accessibility tree (see
`native/accessibility.cpp`), and building an element tree would mean engine
introspection, which [ADR-001](../adr/ADR-001-in-process-hooking.md) and
[ADR-003](../adr/ADR-003-plugin-isolation.md) rule out.

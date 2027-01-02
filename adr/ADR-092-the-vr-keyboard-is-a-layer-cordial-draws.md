---
title: "ADR-092: The VR keyboard is a layer Cordial draws"
---
**Status:** proposed, 2026-12-25. Run against Monado's remote-controlled headset and
controllers with a stand-in for the engine. Not tried on a headset or in Roblox.
**Related:** [#498](https://github.com/luohoa97/cordial/issues/498), [ADR-001](/adr/ADR-001-in-process-hooking), [ADR-009](/adr/ADR-009-capture-yes-overlay-injection-no), [ADR-053](/adr/ADR-053-vr-is-a-mode-of-the-android-runtime)
**User page:** [Playing in VR](/vr#typing)

## Decision

In VR, a focused text box opens a keyboard that Cordial draws: a quad layer
appended to a copy of the engine's `xrEndFrame` list, typed on with the
controllers' triggers. The text goes in the way the desktop editor's does.

To get the controllers, Cordial adds its own action set to host copies of the
engine's `xrSuggestInteractionProfileBindings`, `xrAttachSessionActionSets` and,
while the keyboard is up, `xrSyncActions`. While a pull belongs to the keyboard,
the engine's trigger actions read as released, written into the state struct
`xrGetActionState*` has just filled for it.

`CORDIAL_NO_XR_KEYBOARD=1` turns it off.

## Why

The engine reports a focused box in VR the way it does on a phone, and expects the
system's keyboard. SteamVR's OpenXR offers no keyboard extension Cordial can use,
and `XR_META_virtual_keyboard` is not offered there; OpenVR's keyboard is
SteamVR's alone. A layer of Cordial's own works on any runtime.

This is not the overlay ADR-009 refuses. Nothing is loaded into the engine and no
engine memory is patched: every change is to arguments at the import boundary, or
to a command's own output. It is Cordial's surface, as the desktop's text editor
is.

## What was chosen against

- **A second `xrAttachSessionActionSets` or suggestion.** A session may attach
  once, and a second suggestion for a profile replaces the first, so both are
  merged into the engine's own calls.
- **Reading the engine's own pose and trigger actions.** Cordial would have to
  guess which of the engine's actions is which hand's aim, and would read poses
  only when the engine synced them.
- **Submitting the box's text as key events.** A focused box is never given
  character keys ([ADR-028](/adr/ADR-028-x11-input-comes-from-xinput2)).

## Consequences

- A runtime may refuse a merged call. The engine's own call is then made instead,
  and the keyboard stays off until the next session. A profile refused with Cordial's
  bindings keeps the engine's alone.
- A trigger pull belongs to the keyboard or the game from start to finish, decided
  while the trigger is at rest. So a pull that begins off the panel and is dragged
  onto it types nothing, and the pull that chose the box types nothing either.
- Cordial's action set takes the priority of the engine's highest, so neither
  takes the inputs from the other.
- The keyboard stays 300 ms after focus is lost, since the engine reports focus,
  lost and focus again within 150 ms.
- Cordial's swapchain and staging buffer are destroyed whenever the engine destroys
  a swapchain, and made again if needed. On leaving a session the engine destroys its
  swapchain, its Vulkan device and the instance, but not the session, so there is no
  later call before the device goes.
- US QWERTY only.

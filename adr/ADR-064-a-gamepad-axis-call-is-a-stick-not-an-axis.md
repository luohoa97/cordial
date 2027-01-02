---
title: "ADR-064: A gamepad axis call is a stick, not an axis"
---
**Status:** accepted
**Date:** 2026-10-16
**Related:** [ADR-001](/adr/ADR-001-in-process-hooking), [ADR-019](/adr/ADR-019-development-control-surface)
**Issue:** #113

## Context

#113 reported that on an AYN Odin 3 the left stick would not move up and down and the sticks were "not working properly". The pad's own layout had already been worked out (X, Y, Z, RX, RY, RZ, no hat, a four-button D-pad), so the axes were reaching the engine under the right Android codes. They were reaching it in the wrong shape.

`nativeGamepadAxisEvent` is `(int id, int axis, float x, float y, float z)V` in the dex (`tools/dex_method.py` on `NativeInputInterface`). Cordial sent one call per Linux axis as `(value, 0, 0)`. mocktail resolves the symbol and never calls it (`include/runtime/roblox_capability_resolver.h:81`, `src/runtime/roblox_capability_resolver.cc:101`), and `docs/traces/waydroid-roblox-startup.log.gz` has no gamepad line, so there was no reference for what x, y and z mean.

## What the engine does with the call

Read from the exported function in `libroblox.so` (a 349-byte JNI entry and the 24-entry switch it calls) and then tested by running it, because AGENTS.md's one rule is that conclusions from the binary alone have been wrong nine times running. The reading is only the hypothesis. The table, by Android axis: `AXIS_X` (0) and `AXIS_Y` (1) go to one input, `AXIS_Z` (11) and `AXIS_RZ` (14) to another, `AXIS_LTRIGGER` (17) and `AXIS_RTRIGGER` (18) to two more, `AXIS_RX` (12) and `AXIS_RY` (13) to nothing. The three floats then travel on as a vector. `AXIS_HAT_X` (15) and `AXIS_HAT_Y` (16) are not in the table; the function handles them itself and tests the third float's sign.

So a stick is one input with a position, and either of its axis codes names it. Sending the horizontal and the vertical as separate calls with the value in x means the vertical overwrites the horizontal with its own number.

## Measured

The signed-out landing screen draws a selection ring when a pad is used, which is a readout. Client: 0.32.0 plus the development verbs `padconnect`, `padaxis` and `padbutton` (raw calls with exactly the arguments given), in a nested headless sway, a fresh profile, one synthetic pad announced with the standard layout. Frames are read with the control surface's `screenshot`, out of the engine's own swapchain; the four selectable items are Create Account, Sign In, Terms and Privacy.

- Control: the D-pad button (`nativeGamepadButtonEvent`, key 20) moves the ring, so the pad is seen and the readout works.
- Stick down, `(axis=1, 0, -1, 0)` and `(axis=0, 0, -1, 0)`: the ring moves down. A held call repeats (two steps in 0.6 s); a 0.15 s pulse is one step.
- Stick up, `(0, 1, 0)`: moves up. Stick right, `(1, 0, 0)`: moves right.
- **The old shape, reproduced:** the call Cordial made for "stick down" (`axis=1`, value in x) from Terms moved the ring right to Privacy; the call for "stick up" from Privacy moved it left to Terms. Up and down arrived as left and right.
- Hat, z carries the direction: `(0,0,1)` on `AXIS_HAT_X` is right and `(0,0,-1)` left; `(0,0,-1)` on `AXIS_HAT_Y` is down. Up with x and y both zero did nothing; `(0, 1e-6, 1)`, `(0, ±1, 1)` and `(1, 0, 1)` all moved up. Why is not understood. Carrying the hat's own x and y beside the z satisfies it: `(0, 1, -1)` down, `(0, -1, 1)` up, `(-1, 0, -1)` left, `(1, 0, 1)` right were each seen to move the ring that way.
- Right stick (`AXIS_Z` and `AXIS_RZ` with y = -1), `AXIS_RX`, and both triggers (z = 1 and x = 1): the ring did not move. That screen does not read them, so none of the right stick or trigger shapes below is measured.

Then the same, through the fix and the real fold (`padjs`, joydev-shaped events on the standard layout, one session, one pad, same starting items as the control):

| Start | Event | Old shape (`padaxis 0 1 1 0 0`, as Cordial sent it) | Fixed |
|---|---|---|---|
| Terms | left stick down | Privacy | stays on Terms (nothing below) |
| Privacy | left stick up | Terms | Sign In |
| Privacy | left stick left | | Terms |
| Create Account | stick down | | Sign In |
| Terms | stick up | | Sign In |
| Create Account / Sign In / Terms / Privacy | hat down / up / right / left | | Sign In / Create Account / Privacy / Terms |

The right stick and trigger events were sent through the same fold and appear in the client's trace as `axis=11` pairs and `axis=17`/`axis=18` with z in `0..1`; nothing on screen answered them.

## Decision

Each joydev axis event is folded into the pad's remembered state and goes out as the engine's call:

- Left stick, one call under `AXIS_X`: `(x, -y, 0)`. The engine's y is positive up; Linux and Android are positive down.
- Right stick, one call under `AXIS_Z`: `(x, -y, 0)`. INFERRED to follow the left.
- Triggers: `(0, 0, t)` with `t` in `0.0..=1.0`, rescaled from joydev's `-1.0` rest. INFERRED: the range is Android's, and z is where the engine's own Vector3 has room.
- Hat: `AXIS_HAT_X` as `(hx, hy, hx)`, `AXIS_HAT_Y` as `(hx, hy, -hy)`.
- `AXIS_RX` and `AXIS_RY` make no call, because the engine drops them.

The per-device layout still decides which Linux axis is which.

## Buttons: the last argument is a value, not an action

Added 2026-12-18, from the measurements in #124.

`nativeGamepadButtonEvent` is `(int id, int keyCode, int)V`. Cordial sent Android's `KeyEvent` action in the last slot, 0 for down and 1 for up. The engine reads it as the button's value, 1 while held and 0 once released, so every button registered on its release and stayed held until its next press. That is the second half of #113, where the face buttons "start pressing on their own".

Measured on engine 2.741.0.1061 with Roblox's in-game menu: a lone 0 did nothing and a lone 1 toggled the menu, twice each, for B and for Start. With the conversion in place the menu opens on the press, and an 8BitDo in a game gave 24 balanced events. One engine build, one pad.

`deliver_gamepad_button` does the conversion, so its callers still pass Android's action. `padbutton` goes through it too and is no longer the raw call described under Measured.

Cordial also keeps a record of which buttons it has told the engine are down. It releases them before it drops a pad, and corrects them when joydev overflows its 64-record queue and sends the pad's state again. **INFERRED:** that the engine would otherwise keep a button down across a disconnect. The overflow is covered by a unit test with the kernel's records written by hand, not by a real overflow.

## Which pad it is: the vendor decides

Added 2026-12-20, from #276.

**`gamepadType` 1 is PlayStation.** Reported by the user in #162 with a DualShock 4 over Bluetooth: Cordial's default of 0 drew Xbox glyphs and 1 drew PlayStation ones. One pad, one person, not repeated here.

**The other values are the Android app's** (#770), read from the APK's bytecode: 3 for a pad whose name contains XBOX, 2 for DUALSENSE or PS5, 1 for DUALSHOCK, PS4 or PLAYSTATION, 0 otherwise. Linux names differ (`X-Box`, and a Bluetooth Sony pad is only "Wireless Controller"), so Cordial applies the numbers to the family it already recognises and tells the DualSense by product id `054c:0ce6` or `054c:0df2`. **INFERRED:** that 2 and 3 draw the right glyphs; neither has been seen on a pad.

**The vendor id is asked before the name.** That pad's name over Bluetooth is only "Wireless Controller", which matches nothing.

**Vendors `054c` and `057e` have X and Y exchanged.** `BTN_NORTH` and `BTN_X` are one number, as are `BTN_WEST` and `BTN_Y`. `hid-playstation`, `hid-sony` and `hid-nintendo` report by position, so the left button is `BTN_WEST`. `xpad` and `hid-steam` report by letter, so the left button is `BTN_X`, the other number. Cordial read every pad as `xpad`. Android makes the same exception: its `Generic.kl` maps `0x133` to `BUTTON_X`, and its layouts for `054c:05c4`, `054c:09cc`, `054c:0ce6` and `057e:2009` map it to `BUTTON_Y`.

An unlisted pad keeps the letter order, which is Android's fallback too.

## Consequences

- A pad's sticks work in the shape the menu measured. Whether a right-stick camera turns and a trigger accelerates is unmeasured and needs a game with a pad attached.
- `padjs` joins `padconnect`, `padaxis` and `padbutton` on the control surface so the next shape question can be asked of a running client without a pad, and without a virtual `uinput` device that every other program on the host would see.
- Android's real Java is unreadable here, so what it sends is not known. This is what the engine accepted, not a transcription of what Android does.

## Notes moved from android/gamepad.rs

**Why `gamepadType` could not be read from anything here.** The six gamepad
natives are in the dex and exported by `libroblox.so`, but this build ships no
type-less connect entry point. The waydroid logcat was taken with no pad, the
dex declares no class with `Gamepad` in its name, mocktail resolves all six
symbols and never calls them, and the only signal in the binary is three glyph
folders (`DefaultController`, `PlayStationController`, `XboxController`) beside
a reflected `RBX::GamepadType`, which says how many values there may be and not
which is which. Sober #1018, #584 and #1810 are the wrong-type symptom: the
glyphs are wrong and the buttons work, and it shows inside an experience.

**The sweep that would settle the other values, and why it has not yet.** The
glyph set is a readout of `gamepadType`: announce a pad with type N and
photograph a screen that draws button glyphs (`CORDIAL_GAMEPAD_TYPE=N`,
`CORDIAL_GAMEPAD_PROBE=1` with no hardware). N = 0, 1, 2 and 99 on 2026-08-30
gave identical pre-login `Landing` and `Sign In` screens with no glyph. The
project owner reported that Roblox switches glyph set only when an input is
used, not when a device is announced, so the probe also needs to send a press,
and the reading needs a joined experience.

**Why joydev and not gilrs.** gilrs brings `libudev-sys`, an unconditional
`pkg_config` lookup and a `libudev.so.1` link, which touches the flatpak, deb,
rpm and AppImage manifests and CI. `libmanette`, which
`docs/analysis/mocktail-backlog.md` recommends, has no Rust binding
(`cargo search libmanette` returned nothing).

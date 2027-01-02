# NEXT.md archive: Text entry and the editor

Moved verbatim from `docs/NEXT.md` (only relative links changed). A record of what was
measured and ruled out at the time, not a statement of what is true now.
Section numbers such as §0 or §1d may point at another of these files;
[NEXT.md](../NEXT.md#the-record) says which.

## #86: a multi-line box's text took the theme's colour, and typed text now has a photograph, 2026-10-15

`tools/text-input-e2e.py --visibility MODES` types twelve characters into a
synthetic box (`fakefocus`) and photographs the *compositor's* output with
`grim`, because `cordial_textbox` reports what the field holds and
`cordial_screenshot` cannot see a GTK widget. It asserts the typed text changed
pixels where the editor is and that the ink is the box's own #d5d5dd. Nested
sway 1.11, signed out, 1280x800, Cordial 0.29.0, windowed, fullscreen, tiled
after fullscreen and floating, every case single-line and multi-line.

**Found: the multi-line editor ignored the engine's text colour.** A
`GtkTextView` draws in its own node's colour and the rule named only its `text`
child. Under the light theme (`ADW_DEBUG_COLOR_SCHEME=prefer-light`) the text
was near-black on a dark game, in a box holding every character: the symptom
in #86. Before: 0 of the 4 multi-line cases drew any #d5d5dd, single-line 4 of
4. After the one-line selector fix every assertion passed: 48 of 48 in the
default, light and dark themes, with the title bar hidden and at output scale
1.5; output scale 2 and `GSK_RENDERER` ngl, cairo and vulkan passed an earlier
form of the harness, before it also checked the editor was placed from engine
geometry. **Not shown**: that the in-game chat box reports
`multiline=1`; no real chat spec has been captured here, and a single-line box
was never affected.

**Controls that fail, as they should.** `CORDIAL_VISIBILITY_ANCHOR=off` fails
all 8 fullscreen and tiled-after-fullscreen assertions (ADR-056, the Sober
#1026 shape). No Vulkan with `GSK_RENDERER=ngl` (GTK's GL renderer beside the
engine's GLES, ADR-047) fails every case; with no Vulkan and nothing set, GTK is
put on cairo and the text shows. The 0.29.0 binary, run again after the fix
for comparison, fails its 4 multi-line colour assertions and nothing else.

**Was open, and is closed on 2026-10-16: the X11 backend had no editor at all.**
See the next section. The paragraph that stood here said it was read from the
code and not run; it is now run.

## #86 on X11: the editor exists, and typed text is photographed there too, 2026-10-16

[ADR-062](../adr/ADR-062-the-x11-editor-is-an-override-redirect-window.md) is the
design: the engine's X window is left alone, and the editor is a small GTK window
made override-redirect, laid over the focused box and given X keyboard focus.
`tools/text-input-e2e.py --x11` runs 66 assertions against it on a private X
server, typing with XTest on that server only and photographing it with
ImageMagick (or grim, for Xwayland), signed out, 1280x800, GLES
(`CORDIAL_NO_VULKAN=1`; the Vulkan client has crashed on Xvfb's software GL and
was not used). Each run starts with the real sign-in fields (clicked, typed with
dummy strings, never submitted) and then a synthetic box (`fakefocus`).

| Window manager | Compositing | Result |
|---|---|---|
| openbox | no (editor opaque) | 66 of 66 |
| xfwm4 `--compositor=off` | no | 66 of 66 |
| xfwm4 `--compositor=on` | yes (editor transparent) | 66 of 66 |
| icewm | no | 66 of 66 |
| sway's own Xwayland | yes | 66 of 66 |

Control, same session shape, `CORDIAL_X11_EDITOR=off`: 7 of 22 assertions fail
and they are exactly the ones about the editor -- the typed characters are not
visible (0 changed pixels where openbox's run changed 812), select-all and
non-ASCII text are not handled, and a multi-line Return is not a newline. The
readback (`cordial_textbox` says the field holds twelve characters) passes in
both arms, which is the point: it is what "sent but not drawn" looked like.

**What this found that the code did not say.**

- `xwininfo -tree` lists children *topmost first*, so the first version of the
  assertion that the editor is above the game read the stack upside down and
  failed against a correct one.
- ImageMagick's `import` writes 16-bit PPM; parsed as 8 it is a photograph of
  diagonal stripes, in which no text was ever visible.
- A transparent GTK window on an X server with no compositor is drawn **black**,
  so the editor is opaque there and its colour is read from the pixels it is
  about to cover (`x11_editor::opaque_background`). That is `INFERRED` as a
  match for the box: it was a dark sampled field over a dark landing page in
  every run here, and a light box was only ever tested by the unit tests.
- Under Xwayland the first XTest key after a window is first mapped is lost, in
  `xev` as well, so it is the instrument; the harness sends one `Shift_L` first.
  Real keyboard events were not measured there (a headless sway has none).
- `xdotool type` of a character the keymap lacks remaps a spare keycode for one
  key press, and GTK sometimes sees the key first: the same string lost its `é`
  in one run and its `ü` in another. The harness now binds `é ü ï` to keycodes
  250 to 252 up front and sends them as keysyms. Keycodes 200 to 202 carry a
  modifier in the default keymap, and `ï` there arrived as Ctrl+ï and was
  dropped, correctly.
- After a resize or a fullscreen change the editor sits in the fallback bar
  until the engine reports the box again. That is `text_geometry`'s stale-
  rectangle rule, which is Wayland's rule and was copied, not invented; a real
  sign-in field in fullscreen showed it.

**Not established.** KWin, Mutter's X11 mode, a tiling window manager, gamescope
(which opens X11 clients, ADR-058), a composing input method, a light-coloured
box (only the dark sign-in fields were run), Vulkan, a box near a screen edge on
a desktop that clamps unmanaged windows, and a real in-experience chat box (no
signed-in run was made). `GDK_SCALE=2` was run on openbox: 39 of 39 on the
sign-in, single-line and multi-line cases, with the editor one pixel up and left
of the box, because GDK keeps a window on its own logical grid.

**Two editors until `HostWindow` adopts `editor::EditorCore`** and
`wayland.rs` adopts `text_geometry::Resolver`. Both are deletions from files
other work was editing; neither is done.

## Open: programmatic `CaptureFocus` is not a Cordial-side click gate; the specimen game does not use `TextBox`, 2026-09-28

A report that `TextBox:CaptureFocus()` does nothing on Cordial — a game that
focuses its own box gets no editor, so typing is silent, while clicking the
same box works — was investigated for a click-dependent condition in
`android_classes.cpp`, `android/input.rs`, `android/wayland.rs` and
`cordial_shell::host_window`. **None was found.** `cordial_textbox_focused`
(the function both `showKeyboard`'s hook and devctl's `fakefocus` call) sets
`g_textbox_handle`/`g_textbox_generation` unconditionally; `sync_text_overlay`,
`sync_ime_focus` and `resolve_textbox_geometry` all key off
`textbox_generation()`/`focused_textbox()`, with no read of pointer state
anywhere in the chain. `fakefocus` proves this directly: it calls
`cordial_textbox_test_focus` → `cordial_textbox_focused`, the exact entry
point `showKeyboard` uses, with no click involved, and on a live signed-in
CordialTest run (2026-09-28) it drew a correctly-placed, typeable editor
(`devctl textbox` reported `placed=engine`, `settext` landed and read back).
mocktail's `RobloxTextEditor::BeginFocusSession` takes whatever
`gameActivity_showKeyboard` hands it the same way, with no gate.

Type Race (placeId 7232779505), picked as an obvious CaptureFocus specimen,
turned out not to be one: across a full ready-up-to-round-end cycle, `devctl
textbox` never reported a focus and no `textbox focused` line appeared in the
`CORDIAL_TRACE_TEXT=1` log, yet `pass_key_event` traces show injected evdev
keys reaching the engine and, after some latency, the on-screen character
counter did advance. That is the shape of `UserInputService.InputBegan`
reading keys directly, not a focused `TextBox` — this game answers a
different question than the one asked. Sober #723, "glViewTextBoxFocused()
does not focus if forced" (Word Bomb, Spelling Bee), is the on-point upstream
report for a game that *does* use a forced-focus TextBox: engine-side
connect/disconnect race, closed `COMPLETED` but with no confirmation the fix
reached this APK's build. If it reproduces here, ADR-001/ADR-003 rule out a
Cordial-side correction (the race is the engine's own), and the finding would
be "faithfully reproduced," not a platform bug.

**Not fixed, because no cause was found to fix.** Whoever picks this up next
should find a game confirmed to call `CaptureFocus()` on a real `TextBox`
(not `InputBegan`) and watch `showKeyboard`/`hideKeyboard` under
`CORDIAL_TRACE_TEXT=1` — a `showKeyboard` that never arrives points at a
platform gap here; a `showKeyboard` immediately followed by `hideKeyboard`
for the same handle matches Sober #723 and is upstream.

**Also found, not fixed (out of scope this session, `devctl.rs` was another
agent's file):** `devctl.rs`'s `fakefocus` verb mis-parses its optional
trailing text. The handler calls `line.splitn(6, char::is_whitespace).nth(5)`
to find the text after `fakefocus <multiline> <x> <y> <w> <h>`, but that is
six tokens (including the verb itself), so `splitn(6)` only skips five and
the `h` value leaks into the start of the text
(`fakefocus 1 200 200 600 200 Line one...` reads back as text `"200 Line
one..."`, confirmed live). Geometry and `multiline` parse correctly; only the
convenience trailing-text argument is affected. Should be
`splitn(7, ...).nth(6)`.

## Open: "the text box isnt centred" does not reproduce anywhere this session could reach, 2026-08-30

A user reported the editor "isnt perfectly centered" when a TextBox opens.
`7ab484f`, two days old at the time of the report, changed the drawn font size
and was the obvious first suspect: a glyph scaled about the wrong origin, or a
box height still sized for the pre-fix text, would read exactly like this.

**It does not.** Measured against a running client (`--profile agent-centring`,
fresh and signed out, under sway with `tools/build-wl-holders.sh` devices held
open, `CORDIAL_DEV_CONTROL=1 CORDIAL_TRACE_TEXT=1`), across every TextBox
reachable without signing in -- the Sign In username and password fields, the
Account Recovery username/email and phone fields, and the Get One-Time Code
email field, five distinct specs across two font sizes (16 and 17) and both a
plain and a masked field:

- **Rectangle.** `cordial_textbox`'s `x y w h` matched the engine's own
  `text editor placed from engine ...` trace line exactly, to the float, on
  every one of eight samples. `x=470 y=295.00003 w=340 h=22` on the username
  field, `x=470 y=361.00003 w=304 h=22` on the password field, `x=29 y=87.5
  w=1222 h=38` and `x=29 y=151.5 w=1222 h=38` on the two Account Recovery
  boxes. `host_window.rs::set_text_overlay` rounds these straight into
  `text_layer.move_`/`set_size_request` with nothing computed in between, so
  this is what the code guarantees rather than a surprise -- but it had not
  been measured against the engine's own numbers before, and it is the first
  candidate this bug's phrasing suggests ("the box isn't where it should be").
  It is not: horizontal, vertical and size are all exact.
- **Text position within the rectangle**, measured the only way that can see
  it -- a `grim` screenshot of the composited window (never `cordial_screenshot`,
  which reads the engine's own swapchain and cannot see the GTK layer at all),
  cropped to the box and read pixel-by-pixel for ink rows and columns. On the
  username field the engine's own unfocused rendering of "testuser" centres at
  content-y=306.5 (logical box centre 306); the GTK editor's caret, focused, on
  the identical string in the identical box, centres at window-y=352.5, which
  is 306.5 plus this build's own ~46px header height to the pixel. Horizontally
  the first glyph of the engine's unfocused placeholder ("U" of
  "Username/Email/Phone") starts at the same x the GTK editor starts "testuser"
  at, again to the pixel. The masked password field's caret centred about 1.5px
  low of the box's logical centre and its caret was visibly shorter than the
  plain field's for the identical font and size -- both true, both under 2px,
  neither read as "not centred" against a screenshot.
- **`i6`/`i7`, the INFERRED xAlignment/yAlignment slots, never varied.** Every
  one of the eight samples reported `i6=0 i7=1`, the same "Left"/"Centre" pair
  `native/android_classes.cpp`'s own comment already named from the two
  Login-screen boxes. Nothing in `host_window.rs` reads either slot -- there is
  no `set_alignment`, `xalign` or `set_justify` call anywhere in the file -- so
  a box with a genuinely different alignment would draw left-aligned regardless
  of what it asked for. That is a real gap and it is exactly the shape of bug
  the report describes, but nothing reachable without joining an experience
  exercises it, so it was written down here rather than guessed at and fixed
  in the moment: `editor_font.rs`'s own note that slot 6 fits
  `Enum.Font.Legacy=0` exactly as well as `xAlignment=Left=0` meant wiring it
  up here would have been compiling in a guess, the mistake this file already
  warns against for the font slot. See the fix below for how that ambiguity
  was resolved without a live capture.

**Not reached, and why.** The most likely place for a non-default alignment is
the chat box (`/`) or a restyled TextBox inside an experience, neither of which
exists at the signed-out Landing page. Reaching either needs a signed-in
profile. `CordialTest` -- the profile AGENTS.md designates for exactly this --
was held by a live client the entire session (`pidof cordial-run` returned it
throughout, `ps` showed it launched from `cordial-shell`, i.e. a human's own
session rather than a leftover agent specimen), and no other profile on this
machine is this agent's to sign into. So the investigation stopped there:
refuted on every surface reached, unconfirmed on the one surface most likely to
show it.

**One more measured detail, worth keeping rather than losing:** the masked
password field's caret centred about 1.5px low of the box's logical centre,
and its caret was visibly shorter than the plain username field's for the
identical font, size and box height -- both true, both under 2px, and both
almost certainly GTK's own invisible-char glyph having different line metrics
in Builder Sans than a Latin letter does, rather than anything Cordial computes.
Not the reported bug, not investigated further.

## Fixed (X axis), UNVERIFIED end to end (Y axis), 2026-08-30

The slot ambiguity above is resolved. `~/Projects/mocktail`, consulted per
AGENTS.md's instruction to check it before inferring a platform contract,
implements the same `NativeTextBoxInfo.<init>` hook
(`src/jnivm/jnivm.cc:4016-4024`, Apache-2.0) and its varargs reader declares
the six int constructor arguments in order: `xAlignment, yAlignment,
textColor, font, textInputType, returnKeyType`. That is a fact about Roblox's
platform API -- the constructor's own declared parameter order -- taken and
credited rather than copied, per the line AGENTS.md draws between the idea and
the transcription; the *values* this project's own boxes hold were never
mocktail's. Applied to this struct's slots it settles all of `i6`=`xAlignment`,
`i7`=`yAlignment`, `i9`=`font` (confirming `font_slot`'s existing default
rather than merely excusing it), `i10`=`textInputType`, `i11`=`returnKeyType`.
`i6`/`i7` are renamed to `x_alignment`/`y_alignment` in `RawTextBoxInfo` and
`CordialTextBoxInfo`; `i9`/`i10`/`i11` are left numbered to keep this change to
the slots the fix needed. The other slots are covered under "The
`NativeTextBoxInfo` constructor's slots" at the end of this file.

**Horizontal is a real GTK property and is applied outright.**
`gtk::Text` implements `Editable`, which has `set_alignment(xalign: f32)` --
`0.0`/`0.5`/`1.0` for Left/Center/Right, applied on every `set_text_overlay`
call alongside the family and input-purpose that already get reapplied per
box. `host_window.rs::gtk_xalign` maps the three ordinals; the default
(`Left`, the only value ever measured) is unit-tested to stay `0.0` and an
unrecognised ordinal falls back to it rather than to something arbitrary.

**Vertical has no equivalent GTK property**, because `gtk::Text` is a
single-line widget and Pango centres whatever it is given within the height it
is allocated -- which is exactly why `Center`, the only `yAlignment` this
project has ever measured, needed no code at all and still gets none:
`vertical_placement`'s `Center` arm returns `y`/`h` unchanged, so the
2026-08-30 measurement above (caret centre within 0.5px of the box's own
centre) is the regression test for that arm, not just a note. `Top`/`Bottom`
are approximated by measuring the widget's own natural line height
(`gtk::Widget::measure`, taken after the font attributes are set, not a
guessed line-height multiple of the font size) and anchoring that at the box's
own edge instead of letting the widget fill the box and self-centre.

**UNVERIFIED, and said so in the code.** No box this project has ever focused
uses anything but `yAlignment=Center`, so the `Top`/`Bottom` branches have
unit tests for their arithmetic (`host_window.rs::tests::
vertical_placement_centre_is_untouched_top_and_bottom_anchor` and
`..._clamps_a_natural_height_taller_than_the_box`) and no live measurement at
all. The next session that can reach a joined experience or a restyled TextBox
should focus one with a non-default alignment, read `xAlign`/`yAlign` off
`cordial_textbox`, and take a `grim` composited screenshot the same way this
entry did, before trusting the vertical half of this fix.

**Measured:** `cargo build --release` and `cargo test --workspace` both clean
on this change, including three new tests and the renamed fields in
`editor_font.rs`'s and `cordial-native`'s existing slot tests, which still
pass under the new names -- 156/156 in `cordial-runtime`, 332/332 in
`cordial-shell`, 0 failures workspace-wide, run twice (once at `-j4`, once at
`-j2` after a memory advisory) with the same result both times.

## The X-axis ordinals above were themselves backwards, corrected 2026-09-26

The entry above resolved *which slot* carries `xAlignment` and applied it, but
what it applied was `Left=0, Center=1, Right=2` -- alphabetical order, not
Roblox's. Nothing here had ever caught it because every box this project has
ever focused reports `0` (`Left`), which is the one ordinal the reindex below
never moved.

A maintainer report -- game-defined text boxes rendering "on the wrong side,
from the right when it's supposed to be from the left" -- prompted checking
the ordinals against Roblox's own published enum reference rather than
against this project's own prior comment, which is what should have happened
in the first place. Two independent current sources agree and give the same
numbers: `create.roblox.com/docs/reference/engine/enums/TextXAlignment` and
`robloxapi.github.io/ref/enum/TextXAlignment.html` both give
`Left=0, Right=1, Center=2`. `TextYAlignment` (`Top=0, Center=1, Bottom=2`) is
unaffected -- the same two sources confirm it matches what was already coded.
Nothing in mocktail's constructor speaks to this either way: it settles which
*slot* is which by declared argument order, not what each ordinal *means*,
and that half of the reasoning above still stands.

Fixed in `host_window.rs::gtk_xalign` (the single-line `gtk::Text` editor) and
in a new `gtk_xalign`-shaped `gtk_justification` extracted from what had been
an inline match on the same wrong ordinals in `set_multiline_overlay` (the
multi-line `gtk::TextView` editor added since the entry above was written --
it inherited the mistake rather than introducing a new one). Both are unit
tested against the corrected ordinals; the old test for `gtk_xalign` asserted
the wrong numbers just as confidently as the new one asserts the right ones,
which is the reminder that a test proving a match arm matches itself is not
evidence about which ordinal the arm should name -- only Roblox's own
documentation is.

**Still not measured against a live `Right`- or `Center`-styled box.** Five
launch attempts against the signed-in `CordialTest` profile in a nested,
headless sway (the setup `tools/text-input-e2e.py` and the multiline entry
above both use successfully) all hit the pre-existing signed-in startup
freeze instead of reaching a joinable state: `presents` stuck at 0 or 1 while
`accepted` kept climbing, and a `gdb` backtrace on the fourth attempt showed
the main thread spinning in `looper::pump` -> `epoll_wait` at over 100% CPU --
the "pump still running, nothing presented" signature this file's own tooling
section already names as a real hang rather than the idle throttle, not
anything this change introduced. That bug already gates 1.0 on its own and is
not re-investigated here. So: the chat box and any game-defined box remain
the two surfaces most likely to exercise `Right`/`Center`, and remain
unreached. The next session with a working signed-in launch should read
`xAlign` off a real chat box or a restyled experience `TextBox` and confirm it
against a `grim` composited screenshot, the same way the entry above did for
the rectangle.

## Text entry: where the editor goes, 2026-08-25

**Solved and verified.** A focused Roblox TextBox gets an editor drawn on the
box itself, with the box's own font size and colour, and a caret in the right
place. Four boxes checked by composited screenshot on 2026-08-25: the home
search bar, the search modal it opens, and the sign-in username and password
fields. The password field masks, and nothing typed appears in the log.

Three sources of geometry, in this order, in `sync_text_overlay`:

1. **`showKeyboard`'s NativeTextBoxInfo.** Exact and free. Answers for the home
   search bar and both sign-in fields.
2. **`nativeGetTextBoxInfo`, polled at 10 Hz** while the first is unusable.
   Answers for the search modal, which is focused with `x=0 y=0 w=0 h=0`
   because the engine builds the spec before the modal has laid out, then keeps
   a correct one internally and never re-offers it. The getter returns
   `x=332 y=10 w=592 h=36` about a second later -- twice out of two probe runs
   with identical numbers, then twice more out of two full check runs.
   **A zero height is the trap:** on the pump tick right after focus it answers
   `x=596 y=10 w=42 h=0`, a sliver of the header bar caught mid-animation, with
   non-zero x, y and width to make it look like an answer.
3. **A placed bar Cordial positions itself.** Now a safety net nothing lands
   in, and untested as of this date. Kept deliberately; see the comment.

### Two claims this falsified, both of which had been written down

- *"On the sign-in page neither fires."* False since the `<init>` hook was
  corrected to the dex's fifteen-argument signature. The spec was always being
  constructed; Cordial was not capturing it, so `spec_known` was false and the
  page looked as though it volunteered nothing. The sentence outlived the fix.
- *"`nativeGetTextBoxInfo` ... returns null there, measured over three runs"*,
  read as a general claim about the call. It was measured on the sign-in page
  only, before that hook fix, and has not been re-run since -- `showKeyboard`
  now answers first there, so the getter is never reached. History, not a
  current reading.

Both are corrected in `crates/cordial-runtime/src/android/wayland.rs`.

### Building this

Needs the host toolchain, not the container:
`PATH=/home/linuxbrew/.linuxbrew/bin:$PATH cargo build --release`. `target/`'s
CMake cache is configured against that clang, and touching `native/` inside
`distrobox enter cordial` forces a reconfigure that then fails to find its
archiver. `tools/text-entry-check.sh` still launches the client inside the
container, because `cage` is only there.

### The editor is a real GTK field, as of `fd0f0c6`

`gtk::Text` -- the bare editable widget from inside a `GtkEntry` -- placed on
the focused box and owning the text. Cordial's buffer is now a mirror of it,
which is what the `CORDIAL_NO_TEXT_BUFFER` comment in `wayland.rs` has been
asking for since it was written.

Three things were reconciled to get there, and the module doc in `wayland.rs`
predicted all three:

- **Two `wl_keyboard` objects.** Cordial binds its own alongside GDK's, so both
  see every key. `dispatch_key` now returns before touching the buffer while a
  box has focus -- after `pass_key_event`, so text keys are still kept out of
  the game exactly as before.
- **Two `zwp_text_input_v3` objects.** GTK's wins: the widget holds the text,
  the caret rectangle and the surrounding context, which is all an input method
  is given. Cordial's is no longer enabled, and deliberately not destroyed, so
  whether two on one seat is tolerated stays answerable by running.
  It is not ignored: mutter's source (49.0, `meta-wayland-text-input.c`) sends
  preedit, commit and `done` to every object of the focused client, enabled or
  not. So since #771 Cordial drops the text those carry.
  It used to add a leftover composing string to the box from the box's own
  cursor signal. GObject restarts a `notify` that is raised inside its own
  handler, so that never ended: in CI, one typed letter did not return in 60 s.
- **The input region.** The punch that lets clicks reach the engine subtracts
  the canvas, and the editor is inside the canvas, so it was subtracting the
  editor too. Its rectangle is unioned back in.

**What is measured:** real keys through a nested compositor's virtual keyboard
land in the widget and nowhere else -- four `wlrctl` calls produced
`hellohixrivals`, in order, each character once. Use `wlrctl`, not
`cordial_text`: the MCP drives Cordial's own entry points and exercises only
the path that *seeds* the widget, so it will report success whatever GTK does.

Sober, for comparison, does none of this: it has no widget toolkit but does
bind `zwp_text_input_v3` directly, so it has the IME plumbing and nothing to
paint with. That is why its equivalent bug is still open. See
[`analysis/sober-input-stack.md`](sober-input-stack.md), which also
records why a nested-compositor protocol trace must be taken under `sway`
rather than `cage`.

### The editor is now tested end to end, 2026-08-25

`tools/text-input-e2e.py`. **Thirty-one assertions, three consecutive runs, none
failed** -- typing, backspace, Home, End, insertion at the caret, shift-arrow
selection replaced by the next character, select-all overtyped, click-to-position
at both ends of the field, a clipboard round trip, Escape, refocus, and no text
key reaching the game while a box has focus. Run it with `--profile <a signed-in
one>`; it needs no human and it fails loudly rather than warning.

Three instruments in it are new, and each replaces one that could not see a
failure:

- **`sway`, not `cage`.** This is the correction to the paragraph that used to
  stand here. It said the double-insert guard was `INFERRED` because cage's
  headless seat advertises no keyboard, so Cordial never binds its own
  `wl_keyboard` and its key path never runs -- true, and the reason every
  earlier reading was taken with half the code under test switched off.
- **A virtual keyboard held open from before the client starts**
  (`tools/wl-keyboard-holder.c`, built by `tools/build-wl-holders.sh`). Under
  sway the seat then reports `"capabilities": 3` with a real
  `wlr_virtual_keyboard_v1` on it, from before `open()` until after the client
  exits. That paragraph's "the compositor then sends it no keymap and no keys"
  was cage's behaviour and is not sway's. `wlrctl` remains the wrong tool for a
  different reason: it creates its device and exits in the same breath, which
  is a race it sometimes wins.
- **The `textbox` verb on the development control socket**, and
  `cordial_textbox` in the MCP. There was no readback of typed text at all
  before: the editor's change signal prints nothing, the `text ->` trace prints
  a byte count, and `cordial_screenshot` photographs the engine's swapchain,
  which cannot see a GTK widget. It reports the editor's *actual* rectangle and
  which source placed it, not the engine's volunteered spec -- those differ, and
  the difference is the case worth testing.

**So the double-insert guard is measured, not inferred: five keys produce five
characters.** With the seat carrying a keyboard for the whole run, both Cordial's
`wl_keyboard` and GDK's see every key, and exactly one insertion happens.

**And one real defect fell out of the first full run.** Clicking the home search
bar opens a modal; the modal focuses before it has laid out, `showKeyboard`
volunteers `x=0 y=0 w=0 h=0`, and the editor was being dropped into the placed
fallback bar at the bottom of the window for the second before
`nativeGetTextBoxInfo` answers -- then jumping back up to a field ten pixels
from where it started. Two fallback placements in one focus, both visible. It is
part of what "the text field looks wrong" has been describing.
`resolve_textbox_geometry` now holds the editor at the last place the engine
vouched for, for up to 1.5s, before falling through to the bar. Measured after:
`carried` then `engine`, no `fallback`, on every run.

**Resize with the editor up is now tested, and is not broken.** This used to
say it was untested and to note that `editor_rect` is in surface coordinates
while the input region is rebuilt on stacking and placement changes only, never
on configure -- which reads as a bug waiting to happen and was reported as one
by a later audit. Measured on 2026-08-26, step 12c of `tools/text-input-e2e.py`:
with a box focused, the output really resized from 1280x800 to 1160x720, and
afterwards the box still had focus, the editor was still placed from engine
geometry rather than falling back, and typing still reached it.

The likely reason nothing breaks is that `sync_text_overlay` runs off the pump
about twenty times a second and re-reads the engine's geometry every 100ms, so
a configure heals within a tick or two without the region needing to know about
it.

**Two things that case does not establish, so do not read it as more than it
is.** The engine reported the *same* rectangle either side of the resize --
`x=332 y=10 w=564 h=36` before and after -- so this proves the editor survives a
resize and does not prove it follows a box that moves. And it says nothing about
fullscreen at exactly the output size, which is the configuration Sober #1026
fingers: only in fullscreen, only on Wayland, "stops when either is even a pixel
below that".

### A real multi-line editor, 2026-09-25

`TextBox.MultiLine` used to be reported and nothing else -- every box, single-
or multi-line, got the single-line `gtk::Text` above, and a genuinely
multi-line box (Circuit Maker 2's assembler and ROM boxes, a code editor, a
chat entry more than one line tall) had its newlines flattened and its box
handed a widget that could only ever draw one of them. `HostWindow` now also
carries `editor_multiline`, a `gtk::TextView` in a `gtk::ScrolledWindow`, and
`set_text_overlay` picks between the two per-box on `TextOverlay::multiline`,
in `crates/cordial-window/src/host_window.rs`. Font family/weight/style/size go
through one mutable `GtkTextTag` reapplied across the buffer on every change,
because `gtk::TextView` has no per-widget attribute list the way `gtk::Text`
does; horizontal alignment maps onto `set_justification`; the box's own
rectangle is used unshrunk, always -- there is no multi-line equivalent of
`Top`/`Bottom` anchoring a single line.

**The raw-`box_h` bug this section flagged is gone structurally, not
patched.** `vertical_placement` no longer takes a `multiline` flag or has a
branch for it at all -- a multi-line box never reaches it, because it takes
the new widget's own placement function (`multiline_placement`, which is
`(box_y, box_h)` and nothing else) instead. The single-line widget can no
longer be handed a raw, unclamped box height by a box that happens to report
`multiline=1`, because that box no longer goes anywhere near it.

**Newlines, verified end to end, including the specific gap this file used to
flag as untested.** devctl's `paste`/`settext` (`e61ed2b`) route to
`HostWindow::editor_multiline_paste_at_caret`/`editor_multiline_set_text` for
a multi-line box and to `editor_paste_at_caret`/`editor_set_text` for a
single-line one, chosen by `HostWindow::editor_multiline_active`; the two
single-line methods now flatten an embedded `\n` to a space before inserting,
closing "newlines into the single-line widget on Wayland are untested".

**Measured, not just written.** No multi-line Roblox `TextBox` was reachable
in the time available -- Circuit Maker 2's assembler needs a place picked and
blueprints pasted, which a prior session already tried and could not do
quickly, and this one did not spend the budget re-trying it. Instead:
`cordial_native::game_activity::test_focus_textbox`, the same round trip
`textbox_info_arrives_slot_for_slot` already used inside that crate to prove
the fifteen-slot FFI layout, is now reachable from devctl as `fakefocus
<0|1> <x> <y> <w> <h> [text]` (and `fakeblur`), added for exactly this gap.
**Every reading taken through it is SYNTHETIC**: it proves the GTK side does
what a `multiline=1` spec says, and it proves nothing about what spec shape a
real multi-line box actually sends. With that seam, on `cordial-agent-
multiline`, `sway`, `--game-activity`, a synthetic 400x200 `multiline=1` box:

- `settext` with `"first line\nsecond line\nthird line"` (33 chars, 2
  newlines) read back byte-identical through `textbox`, and a `grim` capture
  shows all three lines, left-aligned, top-anchored in the placed rectangle
  -- not filling the window.
- `paste` with `"\nfourth line"` appended without flattening -- 45 chars, 3
  newlines afterward -- confirming `insert_at_cursor` on the buffer keeps
  the newline the single-line `insert_text` path would have dropped.
- Resizing the nested output 1280x800 -> 1600x900 with the box still focused
  left `x`/`y`/`w`/`h`, `multiline` and the text byte-identical before and
  after, and the `grim` capture afterward still shows a small, correctly
  sized box -- not the whole window -- which is the one failure mode this
  section exists to rule out. As with the single-line case above, a synthetic
  fixed-rect box proves the widget survives a resize and does not prove it
  follows a box whose own coordinates move, and it says nothing about
  fullscreen at exactly the output size (Sober #1026, cited above).
- Switching the same synthetic focus to `multiline=0` and `settext`-ing
  `"one\ntwo"` read back as `"one two"`, 7 characters, zero newlines --
  the single-line flattening path, exercised on the real Wayland widget for
  the first time.
- **RETRACTED, 2026-10-04: "Enter inserting a newline in a multi-line box
  needs no code here at all."** That was written from `fakefocus`, which has
  no engine behind it. A real chat box ("Say something") reports
  `multiline=1`; Enter reached the engine as a raw key, which sends the
  message and empties its TextBox, while GDK's own keyboard object also drove
  `gtk::TextView`'s newline binding, and the widget's change signal reported
  `"ok\n"` back over the engine's clear.
- **RETRACTED again, 2026-10-04: the first fix for that (swallow Return in the
  multi-line editor, send the engine the raw key, `CORDIAL_EDITOR_GTK_ENTER`)
  was the wrong owner.** It decided in the host that no multi-line box keeps
  its newline, which is the engine's call per box, and it left single-line
  boxes with a key Android never sends them. What replaced it is Android's
  contract: the focused box is an `EditText` and consumes Enter.
  - Multi-line: GTK inserts the newline, the text is synced like any edit, and
    the raw key is withheld from the engine
    (`input::editor_consumes_enter`, Wayland path only -- X11 has no editor).
    What the engine does next arrives through `onLuaTextBoxChangedCallback`.
  - Single-line: `gtk::Text`'s `activate` syncs the final text and calls
    `nativeReturnPressedFromOnScreenKeyboard(handle)` (`input::return_pressed`;
    dex prototype `(J)V`, `tools/dex_method.py` on classes2.dex), and the raw
    key is withheld. If a build does not export the native, the raw key is left
    alone, because it is then the only way Enter can arrive.
  - Cordial neither blurs a box nor clears the editor on Enter. Focus and
    clearing are the engine's, through `hideKeyboard` and the text callback.
  - Measured, nested sway, signed out. Synthetic boxes, `tools/text-input-e2e.py
    --only-engine-text`: 40 assertions pass; the same 40 against the old routing
    (`--client-env` switch, since removed) fail 11, all of them the Enter ones.
    A synthetic single-line box counts the ReturnPressed call but does not send
    it (its handle was never issued by the engine). On the real sign-in screen,
    Enter in the empty username field (`returnKeyType=3 manualFocusRelease=1`)
    called the native once with the real handle (`-> Ok(())`) and the engine
    answered by blurring that box and focusing the password field. With the old
    raw key the same press blurred the username box and focused nothing.
    Nothing was typed or submitted: the Sign In button is disabled while the
    fields are empty.
  - `INFERRED`: what a real multi-line box (a chat box) does with the newline,
    and what a single-line box that is not the sign-in form does after
    ReturnPressed. No capture holds either; a signed-in run is the check, with
    `CORDIAL_TRACE_TEXT=1` and `CORDIAL_TRACE_KEYS=1` (look for `return pressed`
    and `withheld`, then whether `textbox blurred` follows and whether
    `engine text arrived` carries the clear). mocktail's `FinishLocked`
    (Apache-2.0, `src/runtime/roblox_text_editor.cc`) additionally drives
    `nativePassText(handle, text, finished=true)` and closes its own editor
    unless `manualFocusRelease` is set, and says that mirrors `RbxKeyboard`'s
    action listener. **Cordial now does the same** (`input::return_pressed`,
    after the return call, for a real box whose `manualFocusRelease` is 0;
    `CORDIAL_RETURN_PASSTEXT=0` is the control): a game's phone chat box
    stopped sending on Enter after this commit, which the sign-in fields
    (`manualFocusRelease=1`) could not show. `INFERRED` that it restores the
    send -- no signed-in run has held it; look for the
    `nativePassText(.., finished=true)` line under `CORDIAL_TRACE_TEXT=1`.
  - Escape and an outside click still need no code here: both reach the engine
    as ordinary input and it decides whether the box blurs.
    `returnKeyType`/`manualFocusRelease` (slots 11/12) are read only to be
    traced, in `input::return_pressed`.

**UNVERIFIED**: everything about a real multi-line `TextBox`'s own spec --
whether Roblox ever actually sends `multiline=1` with a masked
`textInputType`, whether a real box's `manualFocusRelease` ever disagrees with
the always-defer-to-the-engine behaviour above, and whether `gtk::TextView`'s
plain `grab_focus` genuinely never selects existing contents the way a bare
`grab_focus` on `gtk::Text` would. Find a real one (Circuit Maker 2's
assembler is the standing lead) before trusting any of those.

## Open: the editor draws one font per process, and only the slot is left, 2026-08-27

**Most of this has shipped; what is left is one capture by a person.** The
editor no longer hardcodes a single family. It reads
`assets/android/fonts/font-mappings.json` and `assets/content/fonts/*` out of
the APK the user supplied, registers every shipped face with fontconfig, and
draws each box in the family, weight and slant its font id names. What is *not*
established is which constructor slot the id is in, so that is a runtime
variable rather than a compile-time guess.

It was never cosmetic. The engine stops drawing a box's own text while it is
focused and resumes on blur, so during editing the GTK widget's glyphs *are*
the visible text.

**The engine names the font, and the mapping ships in the archive.**
`com.roblox.engine.jni.model.NativeTextBoxInfo`, the styling spec handed to
`showKeyboard`, declares an `int` field spelled exactly `font` -- read out of
`classes2.dex`, `class_data_off=0x6e33f5`, `field_idx` 4718-4732, bounded
either side by `DeviceStaticParams` and `PlatformParams` so the run is this
class alone. Fifteen fields, tally 6 I / 5 F / 4 Z, matching the constructor
descriptor `(FFFFFZIIIIIIZZZ)V`.

### Two things this section used to say that are wrong

**"A 48-entry table ... in a gapless run" was half right.** 48 entries is
right and 44-51 is gapless, but the ids are `1, 2, 6..51`: **0, 3, 4 and 5 have
no row at all.** That matters twice over. It weakens the slot-6 reading, since
an `i6` of 0 would resolve to no font file. And 3, 4 and 5 are `SourceSans`,
`SourceSansBold` and `SourceSansLight` -- the engine's own default face for an
unstyled TextLabel -- so Roblox's own Android mapping does not cover Roblox's
own default font, even though `SourceSansPro-Regular.ttf` ships in the same
archive. That is the strongest available evidence that a fallback is mandatory
rather than a nicety. **Superseded:** Cordial now answers 3, 4 and 5 with the
Source Sans Pro Regular, Bold and Light files (`SOURCE_SANS_FALLBACKS` in
`editor_font.rs`). The earlier refusal to write the ids down left a box set to
`SourceSans` drawing in Builder Sans while `SourceSansItalic` beside it drew in
Source Sans Pro. The family, weight and slant are still read from the file by
fontconfig and checked against what the id means, and only id 6 may draw slanted.

**"`families/BuilderSans.json` gives the family string Pango needs" is right
for that one file and wrong in general.** Pango asks fontconfig, and fontconfig
reads the font file rather than Roblox's manifest, and the two disagree.
`LegacyArimo.json` and `LegacyArial.json` both declare `"name": "Arimo
(Legacy)"` while both pointing at `Arimo-Regular.ttf`, which fontconfig reads
as family `Arimo` -- so inverting the manifests is not even a function, one
file carries three declared names. The weights disagree too:
`ComicNeue-Angular-Bold.ttf` is declared as the `Regular` face at weight 400
and fontconfig reads it as 700. `FcFreeTypeQuery` on the extracted file is
therefore what `editor_font.rs` uses, because it is by construction the answer
Pango will resolve against.

Both were checked against the user's own APK on 2026-08-27, all 48 rows, with
`fc-query` and with `FcFreeTypeQuery` through the same `dlsym` path the code
takes.

### What is shipped

`crates/cordial-runtime/src/android/editor_font.rs` builds an id-to-face table
on first use. Measured on this host, 46 distinct files:
`FcConfigAppFontAddFile` accepted **46 of 46 in 48.8 ms** and `FcFreeTypeQuery`
read family, weight and slant from all 46 in **10.7 ms** -- so the mechanism
takes many files and the whole set is cheap. It is still built lazily rather
than at launch, because it also means extracting about 7.2 MB from the archive
for a feature that only matters once a game restyles a box; `install()` still
registers one font at window creation, so a launch costs what it always did.

`TextOverlay` carries `font_family`, `font_weight` and `font_italic` per box,
with the process-wide family as the fallback. Weight is carried because family
alone is not enough: the 46 files collapse to 38 fontconfig families, and ids
46-49 are all `Builder Sans` differing only in weight, so a family-only editor
would draw Roblox's Medium, Bold and ExtraBold boxes in Regular.

An id with no row falls back and says so once, naming the number. That number
is the whole of what a bug report has to go on, and it is the only thing this
channel can ever say about a marketplace font: the class declares no `L` field,
so a custom font's family asset id -- eleven digits in the manifests
themselves -- cannot cross a Java `int` at all.

### What is left: which slot, and one capture

`CORDIAL_TEXTBOX_FONT_SLOT=<6|7|9|10|11>` selects the slot at run time and
defaults to 9; `=none` turns per-box fonts off for a control in the same
session. The default is `INFERRED` and weakly: it rests on one capture of two
Login-screen boxes in which slot 9 read 46 on both and never varied, and 46 is
the id for `BuilderSans-Regular.otf`, which the login screen visibly draws.
Consistent, but a constant is consistent with any field that happens not to
vary between two boxes on one screen. Slot 6 read 0 on both and `Enum.Font.Legacy`
is 0. Only `textColor` is genuinely pinned, by a packed ARGB value nothing else
could plausibly be.

**The experiment is one capture and it needs a person, not a change.** Focus a
TextBox in a game that restyled its font and read `cordial_textbox`, which now
reports `i6 i7 i9 i10 i11 fontSlot fontId family` in its reply; or run under
`CORDIAL_TRACE_TEXT=1`, where the `text editor placed from` line carries the
same five ints and the family beside them. Whichever int moves *and* changes
the visible glyphs is the field. The control is a second box on the same screen
at the default font, or the same box with `CORDIAL_TEXTBOX_FONT_SLOT=none`.

Take it in a game using a **marketplace** font rather than merely a restyled
one, because that settles a second question at no extra cost. If one int reads
**100** -- `Enum.Font.Unknown`, the value a GUI object's legacy `Font` takes
when its `FontFace` has no enum member -- the legacy-enum reading is confirmed
and the "custom fonts cannot cross this channel" conclusion is final. If one
reads a small number outside 1-51, a session-local table exists somewhere and
that conclusion needs revisiting.

Every capture this project holds was taken on the login screen. That is the
whole reason one observation could not separate five candidates.

`i10` is on the candidate list even though `wayland.rs` already reads it as
`textInputType` for the password mask -- that reading is itself `INFERRED` from
the same login capture, nobody has recorded observing the masking engage, and
this is the experiment that would disprove it.

`z14` was missing from the `textbox spec` trace line until 2026-08-27, so the
fifteenth slot was invisible in every capture this project holds. It is printed
now.

### Two routes that would answer it and are not taken

Reading `TextBox.FontFace` from the DataModel: in-process introspection of the
engine, ruled out permanently by ADR-001 and ADR-003.

Disassembling the constructor's `iput` order, which would give true parameter
order outright: declined on AGENTS.md's licence line. Declared shapes, call
order and descriptors are observation; the body of a method is how it
implements something. Two independent agents reached that boundary on
2026-08-27 and both stopped at it rather than crossing it.

### Not applied, and deliberately

Every row of the mapping carries a third field, `fromRbxFontRatio`, a fraction
below or equal to one that varies by font. It plainly exists to reconcile
Roblox's text sizing with Android's per font. Nothing in Cordial consumes it,
and applying it naively would shrink today's editor by 21% -- the symptom that
motivated `editor_font.rs` was shape and weight, never size, so the size the
editor draws at is a working observation and a multiplier that contradicts it
is wrong. `INFERRED`: whatever the ratio multiplies, it is not the quantity
`font_size` arrives in. Do not apply it without a measurement, and do not let
it go unnoticed either.

## Open: the canvas goes black when a TextBox focuses IN AN EXPERIENCE

**Reproduced, characterised, not fixed.** This is the top open bug and the
elimination list below is the valuable part -- do not repeat it.

Press `/` in an experience. The chat box focuses, `sync_text_overlay` lowers
the engine's subsurface so the editor can be drawn over it, and the whole
window becomes a flat sheet of `#222226` (libadwaita's dark `@window_bg_color`).
Pressing Escape raises the canvas and the game returns instantly.

What is established:

- **The engine never stops rendering.** `presents` climbed 39138 to 39321 while
  the window was blank.
- **It is state-dependent, not build-dependent.** With the same binary in the
  same session, focusing a TextBox on the sign-in page lowers the canvas and
  the page stays visible -- 498 distinct sampled colours against 1 in-game.
- **The stacking itself works.** `place_below` takes effect; that is *why* the
  game disappears.

What has been ruled out, each by measurement:

1. **GTK painting an opaque background.** Forcing the toplevel *and every
   descendant* transparent (`.cordial-canvas-below *`) changed nothing.
2. **The CSS class not being applied.** Instrumented: `engine-host=true
   canvas-below=true mapped=true surface=true`, identical on the page that
   works and the one that does not.
3. **A stale opaque region.** It was genuinely stale -- only `set_canvas_cutout`
   rewrote it, and that runs off geometry changes which do not happen when a
   box focuses. Fixed anyway (`refresh_opaque_region`), and the black remained.
4. **GTK being starved of frames by the engine.** Pumping the main context for
   200 ms before the restack changed nothing.
5. **The window's decoration shadow being declared opaque.** Real, fixed, and
   not this.

The one instrument not yet brought to bear is a Wayland protocol trace of the
in-game transition. `WAYLAND_DEBUG=1` will not survive the client long enough
to reach an experience -- four consecutive launches sat at `presents` 0 or 1,
which is the timing distortion AGENTS.md warns about. Getting that trace needs
either a way to enable the trace mid-run or a lighter filter at the source.

The suspicious correlate, unproven: the Vulkan swapchain is recreated on
entering an experience (`vkCreateSwapchainKHR ... old swapchain none` followed
by `recreated`), between the lower that works and the lower that does not.

### Mitigated behind a switch, UNVERIFIED against the live bug, 2026-09-18

**Never committed:** neither switch below is in any commit. What changed the
restack afterwards is
[ADR-047](../adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame.md).

A dedicated investigation pass (own file, `$SCRATCHPAD/textbox-blank.md`,
Diagnosis section) reproduced the mechanism 23 times across nested sway and
host GNOME/Mutter -- held movement key, flooded pointer motion, both together
-- and never once saw `HostWindow::repaint_now`'s 40ms deadline miss, nor a
black-out. Every `repaint_now` painted in under ~6ms. That investigation's own
conclusion: the repaint race `repaint_now`'s 0.17.0 logging exists to catch is
real in principle (the function's own doc comment already records it being
"reported on both GNOME and Hyprland" before that logging existed) but does
not fire on this machine's two available compositors, so it could be measured
but not triggered here.

Given that, the change made is a **mitigation of the named mechanism, not a
confirmed fix**: `CORDIAL_REPAINT_EXTENDED_WAIT`, off by default, makes
`repaint_now` keep waiting on the same frame-clock signal past the existing
40ms deadline, up to a 200ms backstop, before falling through to today's
"proceed anyway" behaviour. With the switch unset, `repaint_now` is
byte-for-byte the pre-existing function -- same deadline, same log line, same
timing -- which is the control this change is measured against.
`crates/cordial-window/src/host_window.rs::repaint_wait_outcome` is the pure
decision logic pulled out of the wait loop, with seven `#[test]`s in the same
file covering a paint landing between the two deadlines (caught only when the
switch is on), a paint that never lands (gives up at the backstop, not
before), and a second, test-only switch below. A second env var,
`CORDIAL_REPAINT_FORCE_MISS`, collapses the fast deadline to zero on demand so
the race can be *triggered* rather than waited for, because 0/23 means it
never fires naturally on this machine's compositors -- force-miss alone
should reproduce the pre-mitigation worst case every time, and force-miss with
the extended wait also on should catch the same forced miss instead.

**Run on 2026-09-23: compiles and passes, but FORCE_MISS does not reproduce
the grey/black screen -- treat the patch as unproven hardening, not a fix.**
`cargo test -p cordial-shell` is clean (180 passed, 0 failed, 17 pre-existing
GTK/Wayland-display tests ignored; all seven `repaint_wait_outcome` tests pass
by name). Live measurement needed one correction first: the initial pass used
`devctl screenshot` (`cordial_screenshot`) to check for the grey/black canvas,
which reads Cordial's own Vulkan swapchain directly and is -- by the same
design this file's own "text isn't centred" entry above already states --
structurally blind to a compositor-stacking bug: the engine goes on rendering
a good frame into its swapchain regardless of what the compositor puts on top
of it. That first pass's "still renders, 0/10" was retracted as measured with
the wrong instrument, not reported as a result. Redone with `grim` against the
actual composited output (nested sway inside the `cordial` toolbox container,
the same pattern `tools/text-input-e2e.py` uses), sanity-checked first against
a known-flat state (1 distinct colour on an empty compositor vs 89,407 on real
rendering, so the instrument can see the discriminator this needs).

With that instrument: **Arm A** (`CORDIAL_REPAINT_FORCE_MISS=1`, extended wait
off), 10/10 cycles in a joined experience (Brookhaven, chat box via
`KEY_SLASH`) logged a confirmed `GaveUp` (a forced zero-wait restack, waited
4.5-14.2µs every time) and every composited screenshot showed full rendering
(72,588-80,781 distinct colours; docs/NEXT.md's own established discriminator
for this bug is a handful of colours, not tens of thousands). **Arm B**
(FORCE_MISS plus the extended wait) logged `PaintedExtended` directly on all
10/10 cycles (718µs-7.16ms, well inside the 200ms backstop), same full
rendering throughout. Repeated in `CORDIAL_FULLSCREEN=1` (Sober #1026's own
correlate): 5/5 natural cycles with the switch off and 5/5 with it on, zero
`GaveUp` either way, same as the pre-existing 0/23 windowed history. **Plain
verdict: forcing the exact repaint-race mechanism, confirmed on every single
cycle, does not produce the reported grey/black screen** in Brookhaven, via
chat focus, on this hardware. This does not prove the mechanism never
matters -- a precondition this session's environment did not hit (a specific
compositor, first-focus-ever timing, a longer-held miss) could still be
required -- but it is real evidence against "the repaint race alone, forced to
its worst case, reliably produces the symptom", and the patch should be
described that way rather than as a fix until something changes this. The
natural windowed condition (switch on vs off, no forcing) was not re-measured
with `grim` this session -- a real gap, not filled due to time spent chasing an
unrelated, ultimately-unreached repro request (a custom TextBox inside "FNF:
Remix", placeId 6520999642) that consumed the rest of the session's budget.
Full per-cycle numbers, screenshots and the retraction are in
`$SCRATCHPAD/textbox.md`.

## Fixed: the editor sits above the box on a text field's first-ever focus, 2026-09-23

A maintainer report: the first time a TextBox is focused after launch, the
GTK editor overlay appears well above the real box; every later focus in the
same process is placed correctly. **Reproduced and measured, root cause not
confirmed -- no fix shipped.**

Three independent fresh launches, Home's search field, `devctl textbox`
read immediately on first focus and again on a second focus after a blur:
the **second** focus is byte-identical across all three launches (`x=1062
y=10 w=1292 h=36`); the **first** focus differs every launch and is always
narrower and shifted right of that converged rectangle (`x=1193.48
w=1053.04`, `x=1114.04 w=1195.92`, `x=1099.24 w=1223.52`). `placed=engine`
in every case, first and second alike -- `resolve_textbox_geometry`'s
fallback path (a real suspect, since it draws a crude synthesised bar when
nothing else has answered) is ruled out by this: the value comes from the
same source both times, so the bug is in what the engine reports on a fresh
process's first read, not in which Cordial code path runs.

**Two live leads, neither confirmed.** The raw engine log for these same
three launches (`glViewTextBoxFocused`/`glViewTextBoxFocusLost` lines,
`$SCRATCHPAD/cordial-logs/stage6_launch{1,2,3}.stdout`) shows the *first*
click producing **two** `glViewTextBoxFocused() connect` events roughly
140ms apart with no focus-lost between them, before the deliberate blur --
consistent with focus handing off between two distinct native TextBox
objects (the search bar, then the modal it opens) rather than one box's
geometry settling over time, which would mean the test's "first focus"
reading landed on whichever of the two objects the poll happened to catch,
not a single box in two states. That would fit `resolve_textbox_geometry`'s
own existing comment about the search modal opening with a placeholder spec
before its real one arrives. A follow-up attempt to poll continuously
through a first focus (rather than stopping at the first non-empty reading,
which is what the original harness did) was attempted and did not reproduce
a focus at all in one try, on an already heavily-loaded shared machine --
inconclusive, not informative either way, and not repeated further this
session.

**Deliberately not fixed.** Shipping a change to `resolve_textbox_geometry`
or its polling without knowing whether this is "the same box settling" or
"two different boxes" would be exactly the guess this file's rules exist to
prevent -- a debounce-on-first-reading fix is right for the former and
merely delays showing a wrong-but-stable value for the latter. **Next step**:
relaunch with `CORDIAL_TRACE_TEXT=1`, poll `textbox` every ~100ms through the
whole first focus without stopping early, and correlate each reading's `gen=`
field against the `glViewTextBoxFocused`/`FocusLost` timestamps to see
whether the two connects carry different generations (two boxes) or the same
one with changing geometry (one box, animating). Raw data:
`$SCRATCHPAD/cordial-logs/stage6_results.json`,
`$SCRATCHPAD/textbox.md`'s Stage 6 section.

**2026-09-24: the exact next step above was run, on a different box, and came
back clean -- the bug is not "any fresh process's first TextBox focus."**
Nested sway (`GDK_BACKEND=wayland`, held keyboard/pointer devices, matching
`tools/text-input-e2e.py`'s own setup), `CORDIAL_TRACE_TEXT=1`, polling
`textbox` continuously through the whole first focus rather than stopping at
the first non-empty reading. On the sign-in form's username field -- reached
signed-out, on a throwaway profile that had never focused any TextBox before
-- the first-ever focus and a second focus after a blur are **identical**:
same handle (`140057368699008`), same geometry (`x=470 y=295.00003 w=340
h=22`) both times, one `glViewTextBoxFocused() connect` per click, no second
connect. This rules out a generic "first read in a fresh process is cold"
mechanism outright: if that were the cause, this box would show it too, and
it does not.

That leaves the search-bar-then-modal pattern (Home only) as the standing
explanation for the double connect, but it could not be tested this session:
a throwaway signed-out profile reaches **Landing**, not **Home** -- this
project's own established distinction -- and Landing has no bar-that-opens-
a-modal field. The Create Account form's Birthday field looked like a
candidate (a bar with a calendar icon, plausibly opening a picker) and was
tried; it never calls `showKeyboard` at all (`focus` stayed `none` the whole
poll window), so whatever widget draws it is not a `TextBox` and it answers
nothing about this bug. Reaching Home needs a signed-in profile, `CordialTest`
was off limits for this session (in use elsewhere), and no other profile on
this machine was this session's to sign into -- the same shape of stop
`docs/NEXT.md`'s 2026-08-30 "text isn't centred" entry above already
recorded once. **Not fixed, for the same reason as before: the evidence
needed to choose between "one box settling" and "two boxes" still points at
Home specifically, and this session could not reach Home.** Whoever can
should repeat exactly this test (continuous `textbox` polling,
`CORDIAL_TRACE_TEXT=1`, watch `glViewTextBoxFocused`/`handle=` at each of the
two connects) on the Home search bar, which is the one place the double
connect has actually been observed.

Two small, independent, verified fixes came out of this session's setup work
and are committed alongside the real one below: `tools/text-input-e2e.py`
hardcoded `target/release/cordial-run` with no override, which does not exist
on a host that builds in the toolbox container (`CORDIAL_E2E_BINARY` now
overrides it, same pattern as `CORDIAL_APK`/`CORDIAL_LIB_DIR`); and it
hardcoded `~/.local/share/cordial` for the devctl socket, ignoring
`XDG_DATA_HOME` entirely, so a throwaway-profile run -- exactly what
AGENTS.md tells an agent to use -- connected to nothing
(`ConnectionRefusedError`) while the client's real socket sat under the
redirected directory. Both are now respected.

### 2026-09-24: CordialTest, cleared for at most 3 launches, gave the answer

`CordialTest` became available (the freeze investigation using it finished)
for a strictly capped session: 3 launches, no more, given the account's use
that day. Launch 1 (of 3) reached Home and got the reading the whole
investigation had been missing.

**It is both leads at once, not one or the other.** Clicking Home's search
bar: first `glViewTextBoxFocused() connect`, handle `140011189334144`,
`showKeyboard` spec `x=516 y=10 w=358 h=36` -- the bar itself, real geometry,
immediately. 123ms later, a **second** connect, a **different** handle
(`140010950594688`) -- the search modal the bar opens, confirmed a distinct
native object, not the same box refocusing. Its own `showKeyboard` spec is
`x=0 y=0 w=0 h=0`, so `resolve_textbox_geometry`'s carry-over correctly holds
the bar's last placement ("text editor placed from the previous box, while
this one lays out"). Then `polled_textbox_info` takes over and **this is the
second half of it**: `nativeGetTextBoxInfo` returns a different rectangle on
every ask for about 700ms as the modal visually grows -- `x=427 w=455`,
`x=397 w=497`, `x=394 w=502`, dozens more steps, down to `x=332 w=592` and
staying there. Every one of those intermediate rectangles was being committed
and painted immediately, which is what a screenshot taken any time in that
700ms window sees as "the editor sitting on a narrower, shifted box" -- the
exact shape of the three fresh-launch readings from 2026-09-23 above, each
one just a different random sample of the same live animation. `resolve_
textbox_geometry`'s own doc comment already named the zero-spec half of this
("the real numbers arrive about a second afterwards"); what was missing was
that the *nonzero* answers arriving in that second are not stable either.

**The fix**, `crates/cordial-runtime/src/android/wayland.rs`,
`polled_textbox_info`: a rectangle from `nativeGetTextBoxInfo` is no longer
committed to `usable` -- the value the editor is actually drawn from -- on
the ask that produces it. It is held as a new `pending` field and only
promoted once the *same* rectangle repeats on the next ask (`RawTextBoxInfo`
already derives `PartialEq`, the same equality `sync_text_overlay`'s own
cache check already relies on). While a rectangle is unconfirmed, `usable`
keeps whatever was already committed, so the existing carry-over machinery
holds the editor at the bar's position exactly as it already does for a
zeroed spec -- one behaviour extended to a second precondition, not a new
one invented. `property_generation` is what was making this function get
asked dozens of times a second during the animation (see its own doc
comment, unchanged); nothing about that changed, only what an answer has to
do before it is trusted.

**Verified, launch 3 of 3** (launch 2 hit the unrelated, already-documented
startup freeze -- presents stuck at 2, correctly detected and aborted rather
than scored, one launch spent for nothing): the same click sequence as the
diagnostic launch, rebuilt binary. First focus: `x=516 w=358` (the bar) at
100-702ms, one connect to the modal's handle with the geometry still held at
the bar's, then a single direct jump straight to `x=332 y=10 w=592 h=36` at
802ms and stable for the remaining 1.6s of polling -- two committed
rectangles for the whole focus where there were previously upwards of eighty.
Second focus: `x=332 y=10 w=592 h=36` immediately, unchanged from before this
fix (the modal is already expanded by then, so there is nothing to confirm).
A `grim` capture of the composited window taken after the first focus
settled shows the GTK caret sitting inside the search box exactly where the
box is drawn (`$SCRATCHPAD/cordial-logs/verify3_first_grim.png`).

`cargo build --release` (toolbox) and `cargo test -p cordial-runtime --lib`
(388 passed, 0 failed) are both clean against this change. `tools/text-
input-e2e.py`'s full run was not repeated on `CordialTest` -- the 3-launch
budget was spent on the diagnostic, one wasted to the startup freeze, and the
fix verification, in that order, with nothing left for a fourth launch.
That suite's own assertions (typing, the double-insert guard, suppression
while a box has focus) are unrelated to what this change touches, but it has
not been run end to end since this fix landed and should be, on whatever
signed-in profile is next available.

## 0. SOLVED: typed text renders, in the box, 2026-08-25

**The engine sends geometry every time. Cordial could not receive it, because
the `<init>` hook was one argument short.**

`CORDIAL_JNI_TRACE=1 cargo build` prints the descriptor the engine looks up:

    Found symbol, Class=`...NativeTextBoxInfo`, StaticMethod=`<init>`,
      Signature=`(FFFFFZIIIIIIZZZ)L...NativeTextBoxInfo;`
    Call Unknown Static Function ... Method=`<init>`

Five floats, a boolean, six ints, **three** booleans. The hook had two. A
signature that never matches means `<init>` resolves to nothing, `new
NativeTextBoxInfo(...)` yields null, and the engine hands that null to
`showKeyboard` -- which is the `info=NULL` this section previously concluded
meant "the engine sends nothing". It sends everything.

With the fifteenth slot in place, clicking the home search bar:

    textbox spec from showKeyboard x=516 y=10 w=358 h=36 fontSize=20
      textColor=0xff202227

and a screenshot taken in the same second shows the caret sitting at the left
edge of that search field, in the field's own colour, with no fallback chrome.
Placement is correct when a spec arrives.

### What the platform contract actually is

The engine calls `glViewTextBoxFocused`, **stops painting the box's contents**,
and calls `showKeyboard` with a `NativeTextBoxInfo`. Android answers with a real
`EditText` styled from those numbers, and *that widget* draws the characters --
Gboard does not, no IME does. Cordial is the platform, so the editor is
Cordial's obligation rather than a workaround. Sober #99 has a maintainer
confirming the same TextBox working on the Android client and not on Sober;
Sober #987 is the same symptom, open since 2025-06-14.

### Two answers the engine gives, and only one is geometry

The home search bar reports `x=516 y=10 w=358 h=36`. The search *modal* it opens
then reports `x=0 y=0 w=0 h=0`. A zeroed spec arrives as `Some(info)`, so taking
it at face value placed a 0x0 editor -- invisible, and it defeated the fallback.
Both call sites now treat non-positive width or height as no usable geometry.

### The rest of the platform obligation

A focused box eats its own keys. `pass_key_event` was forwarding every character
to the engine's general key handler as well, so "w" in a chat box walked the
character. Measured: 12 suppressed / 0 forwarded by default, 0 / 12 with
`CORDIAL_KEYS_TO_GAME_WHILE_TYPING=1`. Escape, Tab, Enter, arrows, function keys
and modifiers still reach the game.

### How to check it without a person

`tools/text-entry-check.sh [profile] [text]`. It polls for readiness rather than
sleeping, retries the click, captures with `grim` -- `cordial_screenshot` reads
the engine's swapchain and cannot see a GTK editor at all -- and asserts each
step separately so a failure names the step. It warns rather than passes when
the geometry is zeroed, which is how the 0x0 bug was found on its first run.

## 0-prev. Why typed text is invisible: the engine sends no geometry, 2026-08-24

**Traced, not inferred.** `showKeyboard`'s fourth argument is the
`NativeTextBoxInfo` saying where the box is and how its text is drawn -- Android
places a real `EditText` from it, because the engine does not paint a focused
box's contents itself. For every box reachable from the app shell the engine
passes **null**:

    [cordial] showKeyboard: info=NULL spec_known=n/a
    [cordial] textbox spec unavailable

`nativeGetTextBoxInfo` is the same fact from the other side: exported, callable,
returns null, three runs. So there is no geometry to be had from any engine call
known here, and `android_classes.cpp`'s claim that Cordial "dropped" the spec
was wrong. Nothing is dropped; nothing arrives.

That settles the shape of the answer. **The overlay is not a workaround, it is
the platform obligation** -- and Sober's tracker says the same from outside: on
#99 a maintainer confirms the same custom TextBox *"works on the Android client
... but not on Sober"*. Same engine, same build. It works there because Android
puts a real widget up; it fails on both desktop runtimes because neither did.

Placement stays open and is bounded by the same finding: with a null spec there
is nothing to place against, so the editor goes where an on-screen keyboard's
own text would sit. **Whether an in-game `TextBox` supplies a real spec where an
app-shell React input does not is untested**, and it decides whether placement
is fixable in general or only for some boxes. That is the next thing to measure.

Two smaller things found on the way. The `<init>` hook for `NativeTextBoxInfo`
had the wrong signature -- `--dump-classes` shows libjnivm expects a
`shared_ptr<java::lang::Class>` before the five floats and ours lacked it, so it
could never have matched; corrected, and marked `INFERRED` because with a null
`info` it cannot be observed firing. And **`CORDIAL_SCRIPT` does nothing without
`CORDIAL_INSTR=1`**: four runs were read as "the click missed the button" before
that was noticed, and only a control with the change reverted -- which behaved
identically -- kept it from being blamed on the change under test.

## 1. Text entry — the last step before you can sign in

**The login form works.** Clicking Sign In on the landing page opens Roblox's
Lua-rendered login form — username, password with a reveal toggle, Quick Sign-in,
Forgot Password. Clicking a field focuses it and shows a caret. All of that is
verified by screenshot.

**What does not work is typing into it.** Characters do not appear. Everything
else about sign-in is now reachable, so this is the single remaining step.

The cause is almost certainly the same shape as the input bug it came out of.
Roblox reads text through its own on-screen-keyboard contract, and Cordial
implements none of the reverse half:

```text
nativeGetTextBoxInfo()                     -> NativeTextBoxInfo
syncTextboxTextAndCursorPosition2(String, I)
updateKeyboardSize(...)
nativeReturnPressedFromOnScreenKeyboard()
GameActivity.setSoftKeyboardActive(Z, I)   <- engine calls INTO Java
```

`nativePassText` and `nativePassKeyEvent` are already wired and are not enough on
their own. The engine calls *out* to Java to raise a soft keyboard and attach an
input connection, and nothing answers — so the field is focused with no text
source attached. Implementing that reverse contract is the job.

**Already ruled out, do not redo:** delivering keys through AGDK's
`onKeyDownNative` (accepted, ignored), delivering editing state through AGDK's
`onTextInputEventNative` with a populated `gametextinput/State` (accepted,
ignored), and re-sending window focus after the Lua app is up (no effect).

### What has since been established

Most of the reverse contract above is now wired, and the picture is much
narrower than "nothing answers".

**`showKeyboard`'s first argument is the handle of the box being edited.** It was
being discarded and text was then sent with handle 0, which the engine drops in
silence. Captured now, along with the box's current contents. `nativePassText`,
`syncTextboxTextAndCursorPosition2` and `updateKeyboardSize` are all driven and
all return without error, and `CORDIAL_TRACE_TEXT=1` shows focus detected and
text accumulating correctly. **It still does not appear in the field.**

**`updateKeyboardSize(visible=true)` destroys focus. This is the important one.**
The trace order is not ambiguous:

```text
textbox focused handle=139759059370112
updateKeyboardSize(visible=true)
textbox blurred
updateKeyboardSize(visible=false)
textbox focused handle=139759059370112
```

Focus bounces continuously while that call is driven. With
`CORDIAL_NO_KEYBOARD_REPORT=1` it is stable — one `focused`, no blur, confirmed
by control in the same session.

That also explains the field appearing to clear on every keystroke:
`edit_text_buffer` reseeds from the engine whenever the focus generation changes,
so a bouncing focus resets the buffer to empty between characters. The clearing
was self-inflicted, not the engine rejecting anything.

**Do not conclude `updateKeyboardSize` is useless and delete it.** The engine
asks for a keyboard, so something is expected to acknowledge one. What is wrong
is a bare `visible=true` with a zero-height rectangle at the window's bottom edge
— plausibly the engine re-lays-out around the reported keyboard and drops the
capture in the process. The call needs different arguments, or a different
moment, not removal.

**Ruled out as the cause of the bounce:** duplicate pointer delivery. Both AGDK's
`onTouchEventNative` and `NativeInputInterface` receive every click, so one press
does arrive twice — but disabling AGDK's copy (`CORDIAL_NO_AGDK_TOUCH=1`) leaves
the bounce exactly as it was.

### Where this is going

Synthesising an input method by hand is the wrong shape and is being abandoned.
Cordial becomes a **bridge**: the platform's own input method on one side,
Android's contract on the other. On Wayland that is `zwp_text_input_v3`, which
the compositor routes to whatever the user actually runs — ibus, fcitx,
squeekboard on a phone — so composition, dead keys and CJK candidate windows stop
being Cordial's to reimplement badly.

The Android half does not go away: the engine only speaks `showKeyboard` and
friends, because it is the Android build. What goes away is Cordial inventing the
editing state in the middle. See
[ADR-011](../adr/ADR-011-wayland-and-libadwaita.md).

### The Android half is bigger than `showKeyboard` — AGDK's `InputConnection`

**Correction to "the engine only speaks `showKeyboard` and friends."** A live
run's jnivm log shows the engine also reaching for
`InputConnection.setState`/`setSoftKeyboardActive`/`restartInput` and getting
`Constructed Unresolved symbol` every time — the *outbound* half of AGDK's own
`GameTextInput` contract, engine calling out to report its own idea of the
editing state, as distinct from the *inbound* half
(`onTextInputEventNative`) already ruled out above. Nothing had ever
constructed an `InputConnection` object for the engine to call these on, so
every one of these calls landed on a receiver that did not exist.

Implemented in `native/game_activity.cpp`:

- `InputConnection` (`com/google/androidgamesdk/gametextinput/InputConnection`),
  constructed once and handed to the engine via
  `GameActivity.setInputConnectionNative` — driven directly from
  `load.rs` right after the surface is handed over, the same way
  `cordial_game_activity_init` drives `initializeNativeCode` directly instead
  of waiting for a Java caller that does not exist. Signatures are from the
  shipping APK's dex (`tools/dex_method.py`), not guessed:
  `setState(Lcom/google/androidgamesdk/gametextinput/State;)V`,
  `setSoftKeyboardActive(ZI)V`, `restartInput()V`.
- `GameActivity.setImeEditorInfoFields(III)V`/`setWindowFlags(II)V` — also
  previously unresolved, now real no-op hooks; resolving is the point, per
  `NativeTextBoxInfo`'s own comment on the pending-exception hazard an
  unresolved call carries.
- `android::input::reseed_if_needed` (`crates/cordial-runtime/src/android/
  input.rs`) now prefers `InputConnection.setState`'s text and caret over
  `showKeyboard`'s one-shot byte-array snapshot, once at least one `setState`
  has actually arrived — `setState` is refreshed rather than captured once at
  focus time, and carries a real caret where `showKeyboard`'s array carries
  none.

**Deliberately not done, and why:** reseeding *live*, on every
`ime_state_generation()` change rather than only at the existing
focus-change boundary. `setState` is also how the engine would echo back
whatever Cordial itself just pushed via `pass_text`/`sync_textbox`; treating
every echo as a fresh overwrite mid-keystroke is the same shape of feedback
loop that produced the focus-bounce bug two sections up, and confirming a
live-overwrite version does not reintroduce it needs the interactive test
this change has not yet had (see below).

**Verified:** `setInputConnectionNative` registers cleanly
(`CORDIAL_ANDROID_TRACE=1` shows `InputConnection registered with the
engine`) and a full run reaches `APP_READY (Landing)` with no
`Constructed Unresolved symbol` for `InputConnection` or either `GameActivity`
method, on Wayland. **Not yet verified:** that `setState` actually arrives
once a field is focused and typed into, or that the reseed change makes
characters appear — both need clicking into a real field and typing, which
this session's automated environment could not do (the desktop session was
screen-locked for the remainder of it). Do the interactive test — click a
field on either backend, type, screenshot — before trusting this as the fix
rather than as a well-motivated, resolves-cleanly, unverified-live change.

### Why the text is invisible while you type: Android draws it with a real widget

Established 2026-08-02, and it reframes this whole section. The engine is not
failing to receive the text and there is no message that makes it render.

**The symptom.** Typing into a focused box shows nothing and draws no caret. On
blur the full, correct string appears at once.

**What that rules in.** Cordial sends *nothing* at blur — `nativePassText` is off
by default and `hideKeyboard` only marks the box blurred. So the correct string
that appears on blur can only have arrived through the per-keystroke
`syncTextboxTextAndCursorPosition2` calls. The engine held it the whole time and
withheld the *drawing*, deliberately.

**`nativePassText` per keystroke, retried 2026-08-24.** It had once been seen to
blur the box after every character. Nine runs with `CORDIAL_PASS_TEXT_ON_KEY=1`
showed no early blur, and the focused field still rendered empty, so it stays off
for want of any benefit.

**Open: text invisible after clicking off a box** (reported 2026-08-31, Intel
under Mutter). That is a regression against the table below, and not Sober's
NVIDIA text renderer fault (#1845, #1026), which needs NVIDIA. Suspected: the
blur path clears the engine's copy past the focus guard in
`connect_editor_changed`. `CORDIAL_LOG=input::text=trace` across focus, type and
blur settles it: an empty `syncTextbox` at blur means cleared, none means the
engine has the text and stopped drawing it.

**Why.** On Android the editing-time display is not the engine's job. It belongs
to a real `android.widget.EditText` laid over the GL surface:

```text
Lcom/roblox/client/RbxKeyboard; -> Lq/l; -> Landroid/widget/EditText;
```

Verified from the dex `class_def` superclass chain. `RbxKeyboard` carries
`getCurrentTextBox()J`/`setCurrentTextBox(J)` — the same handle `showKeyboard`
passes — plus `i(NativeTextBoxInfo, String)`, `l(NativeTextBoxInfo)`,
`setManualFocusRelease(Z)`, `onSelectionChanged`, `onKeyPreIme`, `autofill`, an
inner `TextWatcher` and an `OnEditorActionListener`. In
`res/layout/activity_game.xml` it is a sibling of the GL surface's container,
`background=@android:color/transparent`, `visibility=gone`, `match_parent` —
a transparent editor revealed over the surface on demand.

That is what `NativeTextBoxInfo`'s fields are *for*. `x, y, width, height,
fontSize, font, textColor, xAlignment, yAlignment, multiline, textWrapped`
are not IME hints; they are how to style a widget so it looks exactly like the
Roblox box underneath it. Only `textInputType` and `returnKeyType` configure an
IME. And the engine pushes text *out* during editing —
`onLuaTextBoxChangedCallback(String)` and the no-argument
`onLuaTextBoxPropertyChangedCallback()`, whose only sensible response is to
re-read that geometry. A "properties changed" callback is only needed if Java is
displaying the box. **Both were unimplemented in Cordial** when this was written
(`docs/analysis/unresolved-java.md` §2c); the property callback now bumps a
counter the pump re-reads geometry on, and the text callback now carries the
engine's text to the editor (`input::apply_engine_text`, 2026-10-04).

So the shadow buffer was never the problem, and deleting it was never going to
help: **the missing piece is a widget, not a message.** Cordial has to draw the
editing text itself, positioned and styled from those 14 fields, which
`NativeTextBoxInfo::init` (`native/android_classes.cpp:220`) currently accepts
and discards.

**There is already an instrument for this and nobody was reading it.**
`FLog::NativeInput` and `FLog::DataModelBindings` are on by default and narrate
the path in Cordial's own engine log, no `flags.json` needed:

```text
onTextBoxFocused: 0x7f366c4d0080
handleTextBoxFocused_AndroidLayer_:
```

in `~/.local/share/cordial/instances/default/data/files/appData/logs/*_Player_*.log`.
Note the engine's own name for it: `_AndroidLayer_`.

### Confirmed 2026-08-03: a focused box does not draw its own text, and the keyboard report is not what decides it

The experiment this section asked for has been run, three times, on the X11
backend with `--profile agent-text`, build `0.3.0-21-gf70ee23-dirty`. It is no
longer "not yet confirmed".

**How it was driven, because that was the blocker for four separate
investigations.** `CORDIAL_SCRIPT` now takes `click:640x308` and `type:abc`
alongside `fullscreen`/`motion-on` — a click and a keystroke through Cordial's
own input path (`input::script_click`/`script_type`), calling the same natives
with the same arguments `x11.rs`'s and `wayland.rs`'s own
`dispatch_button`/`dispatch_key` call. Nothing goes near a compositor, so the
rule that forbids `XTestFake*`/`ydotool`/`wlr-virtual-keyboard` is untouched:
Cordial *is* the client and there was never anything to inject into. Every
sentence in this file that ends "that needs a keystroke, which no Wayland-safe
automation here can supply" is now wrong. The whole login-form sequence is one
launch:

```bash
CORDIAL_TRACE_TEXT=1 CORDIAL_INSTR=1 \
CORDIAL_SCRIPT=25:click:640x382,32:click:640x308,34:type:abc,40:click:640x374,48:click:640x308 \
  just client --x11 --run 70
```

`--x11` because the window it makes is an ordinary X11 window, so
`import -window <id>` photographs it. There is no equivalent on this GNOME
Wayland session: `org.gnome.Shell.Screenshot` answers `AccessDenied` and `grim`
is not a thing outside wlroots. That is a limitation of the *observation*, not
of the backend under test — the engine renders into a Vulkan swapchain either
way.

**What it showed**, at 1280x720, clicking Sign In, then the username field:

| t | what happened | what the window showed |
|---|---|---|
| 33 | box focused, empty | placeholder `Username/Email/Phone` |
| 36 | `abc` typed, `sync=true` for each character | **nothing** — no text, no caret |
| 44 | password field clicked, so the username box blurred | **`abc`** |
| 52 | username box clicked again, nothing typed | **nothing** — `abc` gone again |

At t=52 the engine's own trace reads `textbox focused handle=… current=3 bytes`,
so the engine is holding `abc` and has been asked to draw a box it knows
contains it. It draws an empty box. **The existing text vanishes on focus
alone**, which is exactly the condition this section named for the widget
diagnosis holding.

Repeated with `xyz`, and the append case works too: refocusing the box that
already held `xyz` and typing `d` gives `xyzd` on the next blur, so nothing is
being lost — only withheld from the screen while the box has focus.

**The `updateKeyboardSize` theory below is disproved, in the same session, with
the control it asked for.** The run above with `CORDIAL_KEYBOARD_REPORT=1` —
which now sends the corrected `visible=false, x=0, y=720, w=1280, h=0` baseline
at every focus change, the shape the real-Android capture shows — is
pixel-identical at every one of those four moments. The engine was told, truthfully
and in the real client's own wording, that no soft keyboard is up, while a box
had focus and text was arriving, and it still drew nothing.

Two things worth keeping from that run: the corrected report **does not bounce
focus** (the `visible=true` with zero height that did is long gone), and it
changes nothing else either, so `CORDIAL_KEYBOARD_REPORT` stays off by default
for want of a reason rather than for fear of it.

**Where that leaves the Sober counter-evidence below: unverified, and nobody
here has checked it.** The claim is second-hand — Sober shows typed text live —
and the one Sober engine log on this machine
(`~/.var/app/org.vinegarhq.Sober/data/sober/appData/logs/*_Player_*.log`) has
zero hits for `TextBox` in 864 lines, so that session never focused a field and
cannot corroborate anything. If somebody wants to settle it, that log is where
the evidence would be: focus a box in Sober, type, and grep the log for
`handleTextBoxFocused_AndroidLayer_`. If Sober's engine narrates the same
`_AndroidLayer_` handover and still draws the text, the difference is in what
Sober answers, and this section is wrong. Until then the measurement above
stands and the second-hand claim does not.

**What the overlay needs, and it is less than it sounds.** `showKeyboard` already
hands over the box in window pixels, and Cordial already parses it —
`CORDIAL_TRACE_TEXT=1` prints, for the username field of a 1280x720 login form:

```text
textbox spec from showKeyboard x=470 y=297 w=340 h=22 fontSize=16 textColor=0xffd5d7dd
```

Measured against the screenshot, that rectangle is the *text* area inside the
rounded field (which spans roughly x 460..820, y 293..325), in the same
coordinate space the click that focused it used, top-left origin. So the
positioning half of an EditText-equivalent needs no new engine call at all: it
needs a surface over the canvas — a `wl_subsurface` on Wayland — a font, and the
buffer `input::text_buffer_snapshot` already keeps. Not attempted here, because
a half-built one is worse than none.

**A thing observed and not explained, so nobody reads past it:** the placeholder
label hides when the text arrives in two of the three runs and stays visible in
the third, with identical scripts. The placeholder is a separate label the Lua UI
shows while `Text` is empty, so hiding it means the property really did change;
staying visible in one run means either it did not, or the frame was stale.
Presents sit at exactly 1.0/s here — the idle throttle (§1d) — and **typing does
not lift it**, while a click does (6.9/s), so a frame is up to a second old and
the engine is not redrawing on text arriving. That is a lead for whoever chases
`onLuaTextBoxChangedCallback`, and it is not evidence of anything on its own.

**Counter-evidence, raised 2026-08-02, and unverified — see above.** Sober shows
typed text live, as you type — and Sober's engine process links raw EGL/GLESv2
with its own Wayland client and no toolkit at all. Its GTK4/libadwaita/WebKitGTK
usage is in a separate binary for web views, so there is nothing over its
surface that could be drawing that text. If the engine could only ever be drawn
into by an overlay editor, Sober could not do what it demonstrably does.

The mechanism that suggested, and it is the one the measurement above kills: on
Android, touching a field does not raise the soft keyboard when a hardware
keyboard is attached, and with no soft keyboard up the engine would draw its own
text and its own caret. What tells it which case it is in is `updateKeyboardSize`
— which Cordial had never once reported correctly *while someone typed*. It has
now, and the screen did not change.

### Ctrl+V is bound, and `CORDIAL_TRACE_TEXT` no longer prints what you typed

Two changes on the same path, 2026-08-03.

**`CORDIAL_TRACE_TEXT=1` used to put the focused field's contents on the
terminal** — once per keystroke from `pass_text`, and again per key from each
backend's own trace line. The field anyone debugging this reaches for is
Roblox's password box. It now prints a byte and character count and the caret,
which answers every question the switch exists for, since the bug is that
characters do not *paint* rather than that the wrong ones arrive.
`CORDIAL_TRACE_TEXT_SHOW_PASSWORDS=1` prints the text, and is named so that
nobody turns it on without deciding to. Verified in a live run: a paste of the
developer's own clipboard through the focused box logged
`text -> <26 bytes, 26 chars> caret=26` and nothing else.

**Ctrl+V now pastes into the focused box**, in both backends, through
`clipboard::paste_into_engine`. Note the shape, because it explains why there is
no engine call to hunt for: on Android the `EditText` over the GL surface
handles the paste itself and the engine only ever sees text arrive through
`gametextinput`, so a paste is an insert on the same path a keystroke takes.
Cordial is that editor. `input::is_paste_shortcut` is unit-tested (Ctrl+Shift+V
is deliberately *not* paste — it means "without formatting" everywhere else),
and `paste_into_engine` was measured by the work that added it. **`INFERRED`:**
the two centimetres of wiring between them have never been crossed by a real
Ctrl+V, because a real keystroke needs the developer's own keyboard and the
scripted seam calls `paste_into_engine` directly. On the X11 backend it will
fail honestly — GTK has no display open there, which is where the clipboard
lives, and the trace says so.

### The capture does not cover text entry. Do not grep it for this

Checked exhaustively on 2026-08-02, because the repo's one rule sends everyone
here first. `docs/traces/` holds one capture — `waydroid-roblox-startup.log.gz`,
2432 lines — and the session that produced it **never touched a TextBox**. It
launches `ActivitySplash`, reaches the Lua home screen, and is backgrounded
without interaction.

Hits across the whole capture, case-insensitive: `syncTextboxTextAndCursorPosition`
0, `nativePassText` 0, `nativePassKeyEvent` 0, `nativeGetTextBoxInfo` 0,
`nativeReturnPressed` 0, `NativeTextBoxInfo` 0, `TextBox` 0, `InputConnection` 0,
`InputMethodManager` 0, `restartInput` 0, `setImeEditorInfoFields` 0,
`setSoftKeyboardActive` 0. `showKeyboard`'s two hits are both inside the flag
name `EnableTextInputRestoreOnShowKeyboard`, not a call.

So for text entry the trace is not a lookup, and the rule's protection does not
apply — which is exactly when this project has historically gone wrong. **The fix
is another capture, not another theory:** the same `adb logcat` procedure in
`docs/traces/README.md`, driven into the home screen's search box (reachable
without a login), typing a few characters and blurring. `rbx.glview.layout`
already logs at verbosity V, so a keyboard-visible `onUpdateKeyboardSize()` would
appear the moment the IME opens.

**What the capture does establish**, twice, at surface bring-up (lines 1113 and
1263, immediately after the `SurfaceView` resize and before `surfaceCreated`):

```text
rbx.glview.layout: [a.e()-51]: onUpdateKeyboardSize() v:false x:0 y:999 w:2491 h:0
```

That confirms `updateKeyboardSize(Z,I,I,I,I)` is `(visible, x, y, width, height)`,
and that the real client's keyboard-hidden baseline is `visible=false` with a
**real** rectangle — full UI width, zero height, at the bottom. Not an empty one.
`INFERRED`, and flagged by the agent that found it: that line is the app's own
Java-side layout callback, and a 1:1 correspondence with the JNI call was not
established.

The capture never shows `updateKeyboardSize` with `visible=true`, so it cannot
say what rectangle the engine gets when an IME is actually up.

## The `NativeTextBoxInfo` constructor's slots

The descriptor is `(FFFFFZIIIIIIZZZ)V`. The dex gives the class fifteen fields
(`classes2.dex`, `class_data_off=0x6e33f5`): `x y width height fontSize` (F),
`editable textWrapped multiline manualFocusRelease` (Z) and `font textColor
textInputType returnKeyType xAlignment yAlignment` (I). The list is sorted by
name, so it is not the constructor's order, and parameter names are stripped.

- Slots 0 to 2 are x, y and width: on the Login screen at 1280x720, 470 is
  `(1280-340)/2` and the two boxes differ only in slot 1.
- Slot 8 is `textColor` (`0xffd5d5dd`), so the alphabetical guess that puts it at
  slot 7 is wrong.
- Slots 3 and 4 as height then font size is `INFERRED`: a 16px box holding 22pt
  text is not a text field.
- Slots 6, 7, 9, 10 and 11 follow mocktail's declared order, as above.
- Slot 5 is `multiline`, 12 `manualFocusRelease` and 13 `textWrapped`, also from
  mocktail's fourteen-argument form. Both Login boxes are single-line and read 1
  at slot 12, so captures alone could not place it.
- `z14` has no counterpart in mocktail; `editable` is the likeliest name.

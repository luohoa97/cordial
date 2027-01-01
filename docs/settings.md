# Settings and profiles

<!-- description: Raw mouse input, games in the background, render scale, and one profile per Roblox account. -->
<!-- icon: sliders -->

Settings has these tabs, and a VR tab where VR can run. The search button at the
top left finds a setting by name, except rows folded inside another, such as those
under **Marketplace**.

| Tab | What is on it |
|---|---|
| General | Appearance, input and sound, the session, and **Advanced**: a launch wrapper, environment variables and the reported device. Last are the [usage count](usage-count.md) and [crash and performance reports](log-reports.md) |
| Graphics | Frame rate, lower CPU use, frame spacing, render scale, frame pacing, renderer, graphics card, overlays |
| Roblox | Which server you join, the saved sign-in and stored data |
| Version | The game runtime, the builds kept for each, and updates |
| Plugins | Installed plugins, installing more, and developing one |
| FastFlags | This profile's FastFlags |

Raw mouse input is under **Settings → General → Input and sound**, and games in
the background under **General → Session**. All profiles and both runtimes share
them, and they are kept in `$XDG_CONFIG_HOME/cordial/shell.json` (normally
`~/.config/cordial/shell.json`). A change reaches a running Cordial (android) game
at once; Cordial (rosemary) is given them when it starts.

You can edit that file by hand. A value Cordial does not know leaves that one
setting at its default. A file that is not valid JSON is not used at all: the
next change in Settings writes a new one and keeps yours as `shell.json.broken`.

## Raw mouse input

**Raw mouse input** turns the camera by how far the mouse moved, without your
desktop's mouse acceleration and speed. It is off by default, and the camera then
follows your desktop's mouse settings. Cordial adds no acceleration of its own.

The cursor follows your desktop's settings either way. To have no acceleration
there, turn it off in your desktop's mouse settings.

## Games in the background

**Slow down in the background** saves power while you do something else.

| Choice | When the game slows down |
|---|---|
| When hidden (default) | Minimised, on another workspace, or fully covered |
| When not focused | Whenever you work in another window. Saves the most |
| Never | It keeps its full speed |

On Cordial (android) a slowed game draws about one frame a second. Roblox is told
that the window lost focus with every choice, so a game can still react to that.

## Render scale

**Settings → Graphics → Render scale** sets how sharply the game is
drawn, from 50% to 200%. **100%**, the default, is your screen's own resolution.
Lower is blurrier: 50% draws a quarter of the pixels. That is faster only when your
graphics card is the limit, as it often is on a 4K screen. Higher is sharper and can be
slower. Buttons and text keep their size.

Once your screen's scale times Render scale reaches 200%, Roblox draws the 3D world
with 80% of the pixels and stretches it. Buttons and text stay at full sharpness. So
on an unscaled screen, 200% gives the world about three times the pixels, not four.

A change applies at the next launch. It works in Cordial (android) on Wayland; on
X11 it does nothing. However high you set it, Cordial draws at most 8192 pixels
across, or your screen's own width if that is more.

## If the picture sometimes goes soft

With Roblox's graphics quality on Automatic, the 3D world can go soft for a few
seconds: Roblox draws it at a lower resolution, even when the graphics card has room
to spare. To avoid that, set graphics quality to 10 in Roblox's own menu inside a
game. This costs frame rate on a slow graphics card, and does not lift the 80% limit
described above. Seen in Cordial (android).

## Frame rate

**Settings → Graphics → Frame rate** sets how many frames a second
Roblox aims for: a usual limit, or **Custom…** for any number from 10 to 1000. Unlike the settings above it is saved per profile, as a
[FastFlag](fastflags.md#raise-the-frame-rate). **Automatic** follows your display
up to 240, or the limit set in Roblox's own settings. A higher limit applies at the next launch.
At very high rates your avatar could stay see-through after zooming out of first
person, so for about half a second after you scroll or press I or O, Cordial
(android) holds frames to 480 a second. It cannot do that when the game moves the
camera itself, or a wall pushes it into you.
It works in Cordial (android) only: Roblox's macOS client ignores the flag, so the
row is greyed out with Cordial (rosemary).

## Smooth Frames (frame spacing)

**Settings → Graphics → Smooth Frames (frame spacing)**, on by default, holds frames that are ready
early so they leave evenly spaced. It can add about 2 ms of input delay at 60 fps. A
change applies at the next launch. It works in Cordial (android) with Vulkan, and a
`CORDIAL_FRAME_SPACING` you set yourself wins over the switch. More:
[Even frames](fastflags.md#even-frames).

## Lower CPU use

**Settings → Graphics → Lower CPU use**, off by default, saved about 12% CPU in one test on
one computer. A higher frame rate has not been shown. It sets the FastFlag
`FFlagTaskSchedulerDetachArbiters4` to `False`; off leaves Roblox's own value. A change,
on or off, takes effect the second time you start the game: the engine builds its scheduler
from the flag cache the previous start left.

## Graphics card

**Settings → Graphics → Graphics card** chooses which card Roblox is
drawn on. The row is there only on a PC with more than one, and **Automatic**, the
default, leaves it to your system.

A change applies at the next launch. It works in Cordial (android), not in VR. If
the chosen card is gone, Automatic is used and the log says so. If Roblox cannot
use the chosen card with Vulkan, it uses OpenGL ES. A variable you set
yourself wins over the setting: `CORDIAL_GPU`, `DRI_PRIME`,
`MESA_VK_DEVICE_SELECT`, `__NV_PRIME_RENDER_OFFLOAD`, `__VK_LAYER_NV_optimus`,
`VK_DRIVER_FILES`, `VK_ICD_FILENAMES` or `VK_LOADER_DRIVERS_SELECT`.

It has not been tried on a PC with two graphics cards, with NVIDIA's driver or in
the Flatpak.

## Audio latency

**Settings → General → Audio latency** makes sounds arrive sooner after
what caused them.

| Choice | What it does |
|---|---|
| Normal (default) | Your sound server decides |
| Low | Asks for blocks of 512 frames, about 11 ms |
| Lowest | Asks for blocks of 256 frames, about 5 ms. The likeliest to crackle |

If sound crackles, go back to Normal. A change applies at the next launch and works in
Cordial (android), with PipeWire or PulseAudio. Other apps' sound uses the shorter
blocks too while a game is open.

If you hear no difference, your sound server may have a longer minimum. On PipeWire,
`pw-top` shows the block in use in the `QUANT` column, and
`pw-metadata -n settings` shows `clock.min-quantum`, which Cordial cannot go below.
A `PIPEWIRE_LATENCY` you set yourself wins over the setting.

It has not been tried in a game yet.

Why: [ADR-097](adr/ADR-097-a-shorter-sound-delay-is-a-choice.md).

## Sound output and microphone

Cordial (android) plays through the desktop's default output, and Roblox's own
settings list only one device. To send Roblox somewhere else, use a mixer that lists
apps, such as KDE's sound settings or `pavucontrol`, and pick a device for Cordial
while a game is playing. [Cordial (rosemary)](cordial-rosemary.md) lists the PC's
devices inside Roblox.

## Profiles

A profile is one Roblox account: its sign-in, FastFlags, plugin permissions and
Roblox's own data. Pick the one to play from the button at the left of the
launcher's header bar. Two profiles can play at the same time, each in its own
window; one profile cannot be open twice.

- **New Profile…** in that menu makes one. It starts signed out.
- **Delete Profile…** deletes the profile you have selected, after asking: its
  saved sign-in, including the copy in your desktop keyring, its settings,
  FastFlags, plugin permissions, play history and Roblox's data. It cannot be
  undone. A profile that is running is not deleted. If the keyring cannot be
  reached, Cordial tells you to remove that entry yourself.

Why: [ADR-012](adr/ADR-012-profiles-and-instances.md).

### Sign in with your browser

If you are signed in to Roblox in your browser, a profile can take that sign-in over.

<!-- steps -->

#### Open Roblox in your browser

Choose **Sign In with Browser…** in the profile menu, or on the bar at the top of the
launcher while nobody is signed in. Sign in on roblox.com if you are not already.

#### Press Play on any game, in the browser

A bar in the launcher says so until you do. Leave the launcher open, and let the
browser open the link with Cordial. If something else opens, **Report a
Problem** in the main menu shows what your Play button is set to and how to change it.

#### Check the name and press Sign In

Cordial names the account and the profile it will be signed in on. It then joins the
game, and that profile stays signed in.

<!-- /steps -->

> [!WARNING]
> Only press **Sign In** if the name is yours and you pressed Play yourself. Any
> website can open a Roblox link, and one could try to sign you in to somebody else's
> account.

A profile where somebody is signed in is left alone: the account gets a new profile
instead. If Roblox is open on the profile, close its window first.

> [!NOTE]
> New, and confirmed with one real account so far. Roblox may still ask you to verify
> yourself, in the browser too.

Why: [ADR-089](adr/ADR-089-sign-in-with-your-browser.md).

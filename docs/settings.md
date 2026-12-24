# Settings and profiles

<!-- description: Mouse acceleration, games in the background, render scale, and one profile per Roblox account. -->
<!-- icon: sliders -->

The first two settings below are in **Settings → General → Performance**. All profiles
and both runtimes share them, and they are kept in
`$XDG_CONFIG_HOME/cordial/shell.json` (normally `~/.config/cordial/shell.json`). A
change reaches a running Cordial (android) game at once; Cordial (rosemary) is
given them when it starts.

You can edit that file by hand. A value Cordial does not know leaves that one
setting at its default. A file that is not valid JSON is not used at all: the
next change in Settings writes a new one and keeps yours as `shell.json.broken`.

## Mouse acceleration

**Use system mouse acceleration settings** decides whether your desktop's mouse
acceleration also turns the camera. It does not add acceleration of its own.

| Choice | What it does |
|---|---|
| Cursor and camera (default) | Your desktop's setting applies to both |
| Only the cursor | The camera gets raw mouse movement, so its speed does not depend on your desktop's setting |

## Games in the background

**Slow the game down in the background** saves power while you do something else.

| Choice | When the game slows down |
|---|---|
| When the window is not visible (default) | Minimised, on another workspace, or fully covered |
| When the window is not focused | Whenever you work in another window. Saves the most |
| Never | It keeps its full speed |

On Cordial (android) a slowed game draws about one frame a second. Roblox is told
that the window lost focus with every choice, so a game can still react to that.

## Render scale

**Settings → General → Graphics → Render scale** sets how sharply the game is
drawn, from 50% to 200%. **100%**, the default, is your screen's own resolution.
Lower is faster and blurrier: 50% draws a quarter of the pixels. Higher is sharper
and slower. Buttons and text keep their size.

From twice the pixels per point up, Roblox draws the 3D world at 80% of the pixels
and stretches it; buttons and text stay sharp. That is any screen scaled to 200% or
more, and Render scale at 200% on an unscaled one, where the world gets about three
times the pixels of 100% and not four.

A change applies at the next launch. It works in Cordial (android) on Wayland; on
X11 it does nothing. However high you set it, Cordial draws at most 8192 pixels
across, or your screen's own width if that is more.

## Frame rate

**Settings → General → Graphics → Frame rate** sets how many frames a second
Roblox aims for. Unlike the two settings above it is saved per profile, as a
[FastFlag](fastflags.md#raise-the-frame-rate). **Automatic** follows your monitor.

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

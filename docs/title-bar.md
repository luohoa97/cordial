# Game title bar

<!-- description: Choose a default, compact or hidden title bar for the game window. -->
<!-- icon: window-maximize -->

**Settings → General → Game window → Title bar** offers **Default**, **Compact** and **Hidden**. The choice applies to a game that is already running. Default is the default.

| Choice | What you get |
|---|---|
| Default | Your desktop's own title bar where the desktop draws one (KDE Plasma, sway), otherwise Cordial's header bar (GNOME, Hyprland) |
| Compact | A shorter header bar: 30 pixels high, where Cordial's Default is 46. The same as Default where your desktop draws the bar, because its height is your desktop's setting |
| Hidden | No title bar and no window controls. A tiled window keeps its tile, because hiding does not request fullscreen. |

- Entering and leaving fullscreen does not bring a hidden bar back.
- With no bar showing, whether Hidden or fullscreen, the bottom row of the window turns black for as long as a text box or web page is open, and for a moment when the window changes. Without it some compositors treat the window as hidden behind the game and the text-box editor never appears. The rest of the time the game covers the whole window. Why: [ADR-056](adr/ADR-056-the-host-window-keeps-one-pixel-the-engine-does-not-cover.md).
- With the bar hidden, use your desktop's window shortcuts to move or close the game, and the Cordial launcher to change this setting.
- A direct `cordial-run` launch takes `CORDIAL_TITLE_BAR=hidden` for the same mode.
- To keep Cordial's header bar on KDE Plasma or sway, start Cordial with `CORDIAL_SERVER_DECORATIONS=off`.
- Where your desktop draws the bar, web pages Roblox opens inside Cordial appear in a window of their own.
- On Hyprland, choose Hidden for a game window with no bar, like other windows there, or Compact for a small one. Cordial 0.36.2 showed no bar whichever you chose.
- On sway, Hidden does not remove sway's own bar from a tiled window. Use sway's `border` setting for that.
- On KDE Plasma, a game started with Hidden can be resized by its edges. One switched to Hidden while running cannot until you start it again, and one started with Hidden shows Cordial's header bar if you switch it back.

Only the game window does this. The launcher keeps its header bar, which holds its buttons. Why: [ADR-074](adr/ADR-074-the-compositor-draws-the-game-windows-title-bar.md).

> [!NOTE]
> This applies only to Wayland game windows. The X11 runtime uses a native window with no Cordial title bar, so the setting does nothing there.

Changing the bar resizes the canvas, which reaches the engine as an ordinary window resize. Why: [ADR-044](adr/ADR-044-settings-reach-a-running-game.md#title-bar).

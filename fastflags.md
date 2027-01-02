---
title: "Changing FastFlags"
description: "Set Roblox FastFlags in Cordial, see which layer wins, and find the flags and keys Cordial itself reads."
icon: "flag"
---
FastFlags are Roblox's internal tuning switches. Cordial lets you override any of them, per profile, from a file or from **Settings → FastFlags**.

## Set a flag

<Steps>
<Step title="Open the editor">


**Settings → FastFlags** is a text editor for your profile's `flags.json`. Paste a list, or type one, and press **Apply**.


</Step>
<Step title="Write a flat object">


```json
{
  "FFlagDebugDisplayFPS": false,
  "FIntTaskSchedulerAutoThreadLimit": 8,
  "FFlagDebugGraphicsDisableVulkan": false
}
```

Values can be booleans, numbers or strings. Roblox stores them all as strings and Cordial converts. The format is Bloxstrap's, so a list from a video or a Discord message pastes in as it is.

While the text is not valid JSON, or a value is something else such as `null` or a list, **Apply** is off and the message under the box names the line.


</Step>
<Step title="Start Roblox again">


A `DF` flag also reaches a game that is already running, the others apply the next time you press Play; see [When a change takes effect](#when-a-change-takes-effect).


</Step>
</Steps>

To edit the file yourself, it is one file per profile:

<Tabs>
<Tab title="Native install">


```text
~/.local/share/cordial/profiles/<profile>/flags.json
```


</Tab>
<Tab title="Flatpak">


```text
~/.var/app/io.github.luohoa97.Cordial/data/cordial/profiles/<profile>/flags.json
```

`INFERRED` from how Flatpak remaps `XDG_DATA_HOME`; not checked against an installed package. The editor prints the real path under the text box.


</Tab>
</Tabs>

`CORDIAL_FLAGS` points the client at another file. It makes one file serve every profile, so it is for experiments.

<Warning>

A name Roblox does not know is accepted and ignored, silently. **Settings → FastFlags** lists, under the box, the names it finds neither in your Roblox build nor in Roblox's own settings. Check their spelling. It only warns, and saving works as usual.

</Warning>

No warning is not proof that a flag works. Nothing is checked before Roblox has been started once, or for Cordial (rosemary), and a flag Roblox's scripts define but its settings never set may be listed although it works (`INFERRED`).

Hundreds of engine flags carry a version number at the end of the name, and an override without the number is ignored without a warning. On Roblox 2.749.0.1427, `FFlagGraphicsVulkanExtendedDynamicState: false` changed nothing and `FFlagGraphicsVulkanExtendedDynamicState2: false` did. So look the name up in `~/.cache/cordial/enginesettings.json`, the copy of Roblox's settings that Cordial keeps (in a Flatpak, under `~/.var/app/io.github.luohoa97.Cordial/cache/cordial/`, `INFERRED`). If it lists the name with a number, use that one, even when the name without it is listed too, as both are in this example.

To choose a graphics backend, use **Settings → Graphics → Renderer**, not a flag. Cordial decides that before the engine starts.

## Switch a flag off and keep it

Under the editor, **Your flags** lists each flag with a switch. Off means Roblox does not get it and Cordial keeps its value, in `flags-off.json` beside `flags.json`. A switch is saved at once.

- While the box has changes you have not applied, the switches are greyed out. Press **Apply** first.
- **Clear all** empties only the box. Switched-off flags stay.
- A flag typed back into the box is on again.
- In a game that is running, switching a `DF` flag off brings back Roblox's own value if Roblox's settings have one. Otherwise the game may keep yours until you restart (`INFERRED`).

Some rows also say what a flag does or costs, and when a change applies. Only flags this project has documented or tested have that, so a row with just a value tells you nothing either way.

## Save and share presets

A preset is a named copy of the flags that are on, shared by all your profiles. Open **Settings → FastFlags → Presets…**.

- **Save current flags…** makes one.
- **Apply…** asks which way. **Merge** keeps your flags, and the preset wins where both set one. **Replace** removes your flags that are on and uses only the preset's. Switched-off flags are kept either way, and one the preset sets is on again.
- To share a preset, send its file. The other person reads it with **Import…**, or puts it in their own preset folder.

The files are in `~/.config/cordial/flag-presets/`, or in a Flatpak `~/.var/app/io.github.luohoa97.Cordial/config/cordial/flag-presets/` (`INFERRED`).

## When a change takes effect

| Flag family | When it is read |
|---|---|
| `FFlag`, `FInt`, `FString` | Once, at startup. Relaunch to change them. |
| `DFFlag`, `DFInt`, `DFString` | At startup, and again while the game runs: within a second or two of saving the file, and Roblox re-fetches its settings about every two minutes and Cordial hands the engine your overrides again straight after. |

A plugin loaded part-way through a session cannot change a startup flag, whatever it writes.

Cordial puts your overrides back after each Roblox refresh, whatever the family. `CORDIAL_LOG=flags=debug` logs a `re-applied` line each time, with what it cost. Two limits:

- The first couple of seconds, before the engine's first fetch, are not covered.
- It re-sends the cached copy of Roblox's document, so a flag Roblox changed during your session goes back to its older value, as at launch.

`CORDIAL_NO_FLAG_REDELIVERY=1` in the client's environment turns the re-apply off. It exists to confirm that a flag reverts without it.

Why: [ADR-051](/adr/ADR-051-overrides-are-reapplied-after-the-engines-refresh).

## Which layer wins

Flags come from several sources and each owns its own file. From lowest precedence to highest:

| Layer | Source | Notes |
|---|---|---|
| Roblox's settings | The client-settings document from Roblox | The base everything else is merged into. |
| Cordial's default | Built in | Only `FFlagUserLaunchedWithBloxstrap`, see the table below. |
| Performance mode | `CORDIAL_PERFORMANCE`, set by hand | `throughput` and `latency` set thread-count flags. Unset, it sets none. |
| Plugins | `<plugin>/flags.json`, alphabetical | A plugin switched off contributes nothing. |
| Display refresh | Built in | Sets `DFIntTaskSchedulerTargetFps` to your monitor's rate when it is above 60 Hz, and to 60 after you leave such a monitor. A plugin or your flags beat it. |
| Your flags | `<profile>/flags.json` | Always wins. |

A plugin never writes to your file. Removing a plugin removes its flags, and when two layers set the same flag the log names both, without the values:

```text
INFO flags: FIntTaskSchedulerAutoThreadLimit is set by user, over plugin:fps-tweaks, plugin:net-tuner
```

Two plugins that disagree are both named. The later one wins so the outcome is deterministic.

Your flags live in the profile, so a flag you set while testing on one account is not still set on the account you play. A file left at the old `~/.config/cordial/flags.json` is moved into the first profile that looks for one ([ADR-013](/adr/ADR-013-per-profile-configuration)). The layering itself: [ADR-005](/adr/ADR-005-flag-service).

## Flags and keys Cordial reads

Besides Roblox's own flags, these names mean something to Cordial. The `Cordial` ones are never sent to Roblox.

| Name | Values | What it does |
|---|---|---|
| `FFlagUserLaunchedWithBloxstrap` | `True` (default) | Tells games the launcher speaks BloxstrapRPC, which Discord presence needs. Set `"False"` to retract the claim; games can then tell they are not under a launcher that implements it. It is not an engine flag. That a game then answers yes is `INFERRED`. |
| `DFIntTaskSchedulerTargetFps` | whole number | The engine's own frame target. Cordial sets it to the rate of the monitor the window is on, above 60 Hz; your value here beats that. The **Frame rate** row sets it. |
| `CordialPresentMode` | `off`, `auto`, `mailbox`, `immediate`, `uncapped`, `fifo`, `fifo-relaxed` | Vulkan present mode. The **Frame pacing** row sets it. A mode the driver does not offer leaves the engine's own choice. |
| `CordialGraphicsBackend` | `automatic`, `vulkan`, `gles` | Which graphics backend to offer the engine. The **Renderer** row beats a plugin's request. |
| `CordialDeviceProfile` | `roblox-app` (default), `pc-windows-11`, `android-tablet`, `meta-quest` | Which device Cordial says it is. Takes effect at the next launch. `CORDIAL_DEVICE_PROFILE`, which the **Reported device** row sets for a choice other than Roblox app, wins over it, and a VR launch stays `meta-quest` whatever a flag layer says. |

`CORDIAL_PERFORMANCE` sets these flags, sized to your physical core count:

<Accordion title="What throughput and latency set">


`CORDIAL_PERFORMANCE=throughput`:

| Flag | Value |
|---|---|
| `FIntTaskSchedulerThreadMin` | `0` |
| `FIntTaskSchedulerAsyncTasksMinimumThreadCount` | physical cores, at most 3 |
| `FIntTaskSchedulerAutoThreadLimit` | physical cores |
| `FIntSmoothClusterTaskQueueMaxParallelTasks` | physical cores |
| `FIntOcclusionWorkerThreadCount` | half the physical cores, rounded up |
| `FFlagMovePrerenderV2` | `True` |
| `DFIntSimMidPhaseContactPipelineBatchSize` | `128` |

`CORDIAL_PERFORMANCE=latency` sets only `DFIntSimMidPhaseContactPipelineBatchSize` to `128` and `FIntTaskSchedulerThreadMin` to `0`.

None of these is measured on this project's hardware, which is why no Settings row offers them.


</Accordion>

## Raise the frame rate

**Settings → Graphics → Frame rate** sets how many frames a second Roblox aims for. Pick one of the usual limits, or **Custom…** to enter any number from 10 to 1000. **Automatic**, the default, follows your monitor's rate above 60 Hz, including when you move the window to another monitor or change the monitor's mode (tried on sway only, and on X11 a move is not noticed), unless Roblox's own setting saved a limit or a plugin such as FPS Flex sets a cap. A running game picks a change up within a few seconds, except to a limit above 240, which applies at the next launch. Going back to **Automatic** on a 60 Hz display takes up to two minutes, until Roblox next refreshes its own settings, unless the window has been on a faster monitor since launch.

If your monitor runs a variable refresh rate (FreeSync, G-Sync), pick the entry marked **for VRR** (`INFERRED` to help: not measured on such a screen). It sits just under the rate of the screen the Settings window is on, 171 on 180 Hz, so frames stay inside the screen's variable range. Automatic asks for the full rate, because Cordial cannot tell whether VRR is on. The entry saves a number, so pick it again after changing monitor. KDE can turn VRR on only for fullscreen windows, depending on its display setting.

The row saves `DFIntTaskSchedulerTargetFps` in this profile's flags, so it and the FastFlags editor always show the same number. A value of `30` held 30.0 presents a second with input flowing, against 59.9 with nothing set, on a 60 Hz output (measured 2026-12-21, signed out). Roblox's macOS client ignores it, so the row is greyed out for Cordial (rosemary) ([ADR-071](/adr/ADR-071-settings-apply-to-the-runtime-through-one-path)). A saved `CORDIAL_FRAME_RATE_LIMIT` or old `frame_rate_limit` setting is ignored.

Roblox ignores anything above 240 in that flag, so for a higher limit, up to 1000, Cordial sets Roblox's own frame rate setting at launch instead. Tried signed out only: 360 gave 356 frames a second and 1000 about 780. Automatic stops at 240 on a faster monitor, so pick a number there. Why: [ADR-095](https://github.com/luohoa97/cordial/blob/main/docs/adr/ADR-095-limits-above-240-go-through-robloxs-own-setting.md).

Cordial also turns on **Maximum Frame Rate** in Roblox's in-game settings, which Roblox hides on Android (`INFERRED`: not yet seen in a game). To use it, leave Cordial's **Frame rate** on **Automatic**: a number there, or from a plugin, wins over Roblox's own setting at launch. To hide it, set `FFlagGameBasicSettingsFramerateCap5` to `False` in the FastFlags editor.

Drawing being pinned to your display's refresh is a separate lever: **Settings → Graphics → Frame pacing**. On **Automatic**, the default, Cordial uses mailbox and the FPS Flex plugin may choose otherwise; any other choice beats the plugin. Frame pacing on FIFO caps you at your panel's rate whatever the target says, and applies at the next launch.

<Warning>

On a 60 Hz display, do not set a target above 60. On a 60 Hz output a cap of 90 presented about 31 frames a second and 240 about 36, against 57 to 60 with nothing set. That is one headless environment, and on a fast monitor the opposite holds: on a 240 Hz output with an NVIDIA GPU, `DFIntTaskSchedulerTargetFps=240` presented 216-232 frames a second against a flat 59.9 with the engine's own target (measured 2026-10-03).

</Warning>

## Even frames

When a game reaches its frame rate limit with time to spare, Cordial (android) holds frames that are ready early, for up to 4 ms, so they leave evenly spaced. It adds about 2 ms of delay at 60 fps. When your processor or graphics card is the limit, no frame is held. It does not remove freezes.

To turn it off, switch off **Settings → Graphics → Smooth Frames (frame spacing)**; it applies at the next launch. `CORDIAL_FRAME_SPACING`, if set, wins over the switch: `0` is off and a number from `1` to `8` holds frames for up to that many milliseconds all the time, which lowers the frame rate by up to 17% in games that do not reach the limit. It works with Vulkan only. Nobody has said yet whether they can see the difference. Why: [ADR-086](/adr/ADR-086-early-frames-can-be-held-for-an-even-beat).

## Import a list from another launcher

**Settings → FastFlags → Import…** reads a Bloxstrap or Fishstrap `ClientAppSettings.json`, or Sober's `config.json` (only its `fflags` object), and merges the flags into this profile's. From a terminal:

```bash
cordial --import-flags ClientAppSettings.json     # or - for standard input
cordial --import-flags --sober                    # finds Sober's own config
cordial --import-flags list.json --profile NAME --replace
```

Flags already set are kept unless the list sets them again. `--replace` starts from empty instead. Values are checked by prefix: `FFlag` takes `True` or `False`, `FInt` a whole number, and `FLog` anything, because a log channel takes either a number or a severity and Cordial cannot tell which one a channel wants. A name that ends in `_PlaceFilter`, `_UniverseFilter`, `_DataCenterFilter` or `_IXP` also takes anything, because its value is a list such as `True;<place ID>`.

An entry the check refuses is skipped and named, and the rest are imported. A name with no FastFlag prefix is imported and listed, so a typo shows. The Sober path outside the Flatpak (`~/.config/sober/config.json`) is `INFERRED`; only the Flatpak's has been seen.

## Log channels: use a severity name

A `FLog` or `DFLog` channel takes a bare number (`"6"`) or a severity name (`"Verbose"`, `"Warning,6"`), and a number given to a channel that wants a name does not fail: the channel goes silent, so an empty log is not evidence the channel is quiet. **When you do not know which a channel takes, write `"Verbose"`.** Across 177 channels the engine logged under it in a signed-out launch of 2.738.0.1397, every one kept logging with it, and 66 of them (`FLogNativeDM` among them) went quiet when given a bare number.

Look a channel up in [`docs/analysis/flog-channel-shapes.tsv`](https://github.com/luohoa97/cordial/blob/main/docs/analysis/flog-channel-shapes.tsv): `either` kept logging under both, `severity-only` went quiet under a number, and `unscored` is the 644 the landing page never reached, which tells you nothing. When an override in your `flags.json` gives a number to a channel known to need a name, the client log says so at launch (`flags: FLogNativeDM="100" is a bare number, ...`). Channels with no evidence are not warned about.

`python3 tools/flog_channel_shapes.py` prints the shape Roblox's own settings use for the channels they set (139 in the settings fetched on 2026-10-15). Five of them are given a number there and still went quiet under one, so that document is a hint and not the rule. To repeat the measurement on a new build, `tools/flog_channel_survey.py` documents the three launches it takes.

## If the interface looks coarse

On Wayland there is nothing to set: Cordial renders at your display's scale, fractional ones included, and Roblox's interface stays the same size.

<Note>

A HiDPI display means more pixels to draw: four times as many at 200% (about three times for the 3D world), about 1.6 times at 125%. If games run slower than you would like, lower **Settings → Graphics → Render scale** ([Render scale](/settings#render-scale)). It helps when your graphics card is the limit.

</Note>

`CORDIAL_RENDER_SCALE` does the same for Cordial started from a terminal. `75%` is a share of your screen's scale, like the setting. A bare number is pixels per logical pixel whatever the screen, so `1` on a 200% screen is half its resolution. The setting beats it, except at 100%.

Roblox reads the interface size once, at launch, so Cordial keeps drawing at that display's scale. If you drag the window to a display with a different scale, sizes stay the same but the picture may look soft until you restart Cordial there. **INFERRED:** not tried on two monitors.

On X11 Cordial follows the scale your desktop publishes as `Xft.dpi`, where 96 is 100% and 192 is 200%. To see yours, run `xrdb -query | grep Xft.dpi`. If your desktop sets none, add `Xft.dpi: 192` to `~/.Xresources`, run `xrdb -merge ~/.Xresources` and restart Cordial. X11 has one scale for all monitors.

If you use X11 programs on a Wayland desktop that enlarges them itself, `Xft.dpi` stays at 96 and the game is blurry. Run Cordial on Wayland there.

`CORDIAL_DPI_SCALE` overrides the interface size on both. On its own it makes the interface larger, not sharper.

## If edges look jagged

Roblox smooths edges with 4x MSAA at graphics quality 10 already, and not at 8. `FIntDebugForceMSAASamples` set to `4` in the FastFlags editor turns it on at 8 too. It needs more of the graphics card; how much, and how much better it looks, is not measured.

# Cordial (rosemary) against Cordial (android): parity audit

Audited at `cfae83f` (`feat/rosemary-runtime`, PR 177). Read-only, from code and ADRs;
nothing here was run against a real Rosemary or Roblox. Items marked `INFERRED` were
not measured. Anchors checked by hand: `window.rs:1616` (`join.clear()` in
`start_rosemary`), no `live::register` in that function, and `packaging/` holding only
`runtimes/rosemary/runtime.json`.

## What Rosemary is today

`spawn_rosemary` (`launch.rs:759`) starts `cordial-rosemary`, which runs
`rosemary run <app>` and supervises it. The `cordial.runtime/1` server exists
(`cordial-runtime-core`), but **the shell never connects to it on this path**: no
`live::register`, no `launched_with`, no events, no settings. Rosemary opens its own
top-level window. Every Cordial feature below that lives in the Android runtime is
inert, and most shell rows are neither gated off nor labelled.

Status key: works / partial / missing / N/A. Track key: **L** laptop thread
(install, Play, FastFlags, perf, pre-warm), **W** window thread (libadwaita window,
titlebar, web view), **S** session track (PR 182, ADR-067), **NEW** proposed.

## Feature table

| Feature | Android | Rosemary | Evidence | Track |
|---|---|---|---|---|
| Install / download / verify client | APK, ADR-015/054 | works | `cordial-update::mac`, `mac_versions.rs`; signature chain verified live (PR 177 notes) | L |
| Versions page | per-runtime builds | partial | macOS group exists; only the current build downloadable (DeployHistory hides old keys); `kept().last()` picks the build, no pin; Android pin rows still shown and irrelevant | L |
| Runtime picker | n/a | works | Settings "Game runtime", gated on `rosemary_launchable()` | L |
| Play | works | partial | routes to `start_rosemary`; missing rosemary only surfaces as exit 3; Roblox 0.751 crashes on a missing Metal selector under Rosemary v0.5.0 | L |
| Play in VR | ADR-053 | partial (wrong) | VR check precedes the Rosemary branch (`window.rs:1198`), so the picker is silently ignored | L (gate it) |
| Packaging | all formats | missing | nothing installs `cordial-rosemary` except the manifest | L |
| FastFlags (flags.json, resolver, provenance) | ADR-005/013 | missing | no `flags.apply`; nothing writes `ClientAppSettings.json` (macOS path INFERRED, `macos-runtime.md`) | L (file write at launch) |
| Flag re-apply | ADR-051 | missing / may be N/A | depends on whether macOS engine refreshes flags; unmeasured | L |
| FPS unlock / frame limit | `frame_rate_limit` via flags | missing | key declared unsupported; needs FastFlag delivery first, plus the ~30 fps vs 60 perf gap | L |
| Perf, shader pre-warm | ETC2, frame pacing | missing | Rosemary ~30 fps vs Android 60 (project notes) | L |
| Deep links / join flow | `deeplink.rs`, `game_launch.rs` | missing | `join.clear()` drops the link; `spawn_rosemary` has no URL parameter | L (pass URL to the client) |
| Browser account routing | ADR-035 | missing | bypassed on this path; user signs in inside the macOS client | L |
| Profiles / lock / per-profile data | ADR-012 | partial | lock honoured, per-profile prefix `<profile>/rosemary/prefix` | L |
| Accounts / cookies / saved sign-in | `cookies.rs`, secrets | missing | no cookies carried; separate sign-in per prefix | NEW (decide whether feasible) |
| Presence / Discord / BloxstrapRPC | `plugin_host.rs`, `game_log.rs` | missing | Rosemary publishes no events; handshake still advertises `events.*`, against `runtime-spec.md:95` | S |
| Plugins, hot-swap, assets overlays | ADR-003/038/010 | missing | no `CORDIAL_UNPACKED_PLUGINS`; plugins see only shell `client.launch`/`shutdown`; overlays do nothing (ADR-001 limits these anyway) | S |
| cordial-session wrapper | ADR-067 | missing | PR 182: launcher does not start a session yet | S |
| Game log watcher, close on leave | `game_log.rs` | missing | needs Rosemary's stdout/log parsed into events | S |
| Live settings (10 keys) | ADR-044 | missing | all 10 declared unsupported; no UI labelling | S + L |
| "Unsupported on this runtime" UI | runtime-spec decision 5 | missing | rows silently save and ignore | NEW (small) |
| Window: libadwaita, embedding | ADR-011/056 | missing | separate Rosemary window; `ROSEMARY_DECORATIONS` unset because libdecor GTK3 vs WebKit GTK4 crashes | W |
| Titlebar modes / title | ADR-044 | missing | `title_bar` unsupported; no `Cordial <version>` title | W |
| Fullscreen / window state | per profile | missing | not applied | W |
| Web view dialog | shell `webview.rs` | missing | Android path only; the engine protocol is the Android JNI one | W (needs Rosemary-side hook, unmeasured) |
| Sign-in challenge windows | ADR-063 | N/A for now | the macOS client handles its own | W |
| Text input editor | ADR-062 | N/A / unknown | macOS client draws its own text path; unmeasured | NEW (measure) |
| Pointer lock, mouse accel | ADR-060 | missing / unknown | depends on the Rosemary window; `pointer_acceleration` unsupported | W |
| Gamepad | ADR-064 | unknown | `gamepad` unsupported; whatever Rosemary/Wine does | NEW (measure) |
| Audio device picker | ADR-023 | missing | `audio_output`/`audio_input` unsupported; Rosemary audio route unmeasured | NEW (measure) |
| GameMode | `gamemode.rs` | missing | shell could request it for the child pid without runtime help | L |
| MangoHud / vkBasalt / gamescope | `launch.rs:584-630` | missing | env set only on the Android spawn; Rosemary's graphics stack unmeasured | L |
| Recording (F9) | ADR-059 | missing | swapchain read is Android-only; needs a compositor-side route | NEW |
| VR | ADR-053 | N/A | Android-only by design | none |
| MCP control surface | ADR-019 | missing | `devctl.rs` is Android-only; screenshots read Cordial's own swapchain, so Rosemary's window has none | NEW (needs window thread first) |
| Crash page | `crash.rs` | works | used, with command line and tail | none |
| Exit record | `last-exit.json` via session | partial | shell sees the exit status only; richer record arrives with PR 182 | S |
| Freeze recovery, startup watch | #92 | missing | comment at `window.rs:1593` | L |
| Notifications | plugin-only | N/A | the launcher raises none on either runtime | none |
| `--diagnostics`, `--doctor` | works | missing | no Rosemary checks (rosemary on PATH, prefix, Darwin base) | L |

## Top gaps by user impact

1. **Joining a game from a link or the browser.** The link is dropped on the floor. For most players this is the way in.
2. **FastFlags and the fps cap.** The editor accepts input and does nothing, and the cap is half the performance story.
3. **Window integration** (titlebar, fullscreen, embedding, web view). Rosemary is a stray window outside the launcher.
4. **Silent no-ops everywhere.** Rows that save and ignore are worse than missing ones; ADR-066 promises "it does not pretend".
5. **Not installable.** Packaging does not ship the binary; Play in VR ignores the picker.
6. **Plugins, presence and the exit record**, which wait on PR 182 plus an event source from Rosemary.

## Proposed new tracks

- **Honest-UI** (small, shell only): label every unsupported row on Rosemary, stop advertising events, gate VR, hide Android pin rows. Can land independently.
- **Measurement spike**: gamepad, text input, audio route, pointer lock and web sign-in, on a real Rosemary window. None of these have evidence either way.
- **Rosemary events**: parse Rosemary's output into `game.joined` / `engine.version` so PR 182 has something to map.
- **Recording and MCP** wait on the window thread: both read Cordial's own swapchain, which Rosemary does not use.

## Stale documents found

- ADR-066 still says the picker is not built; it is (`settings.rs:226`). Its "declares no settings" wording disagrees with the code, which declares all ten as unsupported.
- `rosemary-shell-handoff.md` items 1 to 4 are built (`50d63ef`); the doc still reads as a spec.
- `cordial-update/src/mac/mod.rs:8` says the signature check is incomplete; ADR-066 says it is complete.
- ADR-050 and ADR-039 are partly overtaken by ADR-066 without saying so.
- PR 145 also claims ADR-066; the numbers will collide.
- HANDOFF, TASKS, CHANGELOG and README never mention Rosemary.

## UI flows: shared, duplicated or missing

Read from `origin/feat/rosemary-runtime` (`window.rs`, `launch.rs` and the pages
named). Line numbers are window.rs unless a file is given. Checked by hand:
`starting_dialog_with` is called only from `start_attempt` (1366) and never from
`start_rosemary` (1599), and `live::register` is likewise absent from it.

**Shared** means Rosemary runs the same code, **duplicated** a near-copy that has
drifted, **lacks** nothing reaches it. The fix column names the smallest change;
none is made here, because the laptop thread owns `cordial-shell`.

| Flow | Anchor | Status | Fix |
|---|---|---|---|
| **"Starting Roblox" window** | `starting_dialog_with` 141; Android 1366, closed by a 3 s timer (`EARLY_EXIT_CHECK`) or at child exit | **lacks** | The reported complaint. Nothing is shown between Play and Rosemary's own window. It is not driven by events on Android either (a timer and the child watch), so parity needs no runtime signal: call it from `start_rosemary` and close it in the child watch |
| Root and multi-instance warnings | `activate_roblox` 1010-1055 | shared | none |
| Profile lock dialog | `profile::acquire`, `Outcome::ProfileBusy`, `profile_busy` | shared | none |
| "Could not start" alert | `launch_now_tracked` 1115 | shared | none |
| No build: instructions page with retry | 1129, `instructions.rs` | **lacks** | Rosemary returns `Failed` with text, so only an alert; `--play` exits 1 not 4. Return `NoBuild` with a macOS variant that offers the download |
| Join link and banner | 1332 vs `join.clear()` | **lacks** (silently) | PR 186 passes the link; the banner and `matched_store_if_current` are still not wired |
| Crash page | `crash::present`; child watch 1630 | **duplicated** | Rosemary's watch lacks the `cli::playing()` branch (a headless `--play` crash presents a hidden window instead of printing and exiting), `live::unregister`, and dialog closing. One shared watch with a runtime parameter fixes all three |
| Game running (hold, last-exit close) | `LaunchLifecycle`, `exit_presentation` | shared | none |
| Live settings and "Running now" | `live::register` 1360 | **lacks** | Never registered, so the session directory is never connected or cleaned up. Register and unregister in `start_rosemary` |
| Freeze recovery | `freeze_recovery.rs`, reads the Android engine log | lacks, deliberately | Needs an event source first |
| Startup watch, X11 notice, chooser, network gate | `startup_watch.rs`, `x11_notice.rs`, `chooser.rs` | shared | none |
| Version page, Android builds | `roblox_versions.rs` | Android-only content | Pin rows should say they do not apply to Rosemary |
| Version page, macOS group | `mac_versions.rs` | Rosemary-only, works | Hidden unless `rosemary` is found |
| Download progress meter | `download_progress.rs` | shared | none |
| Header-bar update button, Updates | `updater.rs` | Android-only | optional: offer a newer macOS build via `mac::latest_player` |
| Profile switcher pin caption | `profile_switcher.rs:316` | misleading | hide while Rosemary is selected |
| Settings: Roblox build, FastFlags, graphics, renderer, controllers, audio, title bar, recording | `settings.rs` | Android-only, still shown | PR 187 adds one notice; per-row dimming still to do |
| Settings: Plugins | `settings.rs` | shell UI shared, host Android-only | PR 182 |
| Settings: VR | `vr.rs`, ADR-053 | Android-only by design | `Mode::Vr` precedes the Rosemary branch, so it still launches the Android Quest build |
| Doctor, report, diagnostics | `doctor_run.rs`, `report.rs` | doctor lacked Rosemary | PR 190; the report already carries the client tail |
| Build record ("last ran") | `record_last_roblox_version` 1346 | lacks | optional |
| `--run` / `CORDIAL_SHELL_RUN_SECONDS` | `run_seconds_override` | lacks | not passed by `spawn_rosemary` |

### Order that makes Rosemary share the Android launch path

1. Starting window (the visible complaint), then one shared child watch.
2. `live::register` and `unregister`, so the session directory is connected.
3. Link and account handoff (PR 186 plus the banner).
4. `NoBuild` into a macOS instructions page.
5. Dim or hide the Android-only settings and the pin caption.

Steps 1 to 4 are edits to `start_rosemary` and `launch_now_tracked`, none of
which needs Rosemary measurements. Nothing in this section was compiled or run.

### How runtimes are discovered

They are not. `try_launch_tracked` branches on `game_runtime == Some("rosemary")`
and anything else is Android; the picker is a fixed two-item list; `runtime.json`
is read by nothing in the shell. A third runtime needs a new branch, a
`spawn_x` and a settings item (ADR-052's discovery is still unbuilt).

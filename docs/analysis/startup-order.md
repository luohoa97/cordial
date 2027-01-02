# The order `cordial-run` starts in

`crates/cordial-runtime/src/bin/cordial-run/main.rs` lists the phases and
`activity.rs` the calls that bring Roblox up. Most of them have to be where they
are, and the compiler cannot see a wrong order. Read this before moving one.

## The steps

| Step | Needs | What breaks if it moves |
|---|---|---|
| **Early** (`early.rs`) | | |
| Logging | nothing | Lines before it are lost |
| Post gate timestamp | no engine log yet | The gate reads an old engine log as this launch's (ADR-065) |
| `vk_require_etc2` | one thread | Later is a `setenv` race |
| `--vulkan-probe`, then exit | no profile claimed | The child is refused the profile its parent holds |
| Crash handler | after the probe | The probe's driver crash is its parent's to report |
| Stop signals | as early as can be | A `SIGTERM` before it is not logged with its sender |
| GTK locale | one thread | A `setenv` race |
| `--headless` re-exec | arguments not parsed | The profile is latched outside the nested compositor |
| Arguments (exit 2) | the above | Nothing may read `profile::active()` before `--profile` latches it |
| **Host** (`host.rs`) | | |
| Profile lock (exit 3) | the profile's name | Two clients write to one profile (ADR-012) |
| Build lock (exit 4) | `--lib-dir` | The build can be deleted under the client. Unpacking also needs the path it records |
| Network gate (exit 1) | the profile | Anything on the network before it ignores the setting |
| GTK renderer probe | | Too late, and GTK picks a renderer without the answer |
| `/system` | | Roblox throws on a missing font |
| APK, assets, overlays | the build lock | An overlay after a texture is loaded does nothing (ADR-010) |
| Quest storage move | the profile lock, no engine storage open | Moves files in use |
| Run directory | assets unpacked, for the CA link | Before the APK, a relative `--apk` no longer resolves |
| `--check-overlays`, `--read-asset` | the APK | |
| Identity | the profile | Late, `StartAppParams` has copied "signed out" |
| Accessibility, GameMode | | Late, the engine has already asked, or has already compiled its shaders |
| **Engine** (`link.rs`) | | |
| Symbol table, GL probes | | The probes use the table without the linker |
| Old CPU handler | before engine code | An instruction the CPU lacks kills the client |
| Linker, libraries, `dlopen` | the table | |
| Record the build as loaded | a successful `dlopen` | A build that crashes is offered as working |
| `JNI_OnLoad` | constructors run | |
| **Activity** (`activity.rs`) | | |
| Directories, looper | | No looper, and `initializeNativeCode` returns 0 |
| Base URL, files, cache | the CA link | Late, `appStorage.json` is overwritten and `RbxStorage` never comes up |
| `bootstrapTheApp` | before `initializeNativeCode` | The flags verdict is "failed" |
| Night mode, window | before `initializeNativeCode` | The engine has already read theme and density |
| `initializeNativeCode` | all of the above | |
| Wait for the settings | | The natives below abort: "Can't initialize the TaskScheduler before flags have been loaded" |
| Directory tree, version, device, storage, cookies, init params | the wait | Late cookies: a `Set-Cookie` is never heard of |
| Settings and flags | only if the bootstrap did not run | Twice registers a second flag provider |
| Input natives, activity lifecycle | | The game thread holds a null JNIEnv |
| Globals | before the bridge | `StartLuaAppDM` crashes on a null JNIEnv |
| **App bridge** (`app_bridge.rs`) | | |
| Bridge init | the globals | |
| Cookies, user id, deep link | the bridge | Earlier the natives return and do nothing; later the app has already asked |
| `StartLuaAppDM`, scheduler, `StartApp` | the above | The order in `docs/traces/` |
| **Running** (`late_post.rs`, `session.rs`) | | |
| Surface handed over | `StartApp` | |
| Late settings post, own thread | the engine's first render step | The startup freeze (ADR-065, ADR-076) |
| Plugins, then core events | | An event published first reaches nobody |
| Message bus subscriptions, web window | the bridge | |
| Pump | all of the above | Holding its thread for 330 ms or more has stalled the client |
| **Shutdown** (`shutdown.rs`) | | |
| Reports, `client.shutdown`, flush | plugins alive | `_exit` wins the race |
| GameMode off, `_exit` | both locks still held | A return runs the engine's destructors, which crash |

Exit codes: 0, 1 for a failed step, 2 for arguments or `--headless`, 3 for a
profile in use, 4 for a build being removed, 5 for no window.

`CORDIAL_ENGINE_VERSION` is set in the activity phase, when the engine already
has threads. The binary's other changes to the environment come before the engine
is loaded.

## Findings with no other home

**The asset folder is `content`, not the directory it is unpacked to.** The
engine logs `setAssetFolder .../app_assets/content` and `setExtraAssetFolder
.../app_assets/ExtraContent` on Android and resolves `android/`, `ssl/` and
`fonts/` relative to the parent. Given the unpack root it threw
`boost::filesystem::canonical: No such file or directory: ".../cordial/android"`,
which ended `SingleSurfaceApp` initialisation before `setStage: (stage:Native)`;
`initializeLuaAppWithLoggedInUser` then ran at `(stage:None)` and dereferenced a
controller that was never built.

**`UpdateSurface...WithPlatformParams`.** Sober made 87 `JNIAppBridge` calls in a
session where Cordial made 3, and these two were among the missing ones. They
were added as an experiment on disconnect reason 304, sixty-one seconds into a
join. Whether they had anything to do with it is not established.

**Delivering the settings again before the late post changes nothing.** Sober's
`flagLoaded` comes from the app handing the settings over and Cordial's from the
engine fetching them itself. With `CORDIAL_LATE_SETTINGS_TOO=1`, against a control
without it, storage was absent either way, so the two routes were not what
distinguished Sober.

**The early post costs `IxpStorageManager`.** Same binary, arms interleaved in one
session: without the early `nativePostClientSettingsLoadedInitialization3` the
subsystem wrote its `ixp_cache_random_id` in 10 runs of 10, with it in 0 of 50.
Both arms reached `app ready: Landing` with a 45,056-byte `rbx-storage.db`.

**`StartAppWithParams` before `StartLuaAppDM`** let the engine's own `Main` thread
get further before a crash since fixed, which is not evidence for that order: the
Android capture has `StartLuaAppDM` first.

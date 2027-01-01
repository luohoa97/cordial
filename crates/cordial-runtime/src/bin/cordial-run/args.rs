//! The command line: what `cordial-run` accepts and what each option sets.

pub(crate) struct Options {
    pub(crate) lib_dir: String,
    pub(crate) library: String,
    pub(crate) apk: Option<String>,
    /// The `--profile` name. `parse` latches the directory at once, and the lock is
    /// taken by name (`Held::take`).
    pub(crate) profile: Option<String>,
    pub(crate) read_asset: Option<String>,
    pub(crate) check_overlays: bool,
    pub(crate) client_settings: Option<String>,
    pub(crate) flag_overrides: Option<String>,
    pub(crate) gl_probe: bool,
    pub(crate) window_seconds: Option<u64>,
    pub(crate) game_activity: bool,
    pub(crate) app_bridge: bool,
    pub(crate) join_url: Option<cordial_runtime::deeplink::JoinUrl>,
    pub(crate) run_seconds: u64,
    pub(crate) host_libc: bool,
    pub(crate) jni_onload: bool,
    pub(crate) dump_classes: Option<String>,
    pub(crate) verbose: bool,
    pub(crate) guest_arm64: bool,
}

pub(crate) const USAGE: &str = "\
usage: cordial-load --lib-dir <dir> [options]

  --lib-dir <dir>   directory holding the APK's lib/<abi>/ objects
  --library <name>  object to load (default: libroblox.so)
  --apk <path>      APK to serve assets from; without it AAssetManager_open fails
  --read-asset <p>  read one asset through the AAsset API and report its size
  --check-overlays  report which overlay files match nothing in this build, then exit
  --client-settings <f>  newline-free list of flag names to pre-cache.
                    NOT the ClientSettings document — the engine loads values itself
  --flag-overrides <f>  JSON passed to nativePreloadFlagOverrides. DIAGNOSTIC
                    ONLY: that native does nothing observable despite its name,
                    tested with several document shapes. To actually set a flag,
                    use ~/.config/cordial/flags.json (see CONTRIBUTING.md)
  --gl-probe        bring up GLES2 through the symbol table and read a pixel back
  --window <secs>   GL PROBE ONLY: open a window and draw a gradient for <secs>.
                    This is Cordial's own test pattern, not Roblox rendering.
  --profile <name>  which profile's storage, flags and plugin grants to run
                    against; the one named default when this is not given.
                    One client at a time per profile, held by a lock for the
                    life of the process (ADR-012); a second is refused rather
                    than allowed to write over the first one's Roblox storage
  --headless        run inside a nested `cage` compositor, so no window appears
                    on this session and nothing takes focus. For agents and CI.
                    Re-execs, because the compositor has to be the parent. Fails
                    rather than falling back to a visible window if cage is
                    missing. Pair with CORDIAL_DEV_CONTROL=1 or nothing can see
                    the client at all
  --host-libc       also resolve libc from the host (ABI-unsafe; diagnostic only)
  --jni-onload      stand up a JavaVM and call JNI_OnLoad
  --game-activity   implies --jni-onload; bring Roblox up and hand it a surface
  --app-bridge      implies --game-activity, for a build with no GameActivity
                    (the Quest build exports no initializeNativeCode). Runs the
                    same bring-up with Cordial delivering the settings itself,
                    as ActivityNativeMain's Java does, and the surface through
                    the app bridge alone
  --join-url <url>  a roblox-player:// or roblox:// link from a browser click,
                    handed to the engine during bring-up. Rejected unless it is
                    one of those two schemes, printable ASCII, and under 2 kB.
                    A roblox-player: link in the desktop launcher's format is
                    rewritten into the roblox:// form this engine matches; its
                    one-time gameinfo ticket is dropped and never printed
  --run <secs>      how long to let Roblox run after handover (default 15).
                    0 means no timer: run until the window is closed or the
                    process is sent SIGTERM/SIGINT. Closing the window ends the
                    process either way — the timer is a backstop for headless
                    and scripted runs, not the way a session is meant to end
  --dump-classes <f>  implies --jni-onload; write the Java classes Roblox asked
                    for to <f> — the observed Phase 2 backlog (requires a build
                    with CORDIAL_JNI_DEBUG=1)
  --guest-arm64     link an arm64 libroblox.so (the Quest build) for the
                    dynarmic translator instead of loading an x86-64 one.
                    Runs its constructors under the translator, and with
                    --jni-onload its JNI_OnLoad (docs/vr/dynarmic-design.md,
                    M3), or with --app-bridge the whole bring-up (M4).
                    CORDIAL_GUEST_OMIT=<a,b> leaves those imports
                    unanswered
  -v, --verbose     list every symbol and how it resolved

env:
  CORDIAL_LOG=<filter>               what to log, in tracing's EnvFilter
                                     syntax; default info,engine=debug. A
                                     target at trace turns its trace on:
                                     input (or input::text, ::keys, ::mouse,
                                     ::wheel, ::touch, ::gamepad), audio,
                                     assets, bridge, clipboard, identity,
                                     local_storage, param_reads, presence,
                                     linker::paths, ::threads, ::dlopen,
                                     ::dlsym, ::props. See ADR-075
  MCPELAUNCHER_LINKER_VERBOSITY=<n>  bionic linker tracing (try 1 or 2)
  CORDIAL_STUB_ABORT=1               abort on the first unimplemented call
  CORDIAL_STUB_QUIET=1               do not report stub hits as they happen
  CORDIAL_TRACE=1                    log libc calls (WARNING: wraps variadic
                                     functions with fixed-arity ones, which is
                                     not ABI-safe — it changes behaviour)
  CORDIAL_ANDROID_TRACE=1            log Android API calls (safe; no variadics)
  CORDIAL_TIME_CTORS=1               time the constructors apart from linking
                                     (needs patches/0003)
  CORDIAL_GUEST_MONITOR=global       --guest-arm64: dynarmic's exact exclusive
                                     monitor instead of inline CAS (the default)
  CORDIAL_GUEST_PROFILE=1            --guest-arm64: report host-side time of
                                     guest-to-host calls
  CORDIAL_GUEST_CODE_CACHE_MIB=<n>   --guest-arm64: each Jit's code cache
  CORDIAL_GUEST_TLS_KEYS=host        --guest-arm64: pthread keys as host glibc
                                     keys behind stubs (a control; the default
                                     is bionic's key map read by guest code)
  CORDIAL_GUEST_UNSAFE_FP=nan,recip,fma
                                     --guest-arm64: dynarmic's inexact FP
                                     optimisations (off; measured no gain)
  CORDIAL_GUEST_THREADS=0            --guest-arm64: pthread_create fails with
                                     EAGAIN (a control)
  CORDIAL_GUEST_TRACE_THREADS=1      --guest-arm64: a line per guest thread
  CORDIAL_GUEST_TRACE_SVC=1          --guest-arm64 --jni-onload: every stub
                                     call from JNI_OnLoad on
  CORDIAL_MONITOR=<n>                open the window on the nth monitor (0 is
                                     the first), instead of the primary one
  CORDIAL_WINDOW_POS=<x>,<y>         explicit window position; wins over
                                     CORDIAL_MONITOR
  CORDIAL_FULLSCREEN=1               cover the chosen monitor and ask the
                                     window manager for fullscreen
  CORDIAL_COMPOSITOR_BYPASS=1        X11: set _NET_WM_BYPASS_COMPOSITOR
                                     while fullscreen (off by default)
  CORDIAL_RESOLUTION=<w>x<h>         window size before the display's scale is
                                     applied (default 1280x720);
                                     CORDIAL_FULLSCREEN overrides it
  CORDIAL_DPI_SCALE=<f>              UI density Roblox lays out against, in
                                     physical pixels per dp. Defaults to the
                                     Wayland output's scale, or on X11 to the
                                     desktop's Xft.dpi over 96
  CORDIAL_RENDER_SCALE=<f>|<n>%      Wayland: pixels rendered per logical
                                     pixel, or a percentage of the output's own
                                     scale, which is what Settings sends.
                                     Defaults to 100%; lower is cheaper and
                                     blurrier
  CORDIAL_PLATFORM_NAME=<name>       what Cordial answers when the engine asks
                                     which platform it is on. Defaults to the
                                     device profile's: Android for roblox-app (the
                                     default) and android-tablet, Windows for
                                     pc-windows-11;
                                     =Linux is the previous client. See
                                     docs/analysis/platform-identity.md
  CORDIAL_WHEEL_SCALE=<f>            scroll wheel detents per notch (default 1);
                                     negative inverts the direction
  CORDIAL_NO_POINTER_LOCK=1          never capture the pointer, whatever the
                                     engine or the mouse asks for. The control
                                     for the capture path; it still polls and
                                     traces the engine's own request, so a
                                     control run says what it would have done
  CORDIAL_NO_DRAG_LOCK=1             capture only when the engine asks, not
                                     while a right/middle button is held
  CORDIAL_NO_CLOSE_EXIT=1            closing the window does not end the
                                     process — the old behaviour, kept as the
                                     control for the close path. SIGTERM and
                                     --run are unaffected
  CORDIAL_NO_LEAVE_ON_CLOSE=1        do not leave a game before shutting down.
                                     The control: settings changed in the game
                                     are then lost
  CORDIAL_SIGNIN_PROBE=1             ask the engine whether login is Lua-rendered
  CORDIAL_DEEPLINK_PROBE=1           with --join-url, print the linking
                                     protocol's own message and field names,
                                     read out of the running engine
  CORDIAL_DEEPLINK_NO_TRANSLATE=1    hand a roblox-player:// desktop link to the
                                     engine as it arrived, instead of rewriting
                                     it into the roblox:// form the engine's own
                                     pattern matches. The control for the
                                     translation; the engine does not act on the
                                     untranslated link, which is the point
  CORDIAL_NO_VULKAN=1                make the host look like it has no Vulkan
                                     loader, forcing the GLES2/EGL fallback
                                     path Roblox uses when dlopen(libvulkan)
                                     fails
  CORDIAL_GPU=<vendor:device[@pci]>  show Roblox this graphics card alone, as
                                     Settings does: 10de:2882, with
                                     @0000:01:00.0 between two of one model
  CORDIAL_PRESENT_MODE=<m>           swapchain present mode: auto (the default;
                                     MAILBOX when the driver advertises it --
                                     responsive, and it costs power; 'fifo'
                                     saves the power and feels floatier),
                                     off (forward the engine's own choice, which
                                     is IMMEDIATE on 2.738 and was FIFO on the
                                     builds measured in August — the log line
                                     names it; this is the control for a frame
                                     rate measurement), or one of mailbox,
                                     immediate, uncapped, fifo, fifo-relaxed.
                                     'uncapped' means MAILBOX if the driver has
                                     it and IMMEDIATE otherwise. FIFO is the
                                     only mode the spec guarantees, so anything
                                     the driver does not advertise falls back to
                                     what the engine asked for. A plugin can ask
                                     for one through the CordialPresentMode flag
                                     key; this variable overrules it
  CORDIAL_GAMEMODE=0                 do not ask Feral GameMode to raise the CPU
                                     governor and priority for this process.
                                     On by default; a machine without gamemoded
                                     says so once and carries on
  CORDIAL_WORKER_NICE=<n>            lower Roblox's RBX Worker threads by n (0
                                     to 10) so Main gets a core first on a machine
                                     with few. Off by default: on two cores it
                                     traded fewer long freezes for more short
                                     hitches. Restart the client to undo it
  CORDIAL_NO_ZOOM_PACING=1           do not slow frames for a moment after a
                                     zoom. The control: with a high frame rate
                                     the avatar can then stay see-through
  CORDIAL_FRAME_SPACING=<ms>         hold every frame that is ready early for up
                                     to this long (0 to 8, and never over a
                                     quarter of a frame), so frames leave evenly
                                     spaced. Unset or auto: up to 4 ms, and only
                                     while the game has time to spare at its
                                     frame limit. 0: never. A number costs up to
                                     a sixth of the frame rate where the limit is
                                     not reached. Vulkan only. Settings, Graphics,
                                     Frame spacing off sends 0
  CORDIAL_COUNT_GL=1                 count eglCreateWindowSurface/MakeCurrent/
                                     SwapBuffers/glClear/Draw*/CompileShader
                                     calls and report them after --run
  CORDIAL_SWAP_TIMES=1               with CORDIAL_COUNT_GL=1, also print how
                                     long each real eglSwapBuffers call blocked
  CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1
                                     report ETC2 and ASTC as unsupported to
                                     vkGetPhysicalDeviceFormatProperties
                                     regardless of what the real driver says.
                                     A test-only substitute for hardware this
                                     project lacks — see docs/adr/ADR-042-
                                     texture-format-query-observability.md. Off
                                     by default; never changes what a shipped
                                     client tells the engine
  CORDIAL_NO_ETC_EMULATION=1         on a GPU without native ETC2 (NVIDIA), stop
                                     reporting ETC2/EAC and decoding it on the
                                     CPU; the engine then sees ETC1 0 ETC2 0.
                                     The control for docs/adr/ADR-049-etc2-is-
                                     emulated-where-the-driver-lacks-it.md
  CORDIAL_FORCE_ETC_EMULATION=1      decode ETC2/EAC on the CPU even where the
                                     driver has it natively, to compare native
                                     against decoded output on a machine without
                                     NVIDIA hardware. CORDIAL_NO_ETC_EMULATION
                                     wins if both are set. Same ADR
  CORDIAL_NO_ETC_BC=1                where ETC2 is decoded on the CPU, decode it
                                     to RGBA8 instead of re-encoding it as
                                     BC1/BC3, at 4 to 8 times the video memory.
                                     BC is the default below 7 GiB of video
                                     memory, and on a card that has run out of
                                     it before. Same ADR
  CORDIAL_FORCE_ETC_BC=1             re-encode as BC1/BC3 whatever the video
                                     memory, on AMD instead of the driver's own
                                     decoding; CORDIAL_NO_ETC_BC wins if both set
  CORDIAL_NO_GPU_ETC2=1             do not set vk_require_etc2=true for Mesa
                                     RADV GPU-side ETC2 compute decoding
  CORDIAL_KEEP_RELAXED_PRECISION=1   on NVIDIA driver 32.x (Nintendo Switch), pass
                                     shaders on unchanged instead of without the
                                     RelaxedPrecision marks that crash its
                                     compiler. The control for docs/adr/ADR-046-
                                     nvidia-is-gated-on-the-vendor-id.md
  CORDIAL_FORCE_GPU_VENDOR=0x10de[@550.163.01]
                                     behave as though the GPU were NVIDIA's (or
                                     as another vendor id) for the code that is
                                     gated on it, optionally with that driver
                                     version. Changes what Cordial decides and
                                     nothing the engine sees. A test-only
                                     substitute for hardware this project lacks;
                                     see docs/adr/ADR-046-nvidia-is-gated-on-
                                     the-vendor-id.md. Off by default
  CORDIAL_TEST_FAIL_PRESENT_MODES=N  on an NVIDIA-gated device, make the first N
                                     present-mode queries fail with
                                     VK_ERROR_UNKNOWN so the retry can be watched
                                     recovering. Test-only
";

pub(crate) fn parse() -> Result<Options, String> {
    let mut opt = Options {
        lib_dir: String::new(),
        library: "libroblox.so".into(),
        apk: None,
        profile: None,
        read_asset: None,
        check_overlays: false,
        client_settings: None,
        flag_overrides: None,
        gl_probe: false,
        window_seconds: None,
        game_activity: false,
        app_bridge: false,
        join_url: None,
        run_seconds: 15,
        host_libc: false,
        jni_onload: false,
        dump_classes: None,
        verbose: false,
        guest_arm64: false,
    };
    // Before anything can latch a profile. A no-op once the move ADR-012 describes
    // has been made.
    cordial_runtime::profile::migrate_legacy_layout();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lib-dir" => opt.lib_dir = args.next().ok_or("--lib-dir needs a value")?,
            "--library" => opt.library = args.next().ok_or("--library needs a value")?,
            "--apk" => opt.apk = Some(args.next().ok_or("--apk needs a path")?),
            // Resolved here because `profile::active()` latches on first use. The profile
            // is an argument and its settings are not: a setting on a command line cannot
            // change while the client runs (ADR-013).
            "--profile" => {
                let name = args.next().ok_or("--profile needs a name")?;
                let dir = cordial_runtime::profile::dir(&name)?;
                cordial_runtime::profile::set_active(dir)?;
                opt.profile = Some(name);
            }
            "--read-asset" => opt.read_asset = Some(args.next().ok_or("--read-asset needs a name")?),
            "--check-overlays" => opt.check_overlays = true,
            "--flag-overrides" => {
                let p = args.next().ok_or("--flag-overrides needs a path")?;
                opt.flag_overrides = Some(std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?);
            }
            "--client-settings" => opt.client_settings = Some(args.next().ok_or("--client-settings needs a path")?),
            "--gl-probe" => opt.gl_probe = true,
            "--window" => {
                let v = args.next().ok_or("--window needs a duration in seconds")?;
                opt.window_seconds = Some(v.parse().map_err(|_| "--window wants a number")?);
            }
            // Consumed by the re-exec in `early::enter_process`. Ignoring it here would put
            // a window on the screen of somebody who asked for none.
            "--headless" => {
                return Err("--headless should have been consumed before argument parsing; this \
                     is a bug in the re-exec, not in your command line"
                    .into())
            }
            "--host-libc" => opt.host_libc = true,
            "--jni-onload" => opt.jni_onload = true,
            "--run" => {
                let v = args.next().ok_or("--run needs a duration in seconds")?;
                opt.run_seconds = v.parse().map_err(|_| "--run wants a number")?;
            }
            "--game-activity" => {
                opt.jni_onload = true;
                opt.game_activity = true;
            }
            "--app-bridge" => {
                opt.jni_onload = true;
                opt.game_activity = true;
                opt.app_bridge = true;
            }
            // Validated here because this is the process boundary the URL crosses.
            "--join-url" => {
                let raw = args.next().ok_or("--join-url needs a URL")?;
                opt.join_url = Some(cordial_runtime::deeplink::validate(&raw)?);
                // Arms the join watchdog in `looper::pump`. A join started from inside the app
                // shell never comes through here, and is not watched.
                cordial_runtime::android::looper::note_join_requested();
            }
            "--dump-classes" => {
                if !cordial_native::jni::debug_enabled() {
                    return Err(
                        "--dump-classes requires a build with JNI_DEBUG; rebuild with `CORDIAL_JNI_DEBUG=1 cargo build`"
                            .into(),
                    );
                }
                opt.jni_onload = true;
                opt.dump_classes = Some(args.next().ok_or("--dump-classes needs a path")?);
            }
            "--guest-arm64" => opt.guest_arm64 = true,
            "-v" | "--verbose" => opt.verbose = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unrecognised argument: {other}")),
        }
    }
    if opt.lib_dir.is_empty() {
        return Err("--lib-dir is required".into());
    }
    if opt.guest_arm64 {
        // Refused before anything below changes the environment. Every package turns
        // `vr` on; a checkout's `cargo build` does not.
        if !cfg!(feature = "vr") {
            return Err("--guest-arm64: this build has no VR support; built without the `vr` feature".into());
        }
        // The Quest build keeps its engine storage apart from the phone
        // build's within the same profile, and shares the sign-in (ADR-053).
        cordial_runtime::profile::set_build(cordial_runtime::profile::Build::Quest);
        // The Quest build is a VR device's engine and runs here only behind
        // an OpenXR session; `InitParams.isVrDevice` says so (init_params.cpp).
        if std::env::var_os("CORDIAL_VR_DEVICE").is_none() {
            // SAFETY: the command line is read before any thread exists.
            unsafe { std::env::set_var("CORDIAL_VR_DEVICE", "1") };
        }
        // Presented as a headset too: with the PC identity's platform name beside
        // `isVrDevice`, games' `UserInputService.VREnabled` stayed false.
        // `CORDIAL_DEVICE_PROFILE=pc-windows-11` is the control.
        if std::env::var_os(cordial_runtime::flags::DEVICE_PROFILE_ENV).is_none() {
            // SAFETY: the command line is read before any thread exists.
            unsafe { std::env::set_var(cordial_runtime::flags::DEVICE_PROFILE_ENV, "meta-quest") };
        }
        if !cfg!(target_arch = "x86_64") {
            return Err("--guest-arm64 needs the x86-64 build: dynarmic has no arm64 host backend".into());
        }
        // Refused rather than ignored: the guest path has no GameActivity and no GL
        // probe to give them.
        if opt.gl_probe || opt.window_seconds.is_some() || (opt.game_activity && !opt.app_bridge) {
            return Err("--guest-arm64 runs the constructors and JNI_OnLoad, or with --app-bridge the \
                        bring-up after them; GameActivity and the GL probes are not translated"
                .into());
        }
    }
    Ok(opt)
}

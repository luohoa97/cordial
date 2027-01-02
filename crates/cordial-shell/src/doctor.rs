//! What on this machine will stop Roblox working, and what to do about it.
//! `diagnostics.rs` is the block for a bug report, free of judgement; this
//! reads the same machine for things known to break a launch.
//!
//! Adapted from DamnShabu/stacked's `doctor.rs` (GPL-3.0-or-later), which
//! supplied the structure and most of the file, desktop, audio, keyring and
//! GameMode checks. Added here: the GPU and Vulkan device probe, the display
//! backend, Deno, every profile's lock and the NVIDIA checks
//! ([`nvidia_checks`]).
//!
//! No check guesses: where the answer depends on something this process cannot
//! see, it says what it looked at and does not call the absence a fault.
//!
//! In the library because both the report screen and `cordial --doctor` show
//! it, the latter before any `GApplication` exists. What needs the launcher's
//! own state is handed in by the binary's `doctor_run.rs`.
//!
//! Cheap: file reads, a few D-Bus calls, and one child process for the Vulkan
//! question, because a broken driver can hang it. No network.

use crate::gtk_renderer;
use crate::nvidia::{self, FlatpakGl};
use crate::profile;
use crate::vulkan_probe::{self, Device, Failure, Kind};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The desktop entry's id, which is also the application id. The binary's own
/// `APP_ID` must equal it; `doctor_run.rs` tests that they do.
pub const DESKTOP_ID: &str = "io.github.luohoa97.Cordial.desktop";

/// How long the Vulkan probe gets. A healthy one answers in well under a
/// second; a driver that is going to hang has done so long before this.
const VULKAN_PROBE_LIMIT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Ok => "ok  ",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub level: Level,
    pub what: String,
    /// What to do about it. Empty for a check that passed, and for an `Info`
    /// line that only reports something that cannot be acted on.
    pub fix: String,
}

pub fn check(level: Level, what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check { level, what: what.into(), fix: fix.into() }
}

/// What only the launcher knows, handed in by whoever runs the doctor.
#[derive(Debug, Clone, Copy)]
pub struct Inputs {
    /// The shell's `gamemode` setting, which decides whether a missing GameMode
    /// is worth a line.
    pub gamemode: bool,
    /// Whether to ask Vulkan what devices there are. Off in tests, where
    /// spawning the test binary with `--vulkan-probe` would answer nothing.
    pub probe_vulkan: bool,
}

impl Default for Inputs {
    fn default() -> Self {
        Inputs { gamemode: false, probe_vulkan: true }
    }
}

/// The environment variables the checks read, taken once, so a test can hand
/// in a session it made up and the environment is not process-wide state a
/// second test can interleave with.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub wayland_display: Option<String>,
    pub display: Option<String>,
    pub cordial_x11: bool,
    pub gdk_backend: Option<String>,
    pub session_type: Option<String>,
    pub runtime_dir: Option<PathBuf>,
    pub in_flatpak: bool,
    /// `GAMESCOPE_WAYLAND_DISPLAY`, which only a gamescope session exports.
    pub gamescope: Option<String>,
}

impl Env {
    pub fn from_process() -> Env {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Env {
            wayland_display: var("WAYLAND_DISPLAY"),
            display: var("DISPLAY"),
            cordial_x11: std::env::var_os("CORDIAL_X11").is_some(),
            gdk_backend: var("GDK_BACKEND"),
            session_type: var("XDG_SESSION_TYPE"),
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            in_flatpak: Path::new("/.flatpak-info").exists(),
            gamescope: var(crate::gamescope::MARKER),
        }
    }

    /// Whether there is a Wayland compositor the game can embed into: the
    /// loader's own question ([`crate::gamescope::wayland_usable`]), asked of
    /// this environment.
    pub fn wayland_usable(&self) -> bool {
        crate::gamescope::wayland_usable(
            self.wayland_display.as_deref(),
            self.display.as_deref(),
            self.gamescope.as_deref(),
            self.wayland_display
                .as_deref()
                .is_some_and(|name| crate::gamescope::connects(name, self.runtime_dir.as_deref())),
        )
    }
}

/// Whether the game opens on X11. This is the loader's rule
/// (`cordial_runtime::android::backend()`), not the launcher window's:
/// `GDK_BACKEND=x11` over Wayland still runs the game on Wayland.
/// `x11_notice.rs` calls this so the two cannot drift (ADR-045).
pub fn uses_x11(cordial_x11_set: bool, wayland_display_set: bool) -> bool {
    cordial_x11_set || !wayland_display_set
}

/// The checks that read the machine and not the Roblox build. Runs the Vulkan
/// probe (a child process, bounded) unless `inputs.probe_vulkan` is off.
pub fn machine(inputs: &Inputs) -> Vec<Check> {
    let env = Env::from_process();
    let mut out = vec![build_origin(&crate::version::origin()), root(), session(&env)];
    #[cfg(target_arch = "x86_64")]
    out.push(processor(
        is_x86_feature_detected!("sse4.1") && is_x86_feature_detected!("ssse3"),
        is_x86_feature_detected!("sse4.2") && is_x86_feature_detected!("popcnt"),
    ));
    out.extend(gpu(&env, inputs));
    out.push(audio(&env));
    let bus = session_bus();
    out.push(keyring(bus.as_ref()));
    if inputs.gamemode {
        out.push(gamemode(bus.as_ref()));
    }
    out.push(browser_handler(env.in_flatpak));
    out.push(web_windows(crate::web_sandbox::refused()));
    out.push(deno());
    out.extend(disk());
    out.push(profile_locks(&profile::list(), profile::is_held));
    out
}

// ---------------------------------------------------------------------------
// Rendering

/// Every check, then a one-line verdict, as text safe to paste in public.
pub fn render(checks: &[Check]) -> String {
    let mut out = String::new();
    for c in checks {
        out.push_str(&format!("{}  {}\n", c.level.tag(), private(&c.what)));
        for line in c.fix.lines() {
            out.push_str(&format!("      {}\n", private(line)));
        }
    }
    out.push('\n');
    out.push_str(&verdict(checks));
    out.push('\n');
    out
}

/// The one line under the list.
pub fn verdict(checks: &[Check]) -> String {
    let fails = checks.iter().filter(|c| c.level == Level::Fail).count();
    let warns = checks.iter().filter(|c| c.level == Level::Warn).count();
    match (fails, warns) {
        (0, 0) => "Nothing found that should stop Roblox running here.".into(),
        (0, w) => format!("{w} warning{}; Roblox should still start.", plural(w)),
        (f, _) => format!("{f} problem{} will stop Roblox starting.", plural(f)),
    }
}

/// The exit status for `cordial --doctor`: failures only. A warning is a
/// thing to read, not a reason for a script to stop.
pub fn exit_status(checks: &[Check]) -> u8 {
    u8::from(checks.iter().any(|c| c.level == Level::Fail))
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// `line` with the home directory shown as `~`, because output gets pasted into
/// public issues and a home directory usually names its owner. Only on a
/// path-component boundary, so `HOME=/home/a` leaves `/home/ab/x` alone.
pub fn private(line: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) => private_with(line, &home),
        Err(_) => line.to_string(),
    }
}

fn private_with(line: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(home) {
        let after = &rest[at + home.len()..];
        let before_ok = match rest[..at].chars().next_back() {
            Some(c) => !is_path_char(c),
            None => true,
        };
        let after_ok = match after.chars().next() {
            Some(c) => !is_path_char(c) || c == '/',
            None => true,
        };
        out.push_str(&rest[..at]);
        if before_ok && after_ok {
            out.push('~');
        } else {
            out.push_str(home);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A character that could continue a path component, so a match followed or
/// preceded by one is a different path.
fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')
}

// ---------------------------------------------------------------------------
// Checks

/// Which build this is, for whoever reads the output. Never a warning: an
/// unofficial build is not a fault, only a fact the person answering a report
/// wants first. A hint and not a check -- see `version::Origin`.
pub fn build_origin(origin: &crate::version::Origin) -> Check {
    if origin.is_official() {
        return check(Level::Ok, origin.text(), "");
    }
    check(
        Level::Info,
        origin.text(),
        "Not one of the project's own releases, so the project cannot see what this build changed. \
         Say so if you report a problem.",
    )
}

pub fn root() -> Check {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        check(
            Level::Warn,
            "running as root",
            "Root usually has no desktop session, so no sound and no keyring. Run Cordial as your own user.",
        )
    } else {
        check(Level::Ok, "running as an ordinary user", "")
    }
}

/// Whether Roblox's instructions run here (#174). `starts` is SSE4.1 and SSSE3,
/// without which `cordial-run`'s `old_cpu` refuses to start it, and `native`
/// SSE4.2 and POPCNT, which it emulates.
#[cfg(any(target_arch = "x86_64", test))]
pub fn processor(starts: bool, native: bool) -> Check {
    match (starts, native) {
        (false, _) => check(
            Level::Fail,
            "this processor is too old for Roblox, which needs at least SSE4.1",
            "No setting changes that. Roblox needs a newer computer.",
        ),
        (true, false) => check(
            Level::Warn,
            "this processor has no SSE4.2 or POPCNT, so Cordial emulates them",
            "Roblox should start, and be slower than the processor alone would make it.",
        ),
        (true, true) => check(Level::Ok, "the processor has the instructions Roblox uses", ""),
    }
}

/// Wayland or X11, and whether the display is there at all.
pub fn session(env: &Env) -> Check {
    let runtime = env.runtime_dir.clone().unwrap_or_default();
    if let Some(name) = &env.wayland_display {
        let socket = if Path::new(name).is_absolute() { PathBuf::from(name) } else { runtime.join(name) };
        // With an X display the game falls back to it, which is reported below.
        if env.display.is_none() && !socket.exists() {
            return check(
                Level::Fail,
                format!("WAYLAND_DISPLAY is {name}, and there is no socket at {}", socket.display()),
                "Run Cordial from inside your desktop session, not from ssh or a TTY.",
            );
        }
    } else if env.display.is_none() {
        return check(
            Level::Fail,
            "no display: neither WAYLAND_DISPLAY nor DISPLAY is set",
            "Run Cordial from inside your desktop session, not from ssh or a TTY.",
        );
    }

    if !uses_x11(env.cordial_x11, env.wayland_usable()) {
        let mut what = "the game opens on Wayland".to_string();
        if env.gdk_backend.as_deref() == Some("x11") {
            what.push_str(" (the launcher window itself runs on X11 because GDK_BACKEND=x11)");
        }
        return check(Level::Ok, what, "");
    }

    // The X11 warning. Say *why* the game is on X11, because the two causes
    // have different fixes and a user who set CORDIAL_X11 on purpose should
    // not be told to log in to another session.
    if env.cordial_x11 {
        check(
            Level::Warn,
            "the game opens on X11 because CORDIAL_X11 is set",
            "X11 is the rougher backend, and Wayland gets the fixes first. Unset CORDIAL_X11 to use Wayland.",
        )
    } else if crate::gamescope::inside(env.gamescope.as_deref()) {
        // Before the "lost `WAYLAND_DISPLAY`" case: gamescope looks like that
        // with or without --expose-wayland and must not get that advice
        // (ADR-058).
        check(
            Level::Warn,
            "this is inside gamescope, so the game opens on X11 through the Xwayland it provides",
            "gamescope's own Wayland server cannot host the game's surface. Roblox's web windows take the \
             whole screen here until they are closed.",
        )
    } else if let Some(name) = &env.wayland_display {
        check(
            Level::Warn,
            format!("WAYLAND_DISPLAY is {name} and nothing answers there, so the game opens on X11"),
            "X11 is the rougher backend, and Wayland gets the fixes first. In a Wayland session, start Cordial \
             from the desktop. In an X11 session, unset WAYLAND_DISPLAY.",
        )
    } else if env.session_type.as_deref() == Some("wayland") {
        check(
            Level::Warn,
            "this is a Wayland session but WAYLAND_DISPLAY is not set, so the game opens on X11",
            "X11 is the rougher backend, and Wayland gets the fixes first. Start Cordial from a \
             program launched by the desktop, which inherits WAYLAND_DISPLAY, not from a shell that dropped it.",
        )
    } else {
        check(
            Level::Warn,
            "the game opens on X11",
            "X11 is the rougher backend, and Wayland gets the fixes first. If your desktop offers a \
             Wayland session at the login screen, use it.",
        )
    }
}

/// GPU identity and whether Vulkan works: the loader and driver files, then
/// what a real instance says.
pub fn gpu(env: &Env, inputs: &Inputs) -> Vec<Check> {
    let loader = loadable("libvulkan.so.1");
    let drivers = vulkan_drivers();
    let mut out = vec![vulkan_files(loader, &drivers, env.in_flatpak)];
    let probed = if !inputs.probe_vulkan {
        None
    } else if !loader {
        // Already said, and there is nothing to ask.
        None
    } else {
        Some(vulkan_probe::probe(VULKAN_PROBE_LIMIT))
    };
    let kernel_gpus = kernel_gpu_vendors();
    let nvidia_host = NvidiaHost::read(env);
    out.extend(vulkan_devices(probed.as_ref(), &kernel_gpus, env.in_flatpak, &nvidia_host.flatpak_gl()));
    // Which renderer Cordial will pick for its own window, otherwise visible
    // only in a client log. Not asked unless the probe was requested.
    if inputs.probe_vulkan {
        let answer = match &probed {
            Some(answer) => answer.clone(),
            None => Err(Failure::NoLoader),
        };
        let decision = gtk_renderer::decide(gtk_renderer::user_choice().as_deref(), &answer);
        if let Some((why, cost)) = decision.cairo() {
            out.push(check(
                Level::Info,
                format!("Cordial will draw its window with GTK's cairo renderer, because {why}"),
                format!("{cost} Set GSK_RENDERER yourself to choose another."),
            ));
        }
    }
    if let Some(Ok(devices)) = &probed {
        out.extend(nvidia_checks(devices, &nvidia_host));
    }
    out
}

/// Whether a Vulkan loader and at least one driver manifest are present. A
/// missing driver only warns, since the engine falls back to OpenGL ES
/// (`cordial_runtime::graphics`). Presence only: a manifest naming a library
/// that will not load reads as healthy, so [`vulkan_devices`] asks the loader.
fn vulkan_files(loader: bool, drivers: &[String], in_flatpak: bool) -> Check {
    match (loader, drivers.len()) {
        (true, 0) if in_flatpak => check(
            Level::Info,
            "Vulkan loader present; the Flatpak's GL extension provides the driver, which is checked below",
            "",
        ),
        (true, 0) => check(
            Level::Warn,
            "a Vulkan loader but no Vulkan driver",
            "Roblox will fall back to OpenGL ES. Install your GPU's Vulkan driver: mesa-vulkan-drivers \
             (Debian, Ubuntu, Fedora), vulkan-radeon or vulkan-intel (Arch), or NVIDIA's driver.",
        ),
        (true, n) => check(
            Level::Ok,
            format!("Vulkan driver files: {}", drivers.iter().take(4).cloned().collect::<Vec<_>>().join(", "))
                + if n > 4 { ", ..." } else { "" },
            "",
        ),
        (false, _) => check(
            Level::Warn,
            "no Vulkan loader (libvulkan.so.1)",
            "Roblox will fall back to OpenGL ES. Install libvulkan1 (Debian, Ubuntu), \
             vulkan-loader (Fedora) or vulkan-icd-loader (Arch), plus your GPU's Vulkan driver.",
        ),
    }
}

/// The GPU lines, from what a real Vulkan instance answered. `probed` is `None`
/// when nothing was asked. `kernel_gpus` are the PCI vendor ids the kernel
/// sees, so an unused GPU can be reported. `nvidia_gl` is read only when the
/// kernel sees an NVIDIA GPU that Vulkan did not find, usually a Flatpak GL
/// extension not matching the host driver; [`nvidia_checks`] never sees that
/// device.
pub fn vulkan_devices(
    probed: Option<&Result<Vec<Device>, Failure>>,
    kernel_gpus: &[u32],
    in_flatpak: bool,
    nvidia_gl: &FlatpakGl,
) -> Vec<Check> {
    let Some(probed) = probed else {
        return vec![check(Level::Info, "Vulkan devices were not listed (no loader to ask)", "")];
    };
    let hint = if in_flatpak {
        "The Flatpak gets its GPU driver from the org.freedesktop.Platform.GL extension for your GPU: install \
         the one that matches your driver (`flatpak list` shows what is installed)."
    } else {
        "Install your GPU's Vulkan driver: mesa-vulkan-drivers (Debian, Ubuntu, Fedora), vulkan-radeon or \
         vulkan-intel (Arch), or NVIDIA's driver."
    };
    let driver_fix = format!("Roblox will fall back to OpenGL ES. {hint}");
    let driver_fix = driver_fix.as_str();
    match probed {
        Ok(devices) => {
            let mut out: Vec<Check> = Vec::new();
            let real: Vec<&Device> = devices.iter().filter(|d| d.kind != Kind::Cpu).collect();
            if real.is_empty() {
                let names = devices.iter().map(|d| d.name.clone()).collect::<Vec<_>>().join(", ");
                let mut fix = String::from(
                    "Vulkan works, but only on the CPU, and Roblox skips a CPU Vulkan device and draws with \
                     OpenGL ES instead. That is fast if OpenGL can reach the GPU and slow if it cannot, which \
                     this check does not measure. ",
                );
                let kernel = kernel_gpu_names(kernel_gpus);
                if kernel.is_empty() {
                    fix.push_str(
                        "No GPU was found in /sys/class/drm either; if this machine has one, its driver is not loaded.",
                    );
                } else {
                    fix.push_str(&format!(
                        "The kernel reports {kernel}, so the GPU is there and its Vulkan driver is not being used. {hint}"
                    ));
                    if kernel_gpus.contains(&nvidia::VENDOR_ID) {
                        // Only a mismatch is said; a matching or unreadable extension
                        // is not a cause, and the doc covers the rest.
                        match nvidia_gl.advice() {
                            Some(advice) => fix.push_str(&format!(" {advice}")),
                            None => fix.push_str(&format!(
                                " The Flatpak and two-GPU cases are written up in {}",
                                nvidia::DOC_URL
                            )),
                        }
                    }
                }
                out.push(check(Level::Warn, format!("the only Vulkan device is a CPU renderer: {names}"), fix));
            } else {
                for d in real {
                    out.push(check(Level::Ok, format!("GPU: {}", d.summary()), ""));
                }
                for d in devices.iter().filter(|d| d.kind == Kind::Cpu) {
                    out.push(check(Level::Info, format!("also a CPU renderer: {}", d.name), ""));
                }
            }
            out
        }
        Err(Failure::NoLoader) => {
            vec![check(Level::Info, "Vulkan devices were not listed (no loader to ask)", "")]
        }
        Err(Failure::Instance(-9)) => vec![check(
            Level::Warn,
            "the Vulkan loader found no working driver (VK_ERROR_INCOMPATIBLE_DRIVER)",
            driver_fix,
        )],
        Err(Failure::Instance(code)) => {
            vec![check(Level::Warn, format!("Vulkan could not start (vkCreateInstance returned {code})"), driver_fix)]
        }
        Err(Failure::NoDevices) => vec![check(Level::Warn, "Vulkan starts and lists no GPU", driver_fix)],
        Err(Failure::TimedOut) => vec![check(
            Level::Warn,
            "asking Vulkan for its devices did not finish, so a driver is hanging",
            "Roblox may fall back to OpenGL ES or freeze at start. Try `VK_DRIVER_FILES=<path to one driver's .json>` \
             with each file in /usr/share/vulkan/icd.d to find the one that hangs, and report it.",
        )],
        Err(Failure::Crashed(why)) => vec![check(
            Level::Warn,
            format!("asking Vulkan for its devices crashed: {why}"),
            "A Vulkan driver faulted while loading. Update your GPU driver; if it persists, report it \
             with the driver and version.",
        )],
    }
}

/// What the NVIDIA checks read off this machine, taken once so a test can make
/// one up. `None` or empty is reported as "not visible from here", never as a
/// fault.
#[derive(Debug, Clone, Default)]
pub struct NvidiaHost {
    pub in_flatpak: bool,
    /// Whether the game opens on X11, by the loader's rule ([`uses_x11`]).
    pub uses_x11: bool,
    /// The kernel module's version, from `/proc/driver/nvidia/version` or
    /// `/sys/module/nvidia/version` ([`nvidia::host_driver_version`]).
    pub kernel_module: Option<String>,
    /// The driver versions the Flatpak sandbox carries a GL extension for.
    pub sandbox_extensions: Vec<String>,
    /// The text of `/sys/module/nvidia_drm/parameters/modeset`, `None` when it
    /// could not be read. Common inside a Flatpak, and when `nvidia_drm` is not
    /// loaded; the two look the same from here.
    pub modeset: Option<String>,
    /// `CORDIAL_FORCE_GPU_VENDOR`, test only: gate as though the device were
    /// this vendor, so the checks can be watched on a machine without one.
    pub forced: Option<nvidia::VendorOverride>,
}

impl NvidiaHost {
    pub fn read(env: &Env) -> NvidiaHost {
        NvidiaHost::read_with(env, Path::new(nvidia::SANDBOX_GL_DIR), Path::new(nvidia::MODESET_PATH))
    }

    /// [`read`](NvidiaHost::read) with the two places a test needs to point
    /// elsewhere. The kernel module's version still comes from
    /// [`nvidia::host_driver_version`], whose parsing has its own tests.
    pub fn read_with(env: &Env, gl_dir: &Path, modeset_path: &Path) -> NvidiaHost {
        NvidiaHost {
            in_flatpak: env.in_flatpak,
            uses_x11: uses_x11(env.cordial_x11, env.wayland_usable()),
            kernel_module: nvidia::host_driver_version(),
            sandbox_extensions: nvidia::sandbox_extension_versions(gl_dir),
            modeset: std::fs::read_to_string(modeset_path).ok(),
            forced: nvidia::override_from_env(),
        }
    }

    fn flatpak_gl(&self) -> FlatpakGl {
        nvidia::flatpak_gl(self.in_flatpak, self.kernel_module.as_deref(), &self.sandbox_extensions)
    }
}

/// The checks that only mean something for an NVIDIA GPU, one line each.
///
/// Gated on the device the Vulkan probe listed, not on a loaded kernel module
/// ([ADR-046](../../../docs/adr/ADR-046-nvidia-is-gated-on-the-vendor-id.md)):
/// a hybrid laptop may render on the other GPU. A GPU Vulkan cannot see is
/// named by [`vulkan_devices`].
///
/// Nothing here has run against a real NVIDIA driver; the claims are those of
/// `docs/nvidia.md` and `docs/analysis/nvidia-support.md`. That the
/// driver-series reports apply to Cordial's own renderer is `INFERRED`.
pub fn nvidia_checks(devices: &[Device], host: &NvidiaHost) -> Vec<Check> {
    let Some((device, gate)) = devices
        .iter()
        .filter(|d| d.kind != Kind::Cpu)
        .map(|d| (d, nvidia::gate(d.vendor_id, d.driver_version, host.forced)))
        .find(|(_, g)| g.nvidia())
    else {
        return Vec::new();
    };
    let forced = if gate.overridden { format!(" ({}, test only)", nvidia::FORCE_VENDOR_ENV) } else { String::new() };
    vec![driver_series(device, &gate, host, &forced), flatpak_extension(host), modeset(host)]
}

/// Whether the driver is in a series reported to crash Roblox's Vulkan
/// renderer. Keyed on the major alone, because the minor is packed into eight
/// bits and wraps ([`nvidia::DriverVersion`]).
fn driver_series(device: &Device, gate: &nvidia::Gate, host: &NvidiaHost, forced: &str) -> Check {
    let major = gate.driver.major;
    let module = host.kernel_module.as_deref().map(|v| format!(", kernel module {v}")).unwrap_or_default();
    if major == 0 {
        return check(
            Level::Info,
            format!("the NVIDIA driver version was not reported by {}{forced}", device.name),
            "",
        );
    }
    if nvidia::driver_advisory(major).is_some() {
        return check(
            Level::Warn,
            format!(
                "NVIDIA driver series {major}{module} is one reported to crash Roblox's Vulkan renderer \
                 when the window is first resized{forced}"
            ),
            format!(
                "Update to driver 580 or newer, or set Settings > Graphics > Renderer to OpenGL ES and \
                 relaunch. This is what people running the same engine reported; it has not been tried on \
                 NVIDIA hardware here. {}",
                nvidia::DOC_URL
            ),
        );
    }
    check(
        Level::Ok,
        format!("NVIDIA driver series {major}{module} is not one of those reported to crash (535, 550){forced}"),
        "",
    )
}

/// Whether a Flatpak carries the NVIDIA GL extension the host's kernel module
/// needs. The comparison and the advice are [`nvidia::flatpak_gl`] and
/// [`nvidia::FlatpakGl::advice`], the same ones `cordial --diagnostics` prints.
fn flatpak_extension(host: &NvidiaHost) -> Check {
    let gl = host.flatpak_gl();
    match &gl {
        FlatpakGl::NotFlatpak => check(
            Level::Info,
            "not a Flatpak, so the machine's own NVIDIA libraries are used and there is no GL extension to match",
            "",
        ),
        FlatpakGl::NoNvidiaModule => check(
            Level::Info,
            "the host's NVIDIA kernel module version is not visible from inside the sandbox, so the Flatpak GL \
             extension could not be compared with it",
            "On the machine itself, compare `cat /proc/driver/nvidia/version` with `flatpak list | grep GL.nvidia`; \
             the two versions have to match exactly.",
        ),
        FlatpakGl::Matches(v) => {
            check(Level::Ok, format!("the Flatpak GL extension matches the host's NVIDIA driver ({v})"), "")
        }
        FlatpakGl::Missing { host } => check(
            Level::Warn,
            format!("the host's NVIDIA driver is {host} and the Flatpak has no NVIDIA GL extension"),
            gl.advice().unwrap_or_default(),
        ),
        FlatpakGl::Different { host, found } => check(
            Level::Warn,
            format!("the host's NVIDIA driver is {host} and the Flatpak's GL extension is {}", found.join(", ")),
            gl.advice().unwrap_or_default(),
        ),
    }
}

/// Whether `nvidia-drm` runs with modesetting, which Wayland needs on drivers
/// before 595 (`docs/nvidia.md`; 595 turns it on itself).
fn modeset(host: &NvidiaHost) -> Check {
    let Some(text) = &host.modeset else {
        return check(
            Level::Info,
            format!("nvidia-drm modeset is not visible from here ({} could not be read)", nvidia::MODESET_PATH),
            "That is usual inside a Flatpak, and is also what it looks like when nvidia_drm is not loaded. On the \
             machine itself, `cat /sys/module/nvidia_drm/parameters/modeset` should print Y if you use Wayland.",
        );
    };
    match nvidia::parse_modeset(text) {
        Some(true) => check(Level::Ok, "nvidia-drm modeset is on", ""),
        Some(false) if host.uses_x11 => check(
            Level::Info,
            "nvidia-drm modeset is off, which only matters on Wayland, and the game opens on X11 here",
            "",
        ),
        Some(false) => check(
            Level::Warn,
            "nvidia-drm modeset is off, and the game opens on Wayland",
            "Add nvidia-drm.modeset=1 to the kernel command line and reboot; drivers before 595 need it for \
             Wayland, and 595 and later turn it on themselves. If the game window will not appear, CORDIAL_X11=1 \
             opens it on X11 instead. docs/nvidia.md has the detail.",
        ),
        None => check(
            Level::Info,
            format!("nvidia-drm modeset has a value this check does not recognise: {:?}", text.trim()),
            "",
        ),
    }
}

fn loadable(soname: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(soname) else { return false };
    // SAFETY: `name` is a NUL-terminated string that outlives the call, and a
    // handle that came back is closed before returning. Loading the Vulkan
    // loader runs no driver code; that happens at `vkCreateInstance`.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return false;
        }
        libc::dlclose(handle);
    }
    true
}

/// The directories the Vulkan loader reads ICD manifests from when no
/// `VK_DRIVER_FILES` names them, in order. `/run/opengl-driver/share` is
/// NixOS's, which its loader adds itself (INFERRED from nixpkgs, not run on
/// NixOS); without it a NixOS machine reads as having no driver.
fn vulkan_icd_dirs(data_home: Option<PathBuf>, data_dirs: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = data_home {
        dirs.push(home.join("vulkan/icd.d"));
    }
    dirs.extend(data_dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("vulkan/icd.d")));
    dirs.extend(
        [
            "/etc/vulkan/icd.d",
            "/etc/xdg/vulkan/icd.d",
            "/usr/share/vulkan/icd.d",
            "/run/opengl-driver/share/vulkan/icd.d",
        ]
        .map(PathBuf::from),
    );
    dirs
}

/// The ICD manifests the Vulkan loader would read, by file name, from the
/// places its documentation says it looks.
fn vulkan_drivers() -> Vec<String> {
    for var in ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"] {
        if let Some(list) = std::env::var_os(var) {
            return std::env::split_paths(&list)
                .filter(|p| p.exists())
                .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                .collect();
        }
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let dirs = vulkan_icd_dirs(data_home, &data_dirs);
    let mut found: Vec<String> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".json") && !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found.sort();
    found
}

/// PCI vendor ids of the display controllers the kernel sees, from
/// `/sys/class/drm/card*/device/vendor`. Read from the kernel rather than from
/// Vulkan, so it can disagree with Vulkan, which is the point.
fn kernel_gpu_vendors() -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let mut ids: Vec<u32> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // `card0`, not `card0-HDMI-A-1` (a connector) or `renderD128`.
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path().join("device/vendor")) else { continue };
        if let Some(id) = parse_hex(text.trim())
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    ids
}

fn parse_hex(text: &str) -> Option<u32> {
    u32::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

fn kernel_gpu_names(ids: &[u32]) -> String {
    let named: Vec<String> = ids
        .iter()
        .map(|&id| match id {
            0x10de => "an NVIDIA GPU".to_string(),
            0x1002 => "an AMD GPU".to_string(),
            0x8086 => "an Intel GPU".to_string(),
            other => format!("a GPU with PCI vendor {other:#06x}"),
        })
        .collect();
    named.join(" and ")
}

/// What is in `$XDG_RUNTIME_DIR` that a sound server leaves there. The client
/// probes PipeWire, PulseAudio, ALSA and OSS in that order; this says which
/// sockets exist and claims nothing about which one the client will pick.
pub fn audio(env: &Env) -> Check {
    let Some(dir) = &env.runtime_dir else {
        return check(
            Level::Warn,
            "no XDG_RUNTIME_DIR, so no sound server can be found",
            "Run Cordial from inside your desktop session.",
        );
    };
    if dir.join("pipewire-0").exists() {
        check(Level::Ok, "a PipeWire socket is present", "")
    } else if dir.join("pulse/native").exists() {
        check(Level::Ok, "a PulseAudio socket is present", "")
    } else {
        check(
            Level::Warn,
            "no PipeWire or PulseAudio socket in this session",
            "Roblox will try ALSA directly, which may leave you without sound. \
             Start PipeWire (systemctl --user start pipewire pipewire-pulse).",
        )
    }
}

fn session_bus() -> Option<zbus::Connection> {
    cordial_bus::session().ok()
}

/// Whether `name` is owned now or can be started on demand. `None` when the bus
/// did not answer for both, so absence is not established.
fn bus_lookup(bus: &zbus::Connection, name: &str) -> Option<bool> {
    const BUS: &str = "org.freedesktop.DBus";
    let mut answered = true;
    for list in ["ListNames", "ListActivatableNames"] {
        match cordial_bus::call::<Vec<String>, _>(bus, BUS, "/org/freedesktop/DBus", BUS, list, &()) {
            Ok(names) if names.iter().any(|n| n == name) => return Some(true),
            Ok(_) => {}
            Err(_) => answered = false,
        }
    }
    answered.then_some(false)
}

fn bus_has(bus: &zbus::Connection, name: &str) -> bool {
    bus_lookup(bus, name) == Some(true)
}

const GAMEMODE_NAME: &str = "com.feralinteractive.GameMode";

/// Whether there is a GameMode to ask, for the Settings row. `None` when it
/// cannot be told. Blocks on the session bus.
pub fn gamemode_installed() -> Option<bool> {
    bus_lookup(&session_bus()?, GAMEMODE_NAME)
}

pub fn keyring(bus: Option<&zbus::Connection>) -> Check {
    let requested = crate::secrets::requested();
    match bus {
        None => check(
            Level::Warn,
            "no D-Bus session bus",
            format!(
                "Your sign-in will {}, and notifications and GameMode will not work. \
                 Run Cordial from inside your desktop session.",
                if requested == "keyring" { "not be saved" } else { "be kept in a plain file" }
            ),
        ),
        // Only Automatic falls back to a file when there is no keyring.
        Some(bus) if requested != "auto" || bus_has(bus, "org.freedesktop.secrets") => {
            keyring_check(&requested, crate::secrets::usable)
        }
        Some(_) => check(
            Level::Warn,
            "no keyring (Secret Service) in this session",
            "Your sign-in will be kept in a 0600 file in the profile instead. Install and start \
             gnome-keyring or KeePassXC's Secret Service if you want it in a keyring.",
        ),
    }
}

/// A service on the bus is not a usable keyring: with automatic login the
/// collection stays locked. `usable` reads `Locked` and never unlocks, so it
/// cannot raise a prompt, and gives up after two seconds.
fn keyring_check(requested: &str, usable: impl FnOnce() -> Result<(), String>) -> Check {
    if !matches!(requested, "" | "auto" | "keyring") {
        return check(
            Level::Info,
            "your sign-in is kept in a plain file, as chosen in Settings or with CORDIAL_SECRET_STORE",
            "",
        );
    }
    let Err(why) = usable() else {
        return check(Level::Ok, "a keyring (Secret Service) is available for your sign-in", "");
    };
    let until = if requested == "keyring" {
        "Keyring only is chosen (Settings or CORDIAL_SECRET_STORE), so your sign-in is not saved until \
         the keyring can be used."
    } else {
        "Your sign-in is kept in a 0600 file in the profile until the keyring can be used."
    };
    check(
        Level::Warn,
        format!("the keyring cannot be used: {why}"),
        format!(
            "{until}\nIf it is locked, unlock it in your keyring manager (Seahorse, KWalletManager or \
             KeePassXC). With automatic login it stays locked until you do."
        ),
    )
}

pub fn gamemode(bus: Option<&zbus::Connection>) -> Check {
    match bus {
        // Without a bus this cannot tell, and the keyring line has already
        // said GameMode will not work -- "not installed" would be a guess.
        None => check(Level::Info, "could not check for GameMode without a session bus", ""),
        Some(bus) if bus_has(bus, GAMEMODE_NAME) => check(Level::Ok, "GameMode is available", ""),
        Some(_) => check(
            Level::Info,
            "GameMode is not installed",
            "Optional. With it, the CPU governor is set to performance while you play: install gamemode.",
        ),
    }
}

/// Which desktop entry the browser's Play button opens. `xdg-mime` when
/// installed, since it knows each desktop's lookup order; otherwise
/// `mimeapps.list`.
pub fn browser_handler(in_flatpak: bool) -> Check {
    let answer = std::process::Command::new("xdg-mime")
        .args(["query", "default", "x-scheme-handler/roblox-player"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .or_else(|| user_default("x-scheme-handler/roblox-player"));
    handler_check(in_flatpak, answer.as_deref())
}

fn handler_check(in_flatpak: bool, answer: Option<&str>) -> Check {
    // The sandbox has its own config directory and no view of the host's
    // mimeapps.list, so any answer from in here would be about the sandbox.
    if in_flatpak {
        return check(
            Level::Info,
            "the website's Play button cannot be checked from inside the Flatpak sandbox",
            "On the host, `xdg-mime query default x-scheme-handler/roblox-player` shows what it opens, and \
             `xdg-mime default io.github.luohoa97.Cordial.desktop x-scheme-handler/roblox-player \
             x-scheme-handler/roblox` sets it to Cordial.",
        );
    }
    const FIX: &str = "Installing Cordial from a package registers it. From a source build, copy \
                       packaging/io.github.luohoa97.Cordial.desktop to ~/.local/share/applications/ and run \
                       `xdg-mime default io.github.luohoa97.Cordial.desktop x-scheme-handler/roblox-player x-scheme-handler/roblox`. \
                       From the AppImage, turn on Settings, General, Show in the app menu.";
    match answer {
        Some(a) if a == DESKTOP_ID => check(Level::Ok, "the website's Play button opens Cordial", ""),
        Some("") | None => check(Level::Warn, "nothing is registered for the website's Play button", FIX),
        Some(other) => check(Level::Warn, format!("the website's Play button opens {other}, not Cordial"), FIX),
    }
}

/// The user's own default for `scheme`, from `mimeapps.list`.
fn user_default(scheme: &str) -> Option<String> {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let text = std::fs::read_to_string(home.join("mimeapps.list")).ok()?;
    default_in(&text, scheme)
}

/// `scheme`'s default in a `mimeapps.list`'s `[Default Applications]`, and only
/// there: `[Added Associations]` names apps that *may* open it, which is not a
/// default. Adapted from DamnShabu/stacked's `desktop.rs`.
fn default_in(text: &str, scheme: &str) -> Option<String> {
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == "[Default Applications]";
        } else if in_section
            && let Some((key, value)) = trimmed.split_once('=')
            && key.trim() == scheme
        {
            // A list is allowed; the first entry is the default.
            return value.split(';').map(str::trim).find(|v| !v.is_empty()).map(String::from);
        }
    }
    None
}

/// The game opens Roblox's web pages, some sign-in checks among them, in WebKitGTK.
pub fn web_windows(refused: bool) -> Check {
    if !refused {
        return check(Level::Ok, "nothing was found that stops Roblox's web windows opening", "");
    }
    check(
        Level::Warn,
        "Roblox's web windows cannot open, which some sign-in checks need",
        "This system refuses the sandbox they run in, as Ubuntu 24.04 does by default. \
         Use Cordial's Flatpak or .deb. To sign in without either, try Quick Sign-in.",
    )
}

/// Plugins that run code are Deno programs. Info rather than a warning: most
/// people have no plugins, and a machine without Deno is not broken.
pub fn deno() -> Check {
    if cordial_plugins::sandbox::interpreter_present() {
        return check(Level::Ok, "Deno is installed, so plugins that run code can start", "");
    }
    check(
        Level::Info,
        "Deno is not installed, so a plugin that runs code will not start",
        "Only matters if you use such a plugin. Settings, Plugins has a Download button under \
         \"Deno is not installed\" (about 39 MB).",
    )
}

/// Free space where Roblox's files and the profiles live, in one line when
/// they share a filesystem and two when they do not.
fn disk() -> Vec<Check> {
    let cache = cordial_update::install::cache_root();
    let profiles = profile::root();
    let (cache_dev, profile_dev) = (device_of(&cache), device_of(&profiles));
    let mut out = vec![space_check("Roblox's files", &cache, 1_000_000_000)];
    if cache_dev.is_none() || cache_dev != profile_dev {
        out.push(space_check("profiles", &profiles, 200_000_000));
    }
    out
}

fn space_check(what: &str, path: &Path, warn_below: u64) -> Check {
    match free_bytes(path) {
        Some(free) if free < warn_below => check(
            Level::Warn,
            format!("{} MB free for {what}", free / 1_000_000),
            "A Roblox build needs about 1 GB. Remove old builds on Settings, Version, or free space on that disk.",
        ),
        Some(free) => check(Level::Ok, format!("{} GB free for {what}", free / 1_000_000_000), ""),
        None => check(Level::Info, format!("could not measure free disk space for {what}"), ""),
    }
}

/// The filesystem `path` (or its nearest existing parent) is on.
fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    std::fs::metadata(probe).ok().map(|m| m.dev())
}

fn free_bytes(path: &Path) -> Option<u64> {
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    let c = std::ffi::CString::new(probe.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: `statvfs` is a plain C struct of integers, for which all-zero
    // is a valid value; the call below overwrites it.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is NUL-terminated and outlives the call; `stat` is a valid
    // out-parameter of the right type.
    if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Which profiles are open in a running client, as a count only: a profile name
/// is often the account's and this is pasted in public. `is_held` is the same
/// non-blocking `flock` [`profile::acquire`] takes, so probing a live profile
/// disturbs nothing.
pub fn profile_locks(names: &[String], is_held: impl Fn(&str) -> bool) -> Check {
    let held = names.iter().filter(|n| is_held(n)).count();
    match (names.len(), held) {
        (0, _) => check(Level::Info, "no profile exists yet", ""),
        (n, 0) => check(Level::Ok, format!("no profile is open in a running client ({n} exist)"), ""),
        (n, 1) => check(
            Level::Info,
            format!("1 of {n} profiles is open in a running client"),
            "A second Cordial on that profile is refused; open a different profile from the launcher.",
        ),
        (n, h) => check(
            Level::Info,
            format!("{h} of {n} profiles are open in running clients"),
            "Running several accounts at once is a Roblox account risk, and a second Cordial on an \
             open profile is refused.",
        ),
    }
}

/// "Play in VR" (ADR-053). Optional, so nothing is worse than `Info` unless the
/// chosen runtime has gone, which is `Warn`. One line when VR was never set up,
/// so people without a headset are not shown three missing pieces.
pub fn vr(readiness: &crate::vr::Readiness, runtime_chosen: bool) -> Vec<Check> {
    use crate::vr::Chosen;
    if readiness.quest_build.is_none() && !runtime_chosen {
        return vec![check(
            Level::Info,
            "VR: no Quest build imported (optional)",
            "To play in a headset, import the Quest build in Settings → VR. See docs/vr.md.",
        )];
    }
    let mut out = vec![match &readiness.quest_build {
        Some(e) => check(Level::Ok, format!("VR: Quest build {} is imported", e.version), ""),
        None => check(Level::Info, "VR: no Quest build imported", "Import it from your headset in Settings → VR."),
    }];
    out.push(match &readiness.runtime {
        Chosen::System(r) => check(Level::Ok, format!("VR: OpenXR runtime {} (the system's active one)", r.name), ""),
        Chosen::Manifest(r) => check(Level::Ok, format!("VR: OpenXR runtime {} (chosen in Settings)", r.name), ""),
        Chosen::Missing(why) => {
            check(if runtime_chosen { Level::Warn } else { Level::Info }, "VR: no usable OpenXR runtime", why.clone())
        }
    });
    match readiness.wivrn_server {
        Some(true) => out.push(check(Level::Ok, "VR: the WiVRn server is running", "")),
        Some(false) => out.push(check(
            Level::Info,
            "VR: the WiVRn server is not running",
            "Start WiVRn, or run its server with --no-manage-active-runtime so it leaves the \
             system's runtime alone.",
        )),
        None => {}
    }
    out
}

#[cfg(test)]
mod tests;

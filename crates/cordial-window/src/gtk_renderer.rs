//! Which renderer GTK draws the host window with, decided before it asks.
//!
//! With no working Vulkan the engine falls back to GLES3 in GTK's process, GTK
//! falls back to GL, and GTK never attaches a buffer to the window again: no
//! frame and no editor (issue #53). `GSK_RENDERER=cairo` presents normally, and
//! software drawing costs nothing for a header bar and a transparent hole.
//!
//! The test is the Vulkan probe ([`crate::vulkan_probe`]), not the Graphics
//! setting: what breaks GTK is that *GTK* has no Vulkan, and
//! `CORDIAL_GRAPHICS=gles` on a machine with working Vulkan presents fine.
//!
//! **NVIDIA's own driver gets cairo too**, for the opposite failure: GTK's
//! Vulkan renderer crashes inside the driver (seen on 620.70.06, cause unknown).
//! ADR-047 has both.
//!
//! **MangoHud gets cairo as well.** It draws nothing in a process where any Vulkan
//! instance names its engine "GTK", and Roblox runs in GTK's process (ADR-041).
//!
//! The probe starts in `cordial-run`'s `main` and [`settle`] collects it, so a
//! healthy machine pays no startup latency. A user's own `GSK_RENDERER` skips it.

use std::process::Command;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::vulkan_probe::{self, Device, Failure, Kind};

/// The variable GTK reads. Named once so the doctor and the tests agree.
pub const ENV: &str = "GSK_RENDERER";

/// How long the probe may take. The answer is wanted before the engine opens its
/// window, and a driver still silent by then changes nothing (see
/// [`Decision::KeepUnknown`]).
pub const PROBE_LIMIT: Duration = Duration::from_secs(8);

/// What to do about GSK_RENDERER, and the words for why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The user set `GSK_RENDERER`. Never overridden, never probed.
    KeepUsers(String),
    /// A hardware Vulkan device exists, so GTK has a renderer that works.
    KeepHealthy,
    /// The probe did not answer (hung or crashed). Nothing is known about
    /// GTK, and changing a renderer on no evidence is the wrong direction to
    /// be wrong in.
    KeepUnknown(String),
    /// Set `GSK_RENDERER=cairo` because GTK has no hardware Vulkan to render
    /// with; carries what the probe found.
    Cairo(String),
    /// Set `GSK_RENDERER=cairo` because GTK's Vulkan renderer would run on
    /// NVIDIA's own driver beside the engine; carries the device.
    CairoBesideNvidia(String),
    /// Set `GSK_RENDERER=cairo` because MangoHud is on and GTK's Vulkan
    /// instance would make it skip the whole process.
    CairoForMangoHud,
}

impl Decision {
    /// Why cairo was chosen and what leaving GTK alone would have cost, for
    /// the client's log line and the doctor, which must not word it twice.
    pub fn cairo(&self) -> Option<(&str, &'static str)> {
        match self {
            Decision::Cairo(why) => Some((
                why,
                "GTK's GL renderer stops presenting beside the engine's GLES, and a focused text box would have \
                 no editor.",
            )),
            Decision::CairoBesideNvidia(why) => Some((
                why,
                "GTK's Vulkan renderer has crashed inside that driver while the engine draws through it too \
                 (docs/nvidia.md).",
            )),
            Decision::CairoForMangoHud => {
                Some(("MangoHud is on", "MangoHud draws nothing in a process where GTK uses Vulkan."))
            }
            _ => None,
        }
    }
}

/// NVIDIA's own driver, not Mesa's NVK, which reports the same vendor id but
/// brings Mesa's window-system code and does not crash there. An unnamed driver
/// counts as NVIDIA's: a wrong guess that way costs a title bar and web windows
/// drawn in software, the other way costs the client.
fn nvidias_own_driver(d: &Device) -> bool {
    crate::nvidia::is_nvidia(d.vendor_id)
        && d.kind != Kind::Cpu
        && d.driver_name.as_deref().is_none_or(|name| name.eq_ignore_ascii_case("NVIDIA"))
}

/// The decision, with both inputs passed in so it can be tested.
///
/// `user` is the value of `GSK_RENDERER` in the environment, if any. An empty
/// value is not an opinion: GTK reads it as unset.
pub fn decide(user: Option<&str>, probed: &Result<Vec<Device>, Failure>) -> Decision {
    if let Some(v) = user.map(str::trim).filter(|v| !v.is_empty()) {
        return Decision::KeepUsers(v.to_string());
    }
    match probed {
        // Any device, not the first: this is decided before GTK or the engine
        // has picked one, and a two-GPU laptop that ends up on the other chip
        // loses nothing by it that it would notice.
        Ok(devices) if devices.iter().any(nvidias_own_driver) => {
            let d = devices.iter().find(|d| nvidias_own_driver(d)).expect("just matched");
            // The driver's own spelling where it gives one: the packed number
            // wraps a minor of 256 or more.
            let version = d.driver_info.clone().unwrap_or_else(|| d.driver_version_text());
            Decision::CairoBesideNvidia(format!("{} is on NVIDIA's own driver ({version})", d.name))
        }
        Ok(devices) if devices.iter().any(|d| d.kind != Kind::Cpu) => Decision::KeepHealthy,
        Ok(devices) => {
            let names = devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
            Decision::Cairo(format!("the only Vulkan device is a CPU renderer ({names})"))
        }
        Err(Failure::NoLoader) => Decision::Cairo("there is no Vulkan loader".into()),
        Err(Failure::Instance(code)) => {
            Decision::Cairo(format!("Vulkan could not start (vkCreateInstance returned {code})"))
        }
        Err(Failure::NoDevices) => Decision::Cairo("Vulkan lists no GPU".into()),
        Err(Failure::TimedOut) => Decision::KeepUnknown("the Vulkan probe did not finish".into()),
        Err(Failure::Crashed(why)) => Decision::KeepUnknown(format!("the Vulkan probe failed ({why})")),
    }
}

/// MangoHud's layer is on for exactly this value (its manifest's
/// `enable_environment`).
fn mangohud_is_on(value: Option<&str>) -> bool {
    value == Some("1")
}

/// A decision that leaves GTK on Vulkan, changed where that would hide MangoHud.
fn beside_mangohud(decision: Decision, mangohud: bool) -> Decision {
    match decision {
        Decision::KeepHealthy | Decision::KeepUnknown(_) if mangohud => Decision::CairoForMangoHud,
        other => other,
    }
}

/// The thread asking Vulkan what it has.
type Probe = JoinHandle<Result<Vec<Device>, Failure>>;

/// The probe, started and not yet collected. `None` when [`begin`] was not
/// called, which is what a test binary or a client that never opens a GTK
/// window looks like, and [`settle`] then does nothing.
static PENDING: Mutex<Option<Probe>> = Mutex::new(None);

/// Start the probe in the background unless the user already chose. Called early
/// in `cordial-run`, before the engine loads, so the launch does not wait on it.
pub fn begin() {
    if user_choice().is_some() {
        return;
    }
    let mut slot = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    if slot.is_some() {
        return;
    }
    *slot = Some(std::thread::spawn(|| vulkan_probe::probe(PROBE_LIMIT)));
}

/// The user's own `GSK_RENDERER`, and not the launcher's.
pub fn user_choice() -> Option<String> {
    std::env::var(ENV).ok().filter(|v| !v.trim().is_empty() && !is_launchers(Some(v), marked()))
}

/// Set beside [`ENV`] when the launcher chose it. A variable and not a flag in
/// this process: a browser opened from the launcher inherits both, and so does
/// the Cordial that browser starts for a Play on the website, which would take
/// the renderer for the user's own and hand it to the game.
const MARK: &str = "CORDIAL_LAUNCHER_RENDERER";

fn marked() -> bool {
    std::env::var_os(MARK).is_some()
}

/// Whether this value is the launcher's. Another one beside the mark was set later,
/// by the user.
fn is_launchers(renderer: Option<&str>, marked: bool) -> bool {
    marked && matches!(renderer, Some("gl" | "ngl"))
}

/// GTK 4.20 calls it `gl` and warns about `ngl` on every start. In 4.18 it is the
/// other way round, and before that `gl` was an older renderer.
fn opengl(gtk: (u32, u32)) -> &'static str {
    if gtk >= (4, 20) {
        "gl"
    } else {
        "ngl"
    }
}

/// Have GTK draw the launcher with OpenGL. Before any thread exists, because it
/// sets a variable.
///
/// The 3D logo is an OpenGL picture, and GTK's Vulkan renderer takes twice the
/// time to show one (ADR-047). Only for the launcher: beside the engine this
/// renderer is what stopped presenting, so [`keep_from_game`] has to follow.
pub fn choose_for_launcher() {
    let gtk = (gtk4::major_version(), gtk4::minor_version());
    if user_choice().is_none() && opengl_is_better(gtk, crate::nvidia::host_driver_version().is_some()) {
        // SAFETY: no other thread exists yet, per the doc above.
        unsafe {
            std::env::set_var(ENV, opengl(gtk));
            std::env::set_var(MARK, "1");
        }
    }
}

/// GTK before 4.16 does not choose Vulkan by itself. NVIDIA's driver is left as it
/// was: it has not been tried there.
fn opengl_is_better(gtk: (u32, u32), nvidias_driver: bool) -> bool {
    gtk >= (4, 16) && !nvidias_driver
}

/// Take the launcher's choice out of what a game inherits. The user's own stays.
pub fn keep_from_game(command: &mut Command) {
    keep_out(command, is_launchers(std::env::var(ENV).ok().as_deref(), marked()));
}

fn keep_out(command: &mut Command, launchers: bool) {
    command.env_remove(MARK);
    if launchers {
        command.env_remove(ENV);
    }
}

/// Collect the probe and set `GSK_RENDERER` if it says to. Must run before GTK
/// realises the toplevel, so `host_window::init_wayland` is the latest it can be
/// called. `None` when no probe was started, including when the user had chosen.
pub fn settle() -> Option<Decision> {
    let handle = PENDING.lock().unwrap_or_else(|p| p.into_inner()).take()?;
    let asked = std::time::Instant::now();
    let probed = handle.join().unwrap_or_else(|_| Err(Failure::Crashed("the probe thread panicked".into())));
    // How long the launch stood still for the answer, which is nothing when
    // the probe finished while the engine was loading. In the line below so a
    // slow driver is a number and not an unexplained pause.
    let waited = asked.elapsed().as_millis();
    let user = user_choice();
    let mangohud = mangohud_is_on(std::env::var("MANGOHUD").ok().as_deref());
    let decision = beside_mangohud(decide(user.as_deref(), &probed), mangohud);
    match &decision {
        Decision::Cairo(_) | Decision::CairoBesideNvidia(_) | Decision::CairoForMangoHud => {
            let (why, cost) = decision.cairo().expect("all three arms are cairo");
            // SAFETY: `g_setenv` is not thread-safe against a concurrent
            // `getenv`, and the engine's threads are already running here --
            // the same compromise `init_wayland` makes for `GDK_BACKEND`, and
            // for the same reason: nothing in `libroblox.so` reads this
            // variable, GTK reads it once at realisation, and this is the
            // last moment before that.
            match unsafe { gtk4::glib::setenv(ENV, "cairo", true) } {
                Ok(()) => tracing::info!(
                    target: "display",
                    "GTK renderer: cairo, because {why} (probe wait {waited} ms); {cost} Set {ENV} \
                     yourself to choose another."
                ),
                Err(e) => tracing::warn!(target: "display", "could not set {ENV}=cairo: {e}"),
            }
        }
        Decision::KeepUnknown(why) => tracing::info!(
            target: "display",
            "GTK renderer: left to GTK, because {why} (probe wait {waited} ms); if a focused \
             text box shows no editor, try {ENV}=cairo"
        ),
        Decision::KeepHealthy => tracing::info!(
            target: "display",
            "GTK renderer: left to GTK, a hardware Vulkan device exists (probe wait {waited} ms)"
        ),
        // The user's own choice is never probed, so `settle` is not reached
        // with this today; kept total so a change to `begin` cannot make it a
        // silent override.
        Decision::KeepUsers(v) => tracing::info!(target: "display", "GTK renderer: {ENV}={v}, set by the user"),
    }
    Some(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Decision {
        fn is_cairo(&self) -> bool {
            self.cairo().is_some()
        }
    }

    fn device(kind: Kind, name: &str) -> Device {
        Device {
            vendor_id: 0x1002,
            device_id: 1,
            kind,
            name: name.into(),
            driver_name: None,
            driver_info: None,
            driver_version: 0,
            api_version: 0,
            pci: None,
        }
    }

    #[test]
    fn a_hardware_device_leaves_gtk_alone() {
        for kind in [Kind::Integrated, Kind::Discrete, Kind::Virtual, Kind::Other] {
            let probed = Ok(vec![device(kind, "gpu")]);
            assert_eq!(decide(None, &probed), Decision::KeepHealthy, "{kind:?}");
        }
    }

    #[test]
    fn a_cpu_renderer_beside_a_real_gpu_is_still_healthy() {
        let probed = Ok(vec![device(Kind::Cpu, "llvmpipe"), device(Kind::Discrete, "RTX")]);
        assert_eq!(decide(None, &probed), Decision::KeepHealthy);
    }

    /// What the probe printed on the machine the cores came from.
    fn nvidia(driver_name: Option<&str>) -> Device {
        Device {
            vendor_id: 0x10de,
            device_id: 0x2203,
            name: "NVIDIA GeForce RTX 3090 Ti".into(),
            driver_name: driver_name.map(str::to_string),
            driver_info: driver_name.map(|_| "620.70.06".to_string()),
            driver_version: (620 << 22) | (70 << 14) | (6 << 6),
            ..device(Kind::Discrete, "")
        }
    }

    #[test]
    fn nvidias_own_driver_is_cairo_and_says_which() {
        // A driver that says nothing about itself still has a packed version.
        for (name, version) in [(Some("NVIDIA"), "(620.70.06)"), (None, "(620.70.06)")] {
            match decide(None, &Ok(vec![nvidia(name)])) {
                Decision::CairoBesideNvidia(why) => {
                    assert!(why.contains("RTX 3090 Ti") && why.contains(version), "{why}")
                }
                other => panic!("{name:?} -> {other:?}"),
            }
        }
    }

    #[test]
    fn nvidias_own_driver_anywhere_in_the_list_is_cairo() {
        let probed = Ok(vec![device(Kind::Integrated, "Intel"), nvidia(Some("NVIDIA")), device(Kind::Cpu, "llvmpipe")]);
        assert!(matches!(decide(None, &probed), Decision::CairoBesideNvidia(_)));
    }

    #[test]
    fn mesa_on_an_nvidia_card_is_left_alone() {
        assert_eq!(decide(None, &Ok(vec![nvidia(Some("NVK"))])), Decision::KeepHealthy);
    }

    #[test]
    fn the_two_reasons_for_cairo_do_not_share_a_sentence() {
        let none = decide(None, &Err(Failure::NoLoader));
        let nv = decide(None, &Ok(vec![nvidia(Some("NVIDIA"))]));
        let (_, without_vulkan) = none.cairo().unwrap();
        let (_, beside_nvidia) = nv.cairo().unwrap();
        assert!(without_vulkan.contains("GLES") && !beside_nvidia.contains("GLES"));
        assert!(beside_nvidia.contains("docs/nvidia.md"));
        assert_eq!(decide(None, &Ok(vec![device(Kind::Discrete, "gpu")])).cairo(), None);
    }

    #[test]
    fn only_a_cpu_renderer_is_cairo() {
        let probed = Ok(vec![device(Kind::Cpu, "llvmpipe (LLVM 19.1.7, 256 bits)")]);
        match decide(None, &probed) {
            Decision::Cairo(why) => assert!(why.contains("llvmpipe"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn no_loader_no_driver_and_no_devices_are_each_cairo() {
        for failure in [Failure::NoLoader, Failure::Instance(-9), Failure::NoDevices] {
            let d = decide(None, &Err(failure.clone()));
            assert!(d.is_cairo(), "{failure:?} -> {d:?}");
        }
    }

    #[test]
    fn a_probe_that_did_not_answer_changes_nothing() {
        for failure in [Failure::TimedOut, Failure::Crashed("signal 11".into())] {
            let d = decide(None, &Err(failure.clone()));
            assert!(matches!(d, Decision::KeepUnknown(_)), "{failure:?} -> {d:?}");
        }
    }

    #[test]
    fn the_users_own_renderer_beats_every_probe_outcome() {
        let outcomes: Vec<Result<Vec<Device>, Failure>> = vec![
            Ok(vec![device(Kind::Discrete, "gpu")]),
            Ok(vec![device(Kind::Cpu, "llvmpipe")]),
            Ok(vec![nvidia(Some("NVIDIA"))]),
            Err(Failure::NoLoader),
            Err(Failure::Instance(-9)),
            Err(Failure::TimedOut),
        ];
        for probed in &outcomes {
            assert_eq!(decide(Some("ngl"), probed), Decision::KeepUsers("ngl".into()), "{probed:?}");
        }
    }

    #[test]
    fn the_launcher_uses_opengl_where_gtk_would_use_vulkan_and_not_on_nvidia() {
        assert!(opengl_is_better((4, 16), false) && opengl_is_better((4, 24), false));
        assert!(!opengl_is_better((4, 14), false));
        assert!(!opengl_is_better((4, 24), true));
        assert_eq!((opengl((4, 18)), opengl((4, 20))), ("ngl", "gl"));
    }

    #[test]
    fn a_game_does_not_inherit_the_launchers_renderer() {
        let removed = |renderer, marked| {
            let mut command = Command::new("true");
            keep_out(&mut command, is_launchers(renderer, marked));
            let removed = command.get_envs().any(|(name, value)| name == ENV && value.is_none());
            removed
        };
        assert!(removed(Some("ngl"), true) && removed(Some("gl"), true));
        assert!(!removed(Some("ngl"), false), "the user's own stays");
        assert!(!removed(Some("vulkan"), true), "and so does one set after the launcher's");
    }

    #[test]
    fn mangohud_takes_gtk_off_vulkan_but_not_off_the_users_choice() {
        let healthy = || decide(None, &Ok(vec![device(Kind::Discrete, "gpu")]));
        assert_eq!(beside_mangohud(healthy(), true), Decision::CairoForMangoHud);
        assert_eq!(beside_mangohud(healthy(), false), Decision::KeepHealthy);
        let users = Decision::KeepUsers("vulkan".into());
        assert_eq!(beside_mangohud(users.clone(), true), users);
        assert!(mangohud_is_on(Some("1")) && !mangohud_is_on(Some("0")) && !mangohud_is_on(None));
    }

    #[test]
    fn an_empty_variable_is_not_an_opinion() {
        let probed = Err(Failure::NoLoader);
        assert!(decide(Some(""), &probed).is_cairo());
        assert!(decide(Some("  "), &probed).is_cairo());
    }
}

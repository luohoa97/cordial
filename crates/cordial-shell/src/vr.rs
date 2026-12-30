//! What "Play in VR" needs from the machine: an x86-64 host, a Quest build the
//! user imported and an OpenXR runtime
//! ([ADR-053](../../../docs/adr/ADR-053-vr-is-a-mode-of-the-android-runtime.md)).
//!
//! Read-only: the runtime is found in the loader's files and usual install
//! locations and handed to one client in `XR_RUNTIME_JSON`. Nothing writes
//! `active_runtime.json`, which would break other OpenXR programs, or starts or
//! installs anything.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Whether this build can run the Quest build: the translator has an x86-64
/// host backend only, and the `vr` feature must be compiled in
/// ([`COMPILED_IN`]). Settings hides the VR page otherwise.
pub const HOST_SUPPORTED: bool = cfg!(target_arch = "x86_64") && COMPILED_IN;

/// Whether the VR mode was compiled in: `cordial-runtime/vr`, which every
/// package turns on and a checkout's plain `cargo build` does not. It reaches
/// the launcher through `cordial-host-core`'s feature of the same name.
pub const COMPILED_IN: bool = cordial_host_core::VR_COMPILED_IN;

/// The WiVRn Flatpak's application id.
pub const WIVRN_FLATPAK: &str = "io.github.wivrn.wivrn";

/// The SteamVR install's manifest, relative to the Steam library.
const STEAMVR_MANIFEST: &str = "steamapps/common/SteamVR/steamxr_linux64.json";

/// One OpenXR runtime found on the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    /// What a setting stores: stable across updates, unlike the manifest path
    /// of a Flatpak, which names a commit.
    pub id: String,
    /// The manifest's own `runtime.name`, or the file name if it has none.
    pub name: String,
    pub manifest: PathBuf,
}

/// Where to look, so tests can point every lookup at a scratch directory.
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub home: Option<PathBuf>,
    pub config_home: Option<PathBuf>,
    pub config_dirs: Vec<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
    /// `flatpak info --show-location io.github.wivrn.wivrn`, already asked,
    /// or the install found on disk where `flatpak` cannot be run.
    pub wivrn_flatpak: Option<PathBuf>,
    /// Inside Cordial's Flatpak: `XDG_CONFIG_HOME` is the app's, so the user's
    /// active runtime is read from `~/.config`; `/proc` shows only the sandbox,
    /// so WiVRn is found by its socket; and even the system's choice is passed
    /// in `XR_RUNTIME_JSON`.
    pub sandboxed: bool,
    /// `XDG_RUNTIME_DIR`, where WiVRn's server puts its socket.
    pub runtime_dir: Option<PathBuf>,
}

impl Places {
    /// The places the OpenXR loader and the usual packages use on this
    /// machine, with the XDG defaults the specification gives when a variable
    /// is unset.
    pub fn of_this_machine() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let dirs = |var: &str, default: &str| -> Vec<PathBuf> {
            let v = std::env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string());
            v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect()
        };
        let under_home = |var: &str, rel: &str| {
            std::env::var_os(var).map(PathBuf::from).or_else(|| home.as_ref().map(|h| h.join(rel)))
        };
        Places {
            config_home: under_home("XDG_CONFIG_HOME", ".config"),
            config_dirs: dirs("XDG_CONFIG_DIRS", "/etc/xdg"),
            data_home: under_home("XDG_DATA_HOME", ".local/share"),
            data_dirs: dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
            wivrn_flatpak: wivrn_flatpak_location()
                .or_else(|| flatpak_install_on_disk(home.as_deref(), Path::new("/var/lib/flatpak"), WIVRN_FLATPAK)),
            sandboxed: Path::new("/.flatpak-info").exists(),
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            home,
        }
    }

    /// Whether WiVRn's server is running, by the evidence that can be seen from
    /// here: its socket inside the Flatpak, its process outside.
    pub fn wivrn_running(&self) -> bool {
        if self.sandboxed {
            wivrn_socket_present(self.runtime_dir.as_deref())
        } else {
            wivrn_server_running()
        }
    }
}

/// WiVRn's Flatpak location, asked once per process. Settings → VR re-reads
/// readiness whenever a choice on the page changes, and a subprocess per
/// change is not worth catching an install made while it was open.
fn wivrn_flatpak_location() -> Option<PathBuf> {
    static ASKED: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| flatpak_location(WIVRN_FLATPAK)).clone()
}

/// `flatpak info --show-location <app>`, or `None` if Flatpak or the app is
/// absent. Asked rather than guessed, because a user installation and a
/// system one live in different trees.
pub fn flatpak_location(app: &str) -> Option<PathBuf> {
    let out = Command::new("flatpak").args(["info", "--show-location", app]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8(out.stdout).ok()?;
    let line = line.trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

/// Where a Flatpak app is installed, read from disk, user installation first:
/// Cordial's Flatpak has no `flatpak` command and sees these only through
/// read-only grants.
pub fn flatpak_install_on_disk(home: Option<&Path>, system: &Path, app: &str) -> Option<PathBuf> {
    let user = home.map(|h| h.join(".local/share/flatpak"));
    user.into_iter()
        .chain([system.to_path_buf()])
        .map(|root| root.join("app").join(app).join("current/active"))
        .find(|p| p.join("files").is_dir())
}

/// The runtime the OpenXR loader would pick with nothing overriding it: the
/// first `openxr/1/active_runtime.json` in the user's config home, then each
/// config dir, then `/etc` -- the loader's own order.
pub fn system_active(places: &Places) -> Option<Runtime> {
    let mut candidates = Vec::new();
    candidates.extend(places.config_home.iter().cloned());
    if places.sandboxed {
        // The user's own `~/.config`, which the manifest grants read-only as
        // `xdg-config/openxr`; `XDG_CONFIG_HOME` here is the app's.
        candidates.extend(places.home.iter().map(|h| h.join(".config")));
    }
    candidates.extend(places.config_dirs.iter().cloned());
    candidates.push(PathBuf::from("/etc"));
    candidates
        .into_iter()
        .map(|d| d.join("openxr/1/active_runtime.json"))
        .find(|p| p.is_file())
        .map(|manifest| Runtime { id: SYSTEM.into(), name: manifest_name(&manifest), manifest })
}

/// The setting's value for "whatever the system's active runtime is".
pub const SYSTEM: &str = "system";

/// Every runtime installed where runtimes are usually installed, whether or not
/// it is the active one.
pub fn detect(places: &Places) -> Vec<Runtime> {
    let mut found: Vec<Runtime> = Vec::new();
    let mut push = |id: String, manifest: PathBuf| {
        if manifest.is_file() && !found.iter().any(|r| r.manifest == manifest) {
            found.push(Runtime { id, name: manifest_name(&manifest), manifest });
        }
    };
    if let Some(location) = &places.wivrn_flatpak {
        push(WIVRN_FLATPAK.into(), location.join("files/share/openxr/1/openxr_wivrn.json"));
    }
    if let Some(home) = &places.home {
        for steam in [".local/share/Steam", ".steam/steam"] {
            push("steamvr".into(), home.join(steam).join(STEAMVR_MANIFEST));
        }
    }
    // Packages put manifests in `share/openxr/1/`. Each runtime manifest there
    // is offered, named by its file so the id survives updates.
    let mut shares = Vec::new();
    shares.extend(places.data_home.iter().cloned());
    shares.extend(places.data_dirs.iter().cloned());
    for share in shares {
        let Ok(entries) = std::fs::read_dir(share.join("openxr/1")) else {
            continue;
        };
        let mut manifests: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json") && is_runtime_manifest(p))
            .collect();
        manifests.sort();
        for m in manifests {
            let id = m.file_stem().and_then(|s| s.to_str()).unwrap_or("runtime").to_string();
            push(id, m);
        }
    }
    found
}

fn is_runtime_manifest(path: &Path) -> bool {
    read_manifest(path).is_some_and(|v| v.get("runtime").is_some())
}

fn read_manifest(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The manifest's own `runtime.name`, or its file name when it has none.
pub fn manifest_name(path: &Path) -> String {
    read_manifest(path)
        .and_then(|v| v.pointer("/runtime/name").and_then(|n| n.as_str()).map(str::to_string))
        .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

/// The library a manifest names, resolved as the loader does: relative to the
/// canonicalized manifest, so a symlinked `active_runtime.json` resolves
/// against its target.
pub fn manifest_library(manifest: &Path) -> Option<PathBuf> {
    let v = read_manifest(manifest)?;
    let lib = PathBuf::from(v.pointer("/runtime/library_path")?.as_str()?);
    if lib.is_absolute() {
        return Some(lib);
    }
    let base = std::fs::canonicalize(manifest).unwrap_or_else(|_| manifest.to_path_buf());
    Some(base.parent()?.join(lib))
}

/// What a launch should use, from the setting's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen {
    /// Hand the client this manifest in `XR_RUNTIME_JSON`.
    Manifest(Runtime),
    /// The system's active runtime: set nothing, and let the loader read it.
    System(Runtime),
    /// Nothing usable, and why.
    Missing(String),
}

/// Resolve the setting: `None` or [`SYSTEM`] for the active runtime, a
/// detected runtime's id, or an absolute path to a manifest the user chose.
pub fn resolve(setting: Option<&str>, places: &Places) -> Chosen {
    let checked = |r: Runtime, system: bool| -> Chosen {
        match manifest_library(&r.manifest) {
            Some(lib) if lib.is_file() => {
                if system {
                    Chosen::System(r)
                } else {
                    Chosen::Manifest(r)
                }
            }
            Some(lib) => {
                Chosen::Missing(format!("The OpenXR runtime {} names {}, which does not exist.", r.name, lib.display()))
            }
            None => Chosen::Missing(format!("{} is not an OpenXR runtime manifest.", r.manifest.display())),
        }
    };
    match setting {
        None | Some(SYSTEM) => match system_active(places) {
            Some(r) => checked(r, true),
            None => Chosen::Missing(
                "No OpenXR runtime is active on this computer. Install one such as WiVRn, or choose a \
                 runtime in Settings."
                    .into(),
            ),
        },
        Some(path) if path.starts_with('/') => {
            let manifest = PathBuf::from(path);
            if !manifest.is_file() {
                return Chosen::Missing(format!("The chosen OpenXR runtime {path} no longer exists."));
            }
            checked(Runtime { id: path.into(), name: manifest_name(&manifest), manifest }, false)
        }
        Some(id) => match detect(places).into_iter().find(|r| r.id == id) {
            Some(r) => checked(r, false),
            None => Chosen::Missing(format!(
                "The chosen OpenXR runtime ({id}) is no longer installed. Choose another in Settings."
            )),
        },
    }
}

/// Whether a WiVRn server is running, by its process name in `/proc`. As in
/// `profile::a_client_is_running`, a record kept here could be stale and `/proc`
/// cannot.
fn wivrn_server_running() -> bool {
    process_running_in(Path::new("/proc"), "wivrn-server")
}

/// WiVRn's server socket under `XDG_RUNTIME_DIR`, the evidence inside the
/// Flatpak where `/proc` shows only the sandbox. A crashed server's socket
/// reads as running, and the launch then fails to connect and says so.
pub const WIVRN_SOCKET: &str = "wivrn/comp_ipc";

fn wivrn_socket_present(runtime_dir: Option<&Path>) -> bool {
    runtime_dir.is_some_and(|d| d.join(WIVRN_SOCKET).exists())
}

fn process_running_in(proc_root: &Path, name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == name)
    })
}

/// Whether a resolved runtime is WiVRn, whose server has to be running before
/// a session can start.
pub fn is_wivrn(r: &Runtime) -> bool {
    r.name.eq_ignore_ascii_case("wivrn") || r.id == WIVRN_FLATPAK || r.manifest.ends_with("openxr_wivrn.json")
}

/// How to start WiVRn's server without it taking over the machine's active
/// runtime. Shown, not run: the launcher starts no long-lived helpers.
pub fn wivrn_start_command(places: &Places) -> String {
    if places.wivrn_flatpak.is_some() {
        format!("flatpak run --command=wivrn-server {WIVRN_FLATPAK} --no-manage-active-runtime")
    } else {
        "wivrn-server --no-manage-active-runtime".into()
    }
}

/// What Settings → VR's Play in VR row says when no Quest build has been imported, which is the
/// first thing missing on every machine that has never been set up for VR.
pub const NO_QUEST_BUILD: &str = "Import the Quest build of Roblox from your headset in Settings → VR.";

/// Everything Play in VR needs, gathered once.
#[derive(Debug, Clone)]
pub struct Readiness {
    pub quest_build: Option<cordial_update::store::Entry>,
    pub runtime: Chosen,
    /// `Some(running)` when the chosen runtime is WiVRn.
    pub wivrn_server: Option<bool>,
    /// From [`Places::sandboxed`].
    pub sandboxed: bool,
}

impl Readiness {
    pub fn gather(setting: Option<&str>) -> Self {
        let places = Places::of_this_machine();
        Self::gather_in(setting, &places, cordial_update::quest::current(), || places.wivrn_running())
    }

    pub fn gather_in(
        setting: Option<&str>,
        places: &Places,
        quest_build: Option<cordial_update::store::Entry>,
        wivrn_running: impl Fn() -> bool,
    ) -> Self {
        let runtime = resolve(setting, places);
        let wivrn_server = match &runtime {
            Chosen::Manifest(r) | Chosen::System(r) if is_wivrn(r) => Some(wivrn_running()),
            _ => None,
        };
        Readiness { quest_build, runtime, wivrn_server, sandboxed: places.sandboxed }
    }

    /// What stops a launch, one sentence each, in the order to fix them.
    pub fn missing(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.quest_build.is_none() {
            out.push(NO_QUEST_BUILD.into());
        }
        if let Chosen::Missing(why) = &self.runtime {
            out.push(why.clone());
        }
        if self.wivrn_server == Some(false) {
            out.push("The WiVRn server is not running. Start WiVRn and connect your headset.".into());
        }
        out
    }

    pub fn ready(&self) -> bool {
        self.missing().is_empty()
    }

    /// The manifest to put in `XR_RUNTIME_JSON`, if the choice is not the
    /// system's own -- or always, inside the Flatpak, where the loader would
    /// look for the system's choice in the app's own config and not find it.
    pub fn manifest_for_launch(&self) -> Option<PathBuf> {
        match &self.runtime {
            Chosen::Manifest(r) => Some(r.manifest.clone()),
            Chosen::System(r) if self.sandboxed => Some(r.manifest.clone()),
            _ => None,
        }
    }

    /// One line for `--diagnostics`.
    pub fn summary(&self) -> String {
        let build = match &self.quest_build {
            Some(e) => format!("Quest build {}", e.version),
            None => "no Quest build".into(),
        };
        let runtime = match &self.runtime {
            Chosen::Manifest(r) => format!("OpenXR {} (chosen)", r.name),
            Chosen::System(r) => format!("OpenXR {} (system)", r.name),
            Chosen::Missing(_) => "no usable OpenXR runtime".into(),
        };
        let server = match self.wivrn_server {
            Some(true) => ", WiVRn server running",
            Some(false) => ", WiVRn server not running",
            None => "",
        };
        format!("{build}, {runtime}{server}")
    }
}

/// The crash page's line for a VR run, worded conditionally: an old Quest build
/// Roblox no longer accepts is the usual cause, but no engine signal for it has
/// been observed on this path (ADR-053).
pub fn crash_hint(command_line: &str) -> Option<String> {
    command_line.contains("--guest-arm64").then(|| {
        "If Roblox updated recently, this Quest build may no longer be accepted. Update Roblox on \
         your Quest from the Meta Horizon Store, then copy it again in Settings → VR → Get it from \
         Your Quest."
            .to_string()
    })
}

#[cfg(test)]
mod tests;

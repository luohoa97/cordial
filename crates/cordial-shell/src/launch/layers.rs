//! The optional tools a launch puts around the engine (MangoHud, vkBasalt), where
//! the host keeps them and how to install them.

use crate::shell_config;
use cordial_shell::i18n::{fill, tr};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The branch of `org.freedesktop.Platform.VulkanLayer.*` that the runtime
/// (org.gnome.Platform 50) loads. The hints name it because picking the
/// end-of-life `stable` installs an extension that is never loaded. A test ties
/// it to the manifest's runtime-version.
pub(super) const VULKAN_LAYER_BRANCH: &str = "25.08";

/// The layers every runtime gets the same way (ADR-071), through the
/// environment of the process started. Written out rather than in
/// `settings_table`, because each sets two variables and waits on an installed
/// layer.
pub(super) fn apply_layers(command: &mut Command, config: &shell_config::ShellConfig, profile_name: &str) {
    // MangoHUD is a Vulkan implicit layer, so `MANGOHUD=1` is the whole
    // mechanism. Offered only when the layer is installed; see
    // [`mangohud_layer`].
    if config.mangohud {
        match mangohud_layer() {
            Some(layer) => {
                command.env("MANGOHUD", "1");
                // Set explicitly so the switch gives a known overlay rather
                // than whatever a config file says.
                command.env("MANGOHUD_CONFIG", "fps,frametime,frame_timing=1,cpu_stats,gpu_stats");
                tracing::info!(target: "launch", "MangoHUD on, via {}", layer.display());
            }
            // Reported: the settings page cannot stop somebody uninstalling
            // MangoHUD with the switch left on.
            None => tracing::warn!(
                target: "launch",
                "MangoHUD is switched on but its Vulkan layer is not installed; \
                 the overlay will not appear. {}", mangohud_install_hint()
            ),
        }
    }

    // vkBasalt, the same shape: an implicit Vulkan layer switched by
    // environment, offered only when present. ADR-041 says why it is in scope
    // under ADR-001.
    if config.vkbasalt {
        match vkbasalt_layer() {
            Some(layer) => match vkbasalt_config_path(profile_name) {
                Ok(config_path) => match ensure_vkbasalt_config(&config_path) {
                    Ok(()) => {
                        command.env("ENABLE_VKBASALT", "1");
                        command.env("VKBASALT_CONFIG_FILE", config_path.as_os_str());
                        tracing::info!(
                            target: "launch",
                            "vkBasalt on, via {} ({})",
                            layer.display(),
                            config_path.display()
                        );
                    }
                    // Without a config, `VKBASALT_CONFIG_FILE` would name a
                    // file that does not exist, so leave the layer off and say
                    // so.
                    Err(e) => tracing::warn!(
                        target: "launch",
                        "vkBasalt is switched on but its config at {} could not be \
                         written ({e}); leaving it off for this launch",
                        config_path.display()
                    ),
                },
                Err(e) => {
                    tracing::warn!(target: "launch", "vkBasalt is switched on but {e}; leaving it off for this launch")
                }
            },
            None => tracing::warn!(
                target: "launch",
                "vkBasalt is switched on but its Vulkan layer is not installed; \
                 no shaders will run. {}", vkbasalt_install_hint()
            ),
        }
    }
}

/// Which Vulkan layer a host install hint is for.
#[derive(Clone, Copy)]
pub(super) enum Layer {
    MangoHud,
    VkBasalt,
    /// Not a layer, but a host package an install hint names the same way.
    GameMode,
}

/// The host distribution, as far as an install hint needs it: `/etc/os-release`'s
/// `ID`, `ID_LIKE` and `VARIANT_ID`. Only read for a host (non-Flatpak) build,
/// where the layer has to come from the host's own packages.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Distro {
    id: String,
    like: Vec<String>,
    variant: String,
}

impl Distro {
    fn here() -> Distro {
        std::fs::read_to_string("/etc/os-release")
            .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
            .map(|t| Distro::parse(&t))
            .unwrap_or_default()
    }

    pub(super) fn parse(text: &str) -> Distro {
        let mut d = Distro::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase();
            match key.trim() {
                "ID" => d.id = value,
                "ID_LIKE" => d.like = value.split_whitespace().map(str::to_owned).collect(),
                "VARIANT_ID" => d.variant = value,
                _ => {}
            }
        }
        d
    }

    fn is(&self, family: &str) -> bool {
        self.id == family || self.like.iter().any(|l| l == family)
    }

    /// An image-based Fedora (Silverblue, Kinoite, Bluefin, Bazzite, Aurora
    /// and friends), where `dnf install` does not work on the host and packages
    /// are layered with rpm-ostree instead.
    fn is_atomic_fedora(&self) -> bool {
        const ATOMIC: [&str; 8] = ["silverblue", "kinoite", "sericea", "onyx", "bluefin", "bazzite", "aurora", "ublue"];
        ATOMIC.iter().any(|a| self.id.contains(a) || self.variant.contains(a))
            || std::path::Path::new("/run/ostree-booted").exists() && self.is("fedora")
    }
}

/// One line naming the command for this distribution, falling back to a plain
/// sentence where the package name is not known for certain. Only package
/// names confirmed in each distribution's main repositories are named.
pub(super) fn host_install_hint(d: &Distro, layer: Layer) -> String {
    let (fedora, arch, debian, suse, nix) = match layer {
        Layer::MangoHud => ("mangohud", "mangohud", "mangohud", "mangohud", "mangohud"),
        Layer::VkBasalt => ("vkBasalt", "vkbasalt", "vkbasalt", "vkbasalt", "vkbasalt"),
        Layer::GameMode => ("gamemode", "gamemode", "gamemode", "gamemode", "gamemode"),
    };
    let generic = match layer {
        Layer::MangoHud => tr("Install MangoHud from your distribution's packages."),
        Layer::VkBasalt => tr("Install vkBasalt from your distribution's packages."),
        Layer::GameMode => tr("Install GameMode from your distribution's packages."),
    };
    let with = |command: String| fill(&tr("Install it with: {command}"), &[("command", &command)]);
    if d.is("fedora") && d.is_atomic_fedora() {
        fill(&tr("Install it with: {command} (then reboot)"), &[("command", &format!("rpm-ostree install {fedora}"))])
    } else if d.is("fedora") {
        with(format!("sudo dnf install {fedora}"))
    } else if d.is("arch") {
        with(format!("sudo pacman -S {arch}"))
    } else if d.is("debian") || d.is("ubuntu") {
        with(format!("sudo apt install {debian}"))
    } else if d.is("suse") || d.is("opensuse") || d.id.starts_with("opensuse") {
        with(format!("sudo zypper install {suse}"))
    } else if d.is("nixos") {
        fill(&tr("Add {package} to your configuration"), &[("package", &format!("pkgs.{nix}"))])
    } else {
        generic
    }
}

/// How to get GameMode's daemon, which is the host's even for a Flatpak. A
/// sandbox cannot tell which distribution that is and gets the general line.
pub fn gamemode_install_hint() -> String {
    host_install_hint(&Distro::here(), Layer::GameMode)
}

/// How to get `adb` on this distribution, for the Quest set-up pages (ADR-053).
pub fn adb_install_hint() -> String {
    // The Flatpak carries no adb and cannot run the host's: that needs
    // `--device=usb`, not granted, or `flatpak-spawn --host`, a sandbox escape
    // the manifest refuses. So the pull is done on the host and imported with
    // the file picker.
    if cordial_plugins::sandbox::in_flatpak() {
        return "Cordial's Flatpak has no adb and cannot run the one on your computer. In a terminal, with \
                the headset connected and allowed, run `adb shell pm path com.roblox.client`, then \
                `adb pull` the path it prints, and choose I have the APK file in Settings → VR."
            .into();
    }
    adb_install_hint_for(&Distro::here())
}

pub(super) fn adb_install_hint_for(d: &Distro) -> String {
    if d.is("fedora") && d.is_atomic_fedora() {
        "Install it with: rpm-ostree install android-tools (then reboot)".into()
    } else if d.is("fedora") {
        "Install it with: sudo dnf install android-tools".into()
    } else if d.is("arch") {
        "Install it with: sudo pacman -S android-tools".into()
    } else if d.is("debian") || d.is("ubuntu") {
        "Install it with: sudo apt install adb".into()
    } else if d.is("suse") || d.is("opensuse") || d.id.starts_with("opensuse") {
        "Install it with: sudo zypper install android-tools".into()
    } else if d.is("nixos") {
        "Add pkgs.android-tools to your configuration".into()
    } else {
        "Install Android's platform tools (adb) from your distribution's packages.".into()
    }
}

/// What to tell somebody who has not got MangoHUD. It names one package, by how
/// Cordial was installed: the Flatpak extension and the host package cannot see
/// each other, and installing the wrong one silently does nothing.
pub fn mangohud_install_hint() -> String {
    mangohud_install_hint_for(cordial_plugins::sandbox::in_flatpak())
}

pub(super) fn mangohud_install_hint_for(flatpak: bool) -> String {
    if flatpak {
        return format!(
            "Install the Flatpak extension: flatpak install flathub \
             org.freedesktop.Platform.VulkanLayer.MangoHud//{VULKAN_LAYER_BRANCH}"
        );
    }
    host_install_hint(&Distro::here(), Layer::MangoHud)
}

/// Where MangoHUD's implicit layer manifest is, or `None`. `MANGOHUD=1` with no
/// layer is silently nothing. It looks for the layer, not the `mangohud`
/// binary, often absent on Flatpak; matched by prefix since names vary.
pub fn mangohud_layer() -> Option<PathBuf> {
    let mut dirs = vulkan_implicit_layer_dirs();
    // The Flatpak runtime extension, which mounts here rather than anywhere
    // XDG_DATA_DIRS points at.
    dirs.push(PathBuf::from("/usr/lib/extensions/vulkan/MangoHud/share/vulkan/implicit_layer.d"));

    find_mangohud_layer_in(&dirs)
}

/// The scan, split from the search path to be tested against a made directory
/// rather than whatever this machine has installed.
pub(super) fn find_mangohud_layer_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_ascii_lowercase();
            if name.starts_with("mangohud") && name.ends_with(".json") {
                return Some(entry.path());
            }
        }
    }
    None
}

/// What to tell somebody who has not got vkBasalt; one package, as
/// [`mangohud_install_hint`].
pub fn vkbasalt_install_hint() -> String {
    vkbasalt_install_hint_for(cordial_plugins::sandbox::in_flatpak())
}

pub(super) fn vkbasalt_install_hint_for(flatpak: bool) -> String {
    if flatpak {
        return format!(
            "Install the Flatpak extension: flatpak install flathub \
             org.freedesktop.Platform.VulkanLayer.vkBasalt//{VULKAN_LAYER_BRANCH}"
        );
    }
    host_install_hint(&Distro::here(), Layer::VkBasalt)
}

/// Where vkBasalt's implicit layer manifest is, or `None`: [`mangohud_layer`]'s
/// check, plus vkBasalt's Flatpak extension mount.
pub fn vkbasalt_layer() -> Option<PathBuf> {
    let mut dirs = vulkan_implicit_layer_dirs();
    // The Flatpak runtime extension, which mounts here rather than anywhere
    // XDG_DATA_DIRS points at — see `mangohud_layer`'s identical entry.
    dirs.push(PathBuf::from("/usr/lib/extensions/vulkan/vkBasalt/share/vulkan/implicit_layer.d"));
    find_vkbasalt_layer_in(&dirs)
}

/// The Vulkan loader's implicit-layer search path, plus the Flatpak extension
/// mount point — shared by [`mangohud_layer`] and [`vkbasalt_layer`] so the two
/// detectors cannot drift apart on where they look, only on what they look for.
fn vulkan_implicit_layer_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(x).join("vulkan/implicit_layer.d"));
    } else if let Some(h) = &home {
        dirs.push(h.join(".local/share/vulkan/implicit_layer.d"));
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        dirs.push(PathBuf::from(x).join("vulkan/implicit_layer.d"));
    } else if let Some(h) = &home {
        dirs.push(h.join(".config/vulkan/implicit_layer.d"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    for d in data_dirs.split(':').filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(d).join("vulkan/implicit_layer.d"));
    }
    dirs.push(PathBuf::from("/etc/vulkan/implicit_layer.d"));
    dirs
}

/// The scan, split out for the same testing reason as
/// [`find_mangohud_layer_in`]: built against a directory made for the test
/// rather than whatever happens to be installed on the machine running it.
pub(super) fn find_vkbasalt_layer_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_ascii_lowercase();
            if name.starts_with("vkbasalt") && name.ends_with(".json") {
                return Some(entry.path());
            }
        }
    }
    None
}

/// vkBasalt's toggle key. Upstream's `Home` is a Roblox chat key and vkBasalt
/// reads the keyboard globally, so typing would toggle the effect. The toggle
/// only works where `$DISPLAY` is set (ADR-041, `docs/shaders.md`).
pub(super) const VKBASALT_TOGGLE_KEY: &str = "Scroll_Lock";

/// The vkBasalt config written the first time a profile turns the switch on:
/// CAS then SMAA at upstream's own defaults (`config/vkBasalt.json.in`, zlib
/// licence), not a third party's tuned numbers. `enableOnLaunch = True` matters
/// because the toggle key cannot fire on Wayland ([`VKBASALT_TOGGLE_KEY`]).
fn vkbasalt_config_template() -> String {
    format!(
        "# Written once by Cordial when vkBasalt was first switched on for this\n\
         # profile. Cordial never rewrites this file after this — edit the effects\n\
         # list, the sharpening strength, or the toggle key below and it stays\n\
         # exactly as you left it.\n\
         #\n\
         # Full key reference: https://github.com/DadSchoorse/vkBasalt/blob/master/config/vkBasalt.json.in\n\
         #\n\
         # The toggle key below only does anything when vkBasalt can see a real X11\n\
         # keyboard (`$DISPLAY` set) -- it polls the keyboard directly rather than\n\
         # through the window, so it does nothing on Cordial's default Wayland\n\
         # backend with no XWayland running. See docs/shaders.md.\n\
         \n\
         effects = cas:smaa\n\
         \n\
         toggleKey = {VKBASALT_TOGGLE_KEY}\n\
         enableOnLaunch = True\n\
         \n\
         # Contrast Adaptive Sharpening. 0.0 is barely sharpened, 1.0 is maximum.\n\
         casSharpness = 0.4\n\
         \n\
         # Enhanced Subpixel Morphological Antialiasing, upstream's own defaults.\n\
         smaaEdgeDetection = luma\n\
         smaaThreshold = 0.05\n\
         smaaMaxSearchSteps = 32\n\
         smaaMaxSearchStepsDiag = 16\n\
         smaaCornerRounding = 25\n"
    )
}

/// Where the vkBasalt config for `profile_name` lives: inside the profile,
/// since shader choice is per account and two profiles should not share a file.
pub fn vkbasalt_config_path(profile_name: &str) -> Result<PathBuf, String> {
    Ok(cordial_shell::profile::dir(profile_name)?.join("vkBasalt.conf"))
}

/// Write the generated config, never overwriting a file the user may have
/// edited. `create_new` rather than an `exists()` check, which another launch
/// could race.
pub(super) fn ensure_vkbasalt_config(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(vkbasalt_config_template().as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

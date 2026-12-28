//! Cordial's own shell preferences, apart from engine flags and plugin grants:
//! `$XDG_CONFIG_HOME/cordial/shell.json`, else `$HOME/.config`. A missing or
//! malformed file means the defaults, and one value this version does not know
//! costs only that setting.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use cordial_shell::settings_table::{setting, SETTINGS};
pub use cordial_shell::title_bar::TitleBar;

/// Cordial's own appearance, applied to this application only. `System` follows
/// `org.freedesktop.appearance color-scheme` live (ADR-011) and never writes
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppearanceScheme {
    Light,
    Dark,
    #[default]
    System,
}

impl AppearanceScheme {
    /// Order matches the `AdwComboRow` model in `settings/general.rs`.
    pub fn index(self) -> u32 {
        match self {
            AppearanceScheme::Light => 0,
            AppearanceScheme::Dark => 1,
            AppearanceScheme::System => 2,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            0 => AppearanceScheme::Light,
            1 => AppearanceScheme::Dark,
            _ => AppearanceScheme::System,
        }
    }

    /// Applies to this process only. `ColorScheme::Default` is what makes
    /// `System` live — libadwaita keeps tracking the portal itself once the
    /// override is lifted, nothing here has to poll or resubscribe.
    pub fn apply(self) {
        let scheme = match self {
            AppearanceScheme::Light => libadwaita::ColorScheme::ForceLight,
            AppearanceScheme::Dark => libadwaita::ColorScheme::ForceDark,
            AppearanceScheme::System => system_scheme(cordial_shell::portal_colour_scheme()),
        };
        libadwaita::StyleManager::default().set_color_scheme(scheme);
    }
}

/// What `System` resolves to. When the portal answers, `Default` follows the
/// desktop live. When nothing answers (no session bus) `Default` renders light,
/// which looks deliberate on a dark desktop, so unknown is dark.
fn system_scheme(portal: Option<u32>) -> libadwaita::ColorScheme {
    match portal {
        Some(_) => libadwaita::ColorScheme::Default,
        None => libadwaita::ColorScheme::ForceDark,
    }
}

/// When Cordial stops holding the engine at full rate. The engine throttles to
/// one present a second about 13 s after the last mouse movement, so
/// `input::idle_keepalive` sends mouse moves while a key is held. This governs
/// only that; focus changes are still reported truthfully.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThrottleWhen {
    /// Throttle only when the window is not visible (minimised, another
    /// workspace, fully covered), the Wayland `suspended` state. The default
    /// rather than `Unfocused`: a window on a second monitor, or a load screen
    /// alt-tabbed away from, is unfocused but watched.
    #[default]
    Visible,
    /// Throttle whenever the window loses focus. The most saving, and wrong for
    /// anyone who watches Cordial while working in another window.
    Unfocused,
    /// Never throttle. Full rate in the background, which is what a recording
    /// or a long download inside the client wants.
    Off,
}

impl ThrottleWhen {
    /// Order matches the `AdwComboRow` model in `settings/general.rs`, on the same
    /// footing as [`AppearanceScheme::index`] — see that comment for why the
    /// seam is a position rather than a name.
    pub fn index(self) -> u32 {
        match self {
            ThrottleWhen::Visible => 0,
            ThrottleWhen::Unfocused => 1,
            ThrottleWhen::Off => 2,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            0 => ThrottleWhen::Visible,
            1 => ThrottleWhen::Unfocused,
            _ => ThrottleWhen::Off,
        }
    }

    /// The word the client parses out of `CORDIAL_THROTTLE`, passed through the
    /// environment because the launch is what knows both processes'
    /// configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            ThrottleWhen::Visible => "visible",
            ThrottleWhen::Unfocused => "unfocused",
            ThrottleWhen::Off => "off",
        }
    }
}

/// Whether the desktop's pointer acceleration reaches the camera. With the
/// cursor held, `zwp_relative_pointer_v1`'s unaccelerated delta keeps turn
/// distance independent of sweep speed; the unlocked cursor uses the
/// accelerated one (`resolve_mouse_delta`). Keyed on the pointer lock because
/// first person is engine state Cordial cannot see (ADR-001).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PointerAcceleration {
    /// The desktop's setting moves the cursor, and camera movement is raw.
    UnlockedCursor,
    /// The desktop's setting moves the camera too. The default, as players
    /// found it better in shooters; a saved "unlocked" is kept.
    #[default]
    Always,
}

impl PointerAcceleration {
    /// Order matches the `AdwComboRow` model in `settings/general.rs`, as
    /// [`ThrottleWhen::index`] does.
    pub fn index(self) -> u32 {
        match self {
            PointerAcceleration::UnlockedCursor => 0,
            PointerAcceleration::Always => 1,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            0 => PointerAcceleration::UnlockedCursor,
            _ => PointerAcceleration::Always,
        }
    }

    /// The word the client parses out of `CORDIAL_POINTER_ACCEL`.
    pub fn as_str(self) -> &'static str {
        match self {
            PointerAcceleration::UnlockedCursor => "unlocked",
            PointerAcceleration::Always => "always",
        }
    }
}

/// How the launcher's page is arranged. A small window has one column whatever is
/// chosen (ADR-081).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LauncherLayout {
    /// The logo beside the name and the buttons, and the games played along the bottom.
    #[default]
    Shelf,
    /// The games played in a list at the side, and the chosen one large.
    Sidebar,
    /// The last game's picture behind everything.
    Backdrop,
    /// The player's character and time played on a card.
    PlayerCard,
}

impl LauncherLayout {
    /// In the order the row shows them.
    pub const ALL: [(LauncherLayout, &'static str); 4] = [
        (LauncherLayout::Shelf, "Shelf"),
        (LauncherLayout::Sidebar, "Sidebar"),
        (LauncherLayout::Backdrop, "Backdrop"),
        (LauncherLayout::PlayerCard, "Player card"),
    ];
}

/// Whether games are told there is a touchscreen. No fixed answer suits
/// everybody (ADR-079): told, some games keep a phone layout under a mouse
/// (#152); not told, others show a finger player no thumbstick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Touchscreen {
    Never,
    /// Only when there is no keyboard and pointer beside it.
    #[default]
    Automatic,
    Always,
}

impl Touchscreen {
    /// In the order the row shows them.
    pub const ALL: [(Touchscreen, &'static str); 3] =
        [(Touchscreen::Never, "Never"), (Touchscreen::Automatic, "Automatic"), (Touchscreen::Always, "Always")];

    /// The word the client parses out of `CORDIAL_TOUCHSCREEN`, or `None` for
    /// Automatic, which is what the client does without it.
    pub fn as_env(self) -> Option<&'static str> {
        match self {
            Touchscreen::Never => Some("never"),
            Touchscreen::Automatic => None,
            Touchscreen::Always => Some("always"),
        }
    }
}

/// How short a block of sound Cordial asks the sound server for (ADR-097).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SoundDelay {
    /// Nothing is asked for, so the server's own setting decides.
    #[default]
    Normal,
    Low,
    Lowest,
}

impl SoundDelay {
    /// In the order the row shows them.
    pub const ALL: [(SoundDelay, &'static str); 3] =
        [(SoundDelay::Normal, "Normal"), (SoundDelay::Low, "Low"), (SoundDelay::Lowest, "Lowest")];

    /// `CORDIAL_AUDIO_LATENCY`, in frames, or `None` for Normal, which is what
    /// the client does without it.
    pub fn as_env(self) -> Option<&'static str> {
        match self {
            SoundDelay::Normal => None,
            SoundDelay::Low => Some("512"),
            SoundDelay::Lowest => Some("256"),
        }
    }
}

/// What the Render scale row offers, in percent of the screen's resolution.
pub const RENDER_SCALES: [u32; 6] = [50, 75, 100, 125, 150, 200];

/// Refuses what the row does not offer, so that [`parse`] reads it as 100.
fn render_scale<'de, D: serde::Deserializer<'de>>(from: D) -> Result<u32, D::Error> {
    let percent = u32::deserialize(from)?;
    if RENDER_SCALES.contains(&percent) {
        return Ok(percent);
    }
    Err(serde::de::Error::custom(format!("{percent} is not one of {RENDER_SCALES:?}")))
}

/// Which Vulkan present mode the client asks for. FIFO wastes no frames but
/// lags by the queue; MAILBOX is responsive and burns power; IMMEDIATE tears.
/// MAILBOX is the default because FIFO's "floaty" mouse was felt and the power
/// cost is unmeasured (ADR-044). Only FIFO is guaranteed; an unadvertised mode
/// leaves the engine's choice (`cordial_runtime::android::vulkan`).
///
/// [`PresentMode::Automatic`] leaves `CORDIAL_PRESENT_MODE` unset, the one
/// state in which a plugin's `CordialPresentMode` counts (ADR-007, ADR-020);
/// with no plugin it lands on MAILBOX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PresentMode {
    /// One image per refresh: no tearing, no wasted frames, and the latency of
    /// a queue. The power-saving choice, and not the default -- see above.
    Fifo,
    /// No queue, no tearing, where the driver advertises it. The default:
    /// responsive, and it costs power.
    #[default]
    Mailbox,
    /// Uncapped, unsynchronised, tears. The lowest latency there is.
    Immediate,
    /// No opinion, so a plugin may have one. Falls back to FIFO.
    Automatic,
}

impl PresentMode {
    /// Order matches the `AdwComboRow` model in `settings/general.rs`, as
    /// [`ThrottleWhen::index`] does.
    /// Mailbox is 0 because it is the default and the row lists it first.
    pub fn index(self) -> u32 {
        match self {
            PresentMode::Mailbox => 0,
            PresentMode::Fifo => 1,
            PresentMode::Immediate => 2,
            PresentMode::Automatic => 3,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            0 => PresentMode::Mailbox,
            1 => PresentMode::Fifo,
            2 => PresentMode::Immediate,
            _ => PresentMode::Automatic,
        }
    }

    /// The word for `CORDIAL_PRESENT_MODE`, or `None` for Automatic: only an
    /// absent variable keeps the launcher out of the decision.
    pub fn as_env(self) -> Option<&'static str> {
        match self {
            PresentMode::Fifo => Some("fifo"),
            PresentMode::Mailbox => Some("mailbox"),
            PresentMode::Immediate => Some("immediate"),
            PresentMode::Automatic => None,
        }
    }
}

/// One choice for both things Cordial can ask about graphics: which device it
/// says it is and how many cores its worker pools may use. It is not
/// established that Roblox tiers graphics off the identity (only `isTablet` has
/// been seen read, set only by [`GraphicsOptimization::MobileTier`]), and the
/// CPU modes are unmeasured (`cordial_runtime::flags`), so the default sets
/// neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsOptimization {
    /// The client's defaults: the `roblox-app` identity, the only one claiming no
    /// form factor, and the engine's own thread sizing. `roblox-app` was a choice
    /// of its own while the default was a Windows PC, so a saved one lands here.
    #[default]
    #[serde(alias = "roblox-app")]
    Balanced,
    /// `pc-windows-11`, the default until 2026-12-25, kept for a game that turns
    /// out to need it. It contradicts what a sign-in check's window says
    /// (ADR-063).
    WindowsPc,
    /// Claim an Android tablet, the only way to tell the engine it is mobile
    /// (`InitParams.isTablet`). Reported to break PC features; offered as the
    /// only route to mobile-tier defaults, not recommended.
    MobileTier,
    /// The default identity, plus
    /// [`cordial_runtime::flags::Performance::Throughput`]:
    /// more engine worker threads and parallel prerender.
    MoreCores,
    /// The default identity, plus
    /// [`cordial_runtime::flags::Performance::Latency`]:
    /// fewer threads and a smaller physics batch, for a machine short of cores.
    FewerCores,
}

impl GraphicsOptimization {
    /// Order matches the `AdwComboRow` model in `settings/general.rs`, on the same
    /// footing as [`ThrottleWhen::index`].
    pub fn index(self) -> u32 {
        match self {
            GraphicsOptimization::Balanced => 0,
            GraphicsOptimization::WindowsPc => 1,
            GraphicsOptimization::MobileTier => 2,
            GraphicsOptimization::MoreCores => 3,
            GraphicsOptimization::FewerCores => 4,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            0 => GraphicsOptimization::Balanced,
            1 => GraphicsOptimization::WindowsPc,
            2 => GraphicsOptimization::MobileTier,
            3 => GraphicsOptimization::MoreCores,
            _ => GraphicsOptimization::FewerCores,
        }
    }

    /// The `CORDIAL_DEVICE_PROFILE` value, or `None` for the client's default.
    /// An absent variable is the one state in which a plugin's
    /// `CordialDeviceProfile` counts.
    pub fn device_profile_env(self) -> Option<&'static str> {
        match self {
            GraphicsOptimization::Balanced | GraphicsOptimization::MoreCores | GraphicsOptimization::FewerCores => None,
            GraphicsOptimization::WindowsPc => Some("pc-windows-11"),
            GraphicsOptimization::MobileTier => Some("android-tablet"),
        }
    }

    /// The `CORDIAL_PERFORMANCE` value this mode wants, or `None` for the
    /// client's own default. Same reasoning as [`Self::device_profile_env`].
    pub fn performance_env(self) -> Option<&'static str> {
        match self {
            GraphicsOptimization::Balanced | GraphicsOptimization::WindowsPc | GraphicsOptimization::MobileTier => None,
            GraphicsOptimization::MoreCores => Some("throughput"),
            GraphicsOptimization::FewerCores => Some("latency"),
        }
    }
}

/// The profile used when none is chosen. ADR-012's migration put existing
/// storage at `profiles/default`, so another name would present as logged out.
pub const DEFAULT_PROFILE: &str = "default";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    pub appearance: AppearanceScheme,
    /// How tall the game window's header bar is. See [`TitleBar`].
    pub title_bar: TitleBar,
    /// Where the Roblox build is, when the user has pinned it. Empty is the
    /// normal state and means "look every time" — see `install::locate`, which
    /// explains why a remembered answer is the wrong thing to store here.
    pub roblox: crate::install::RobloxInstall,
    /// Which profile an instance started from this shell runs. ADR-012: a
    /// profile is storage, an instance is a window, and one profile is held by
    /// at most one instance.
    pub profile: String,
    /// Ask Feral GameMode to raise the CPU governor, priority and GPU profile
    /// and hold off the screensaver while the client runs. On by default, as it
    /// costs nothing without gamemoded; `false` becomes `CORDIAL_GAMEMODE=0`.
    pub gamemode: bool,
    /// When Cordial stops defeating the engine's idle throttle. See
    /// [`ThrottleWhen`], which carries the whole of the reasoning.
    #[serde(default)]
    pub throttle: ThrottleWhen,
    /// Whether the desktop's pointer acceleration reaches the camera. See
    /// [`PointerAcceleration`], which carries the reasoning and the reason
    /// there is no "never".
    #[serde(default)]
    pub pointer_acceleration: PointerAcceleration,
    /// Whether games are told about a touchscreen. See [`Touchscreen`].
    #[serde(default)]
    pub touchscreen: Touchscreen,
    /// How soon a sound is heard. See [`SoundDelay`].
    #[serde(default)]
    pub sound_delay: SoundDelay,
    /// How sharply the game is drawn, in percent of the screen's resolution. One
    /// of [`RENDER_SCALES`].
    #[serde(deserialize_with = "render_scale")]
    pub render_scale: u32,
    /// Whether Cordial fetches a new Roblox build unasked, and over which
    /// connections. Two fields to keep the file flat;
    /// `updater::update_settings` pairs them.
    pub automatic_updates: cordial_update::settings::Automatic,
    pub download_on: cordial_update::settings::DownloadOn,
    /// The graphics backend offered to the engine, in
    /// `cordial_runtime::graphics::Backend`'s words, passed as
    /// `CORDIAL_GRAPHICS` since it is settled before the first `dlopen`.
    /// `"automatic"` is no user opinion, which lets a plugin have one
    /// (`graphics::resolve`).
    pub graphics: String,
    /// Which device Cordial claims to be and how many cores it asks for
    /// ([`GraphicsOptimization`]). Independent of `graphics`, which is about
    /// this machine's drivers.
    #[serde(default)]
    pub graphics_optimization_mode: GraphicsOptimization,
    /// The graphics card Roblox is shown, as `cordial_host_core::gpu::id` writes
    /// it, passed as `CORDIAL_GPU`. `None` is Automatic, which sets nothing.
    pub gpu: Option<String>,
    /// Which present mode the client asks for ([`PresentMode`]). A file without
    /// the key reads as MAILBOX, which is what those builds already did.
    #[serde(default)]
    pub present_mode: PresentMode,
    /// Whether Cordial reads `/dev/input/js*` and tells Roblox about pads. Off
    /// is for wrong button glyphs (`gamepadType` is not established, Sober
    /// #584, #1810) or a device `gamepad::is_a_controller` wrongly accepts.
    ///
    /// No `#[serde(default)]` on this field: a field-level one would use
    /// `false` and turn controllers off for every existing install.
    pub gamepad: bool,
    /// Quit the client when the user leaves a game for the home screen. Off by
    /// default, since closing a session unasked is the least reversible thing
    /// Cordial does. Keyed on the engine's `leaveUGCGameInternal`, not a
    /// disconnect (`cordial_runtime::game_log`).
    pub close_on_leave: bool,
    /// Plugin folders being worked on, each the one with `plugin.json`. Empty
    /// means developer mode off. Passed as `CORDIAL_UNPACKED_PLUGINS`; they
    /// reload as edited.
    #[serde(default)]
    pub unpacked_plugins: Vec<String>,
    /// Pass the browser's sign-in ticket to the engine when launching from a
    /// roblox.com link. Off by default: it moves a live one-time credential and
    /// whether the engine takes it is unverified (`cordial_runtime::deeplink`).
    /// Forwarding only: browser account routing redeems the ticket separately
    /// (`CORDIAL_BROWSER_ACCOUNT_ROUTING=0` disables that; ADR-035).
    #[serde(default)]
    pub carry_launch_ticket: bool,
    pub mangohud: bool,
    /// Sharpen and anti-alias with vkBasalt's implicit layer, guarded and off
    /// by default like `mangohud` (`launch::vkbasalt_layer`). Turning it on
    /// writes a per-profile `vkBasalt.conf` once and never overwrites one
    /// (`launch::vkbasalt_config_path`).
    #[serde(default)]
    pub vkbasalt: bool,
    /// A program to start the client behind, as typed (`prime-run`), split into
    /// words and never given to a shell (`launch_wrapper`). Empty is no
    /// wrapper.
    #[serde(default)]
    pub launch_wrapper: String,
    /// `NAME=value` words added to the client's environment, as typed. The
    /// names Cordial sets for correctness are refused (`launch_wrapper`).
    #[serde(default)]
    pub launch_env: String,
    /// The fullscreen accelerator in GTK syntax, configurable because some
    /// keyboards cannot deliver F11. Empty disables it.
    #[serde(default = "default_fullscreen_accel")]
    pub fullscreen_accel: String,
    /// The directory the Marketplace reads
    /// ([`cordial_plugins::source::LocalFileSource`]: `index.json`, optional
    /// `index.json.minisig`, `archives/`). Set only by the user, never
    /// defaulted, since ADR-014 names no index host. Machine-wide like `roblox`
    /// (ADR-013).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marketplace_index_dir: Option<PathBuf>,
    /// The OpenXR runtime for "Play in VR": absent for the system's, a detected
    /// id (`crate::vr::detect`) or a manifest path. Machine-wide (ADR-013),
    /// passed per launch in `XR_RUNTIME_JSON`, never written to
    /// `active_runtime.json` (ADR-053).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vr_openxr_runtime: Option<String>,
    /// Which runtime Play starts: absent or `android` for the built-in one,
    /// `rosemary` for Cordial (rosemary) (ADR-066). Machine-wide, applied at the
    /// next Play. Anything else falls back to Android.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_runtime: Option<String>,
    /// The kept macOS build Cordial (rosemary) runs instead of the newest, as an
    /// upload key. Absent follows the newest. Machine-wide like `game_runtime`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rosemary_build: Option<String>,
    /// The base64 minisign key the Marketplace checks the index signature
    /// against. Cordial ships none (`cordial_plugins::sign`); without a
    /// verifying key an index lists but cannot install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marketplace_public_key: Option<String>,
    /// Whether the launcher's logo is a solid one with the player's character on
    /// it (ADR-084). No `#[serde(default)]` here, for the reason at `gamepad`.
    pub logo_3d: bool,
    pub launcher_layout: LauncherLayout,
    /// Whether `multi_instance_warning` was accepted. Here rather than per
    /// profile, or creating the second profile it warns about would fire it
    /// again.
    #[serde(default)]
    pub multi_instance_warning_seen: bool,
}

fn default_fullscreen_accel() -> String {
    "F11".to_string()
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            appearance: AppearanceScheme::default(),
            title_bar: TitleBar::default(),
            roblox: crate::install::RobloxInstall::default(),
            profile: DEFAULT_PROFILE.to_string(),
            automatic_updates: cordial_update::settings::Automatic::default(),
            download_on: cordial_update::settings::DownloadOn::default(),
            gamemode: true,
            throttle: ThrottleWhen::default(),
            pointer_acceleration: PointerAcceleration::default(),
            touchscreen: Touchscreen::default(),
            sound_delay: SoundDelay::default(),
            render_scale: 100,
            graphics: "automatic".to_string(),
            graphics_optimization_mode: GraphicsOptimization::default(),
            gpu: None,
            present_mode: PresentMode::default(),
            gamepad: true,
            close_on_leave: false,
            unpacked_plugins: Vec::new(),
            carry_launch_ticket: false,
            mangohud: false,
            vkbasalt: false,
            launch_wrapper: String::new(),
            launch_env: String::new(),
            fullscreen_accel: default_fullscreen_accel(),
            marketplace_index_dir: None,
            vr_openxr_runtime: None,
            game_runtime: None,
            rosemary_build: None,
            marketplace_public_key: None,
            logo_3d: true,
            launcher_layout: LauncherLayout::default(),
            multi_instance_warning_seen: false,
        }
    }
}

/// `CORDIAL_SHELL_CONFIG` overrides the path, for tests and side-by-side
/// configs.
pub fn path() -> PathBuf {
    std::env::var_os("CORDIAL_SHELL_CONFIG").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(std::env::temp_dir)
            .join("cordial/shell.json")
    })
}

/// Load the config, or the defaults if missing or not JSON; [`save`] keeps a
/// copy of a file that was not.
pub fn load(path: &Path) -> ShellConfig {
    with_command_line(load_file(path))
}

fn load_file(path: &Path) -> ShellConfig {
    let Ok(text) = std::fs::read_to_string(path) else {
        return ShellConfig::default();
    };
    parse(&text).unwrap_or_else(|e| {
        tracing::warn!(target: "settings", "{} is not usable ({e}); using defaults", path.display());
        ShellConfig::default()
    })
}

/// The settings in `text`, or an error when it is not a JSON object. An
/// unreadable value costs only its own setting; failing the whole document
/// reset every setting and the next save wrote that over them.
pub fn parse(text: &str) -> serde_json::Result<ShellConfig> {
    use serde_json::{Map, Value};
    if let Ok(config) = serde_json::from_str(text) {
        return Ok(config);
    }
    let mut known = Map::new();
    for (key, value) in serde_json::from_str::<Map<String, Value>>(text)? {
        known.insert(key.clone(), value);
        if let Err(e) = serde_json::from_value::<ShellConfig>(Value::Object(known.clone())) {
            tracing::warn!(target: "settings", "{key} has a value this Cordial cannot use ({e}); using its default");
            known.remove(&key);
        }
    }
    serde_json::from_value(Value::Object(known))
}

/// `--set KEY=VALUE` from the command line, and the mark that nothing this
/// process does may reach `shell.json`. Applied inside [`load`], because
/// `launch::spawn` and `live` read the file themselves; only changing `main`'s
/// copy would show a setting the client never gets.
static COMMAND_LINE: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();

/// Make `settings` win over `shell.json` for this process and make [`save`] a
/// no-op. A `--profile` or `--set` is for one run, and several instances
/// (ADR-058) must not race to leave theirs in the file.
pub fn hold_unsaved(settings: Vec<(String, String)>) {
    let _ = COMMAND_LINE.set(settings);
}

fn with_command_line(config: ShellConfig) -> ShellConfig {
    let Some(settings) = COMMAND_LINE.get() else {
        return config;
    };
    // Already validated by `main` before this process went any further; a
    // failure here would be a setting that parsed once and does not now, and the
    // file's value is the safe thing to fall back on.
    with_overrides(&config, settings).unwrap_or(config)
}

/// Whether [`hold_unsaved`] has been called.
fn unsaved() -> bool {
    COMMAND_LINE.get().is_some()
}

/// The names `--set` accepts: every setting `shell.json` stores, as it spells it.
pub fn setting_keys() -> Vec<String> {
    SETTINGS.iter().map(|setting| setting.key.to_string()).collect()
}

/// `config` with one setting changed from typed text, read as JSON and else as
/// a bare string. The whole document is deserialised again, so the type check
/// is `shell.json`'s own.
pub fn with_override(config: &ShellConfig, key: &str, raw: &str) -> Result<ShellConfig, String> {
    use serde_json::Value;
    let Ok(Value::Object(doc)) = serde_json::to_value(config) else {
        return Err("the settings could not be read back".into());
    };
    if key == "profile" {
        return Err("the profile is chosen with --profile NAME, not --set".into());
    }
    // Not `doc`: an optional setting that is not set has no key there.
    if setting(key).is_none() {
        return Err(format!("{key:?} is not a setting; the settings are {}", setting_keys().join(", ")));
    }
    let candidates = [serde_json::from_str::<Value>(raw).ok(), Some(Value::String(raw.to_string()))];
    let mut last = String::new();
    for value in candidates.into_iter().flatten() {
        let mut trial = doc.clone();
        trial.insert(key.to_string(), value);
        match serde_json::from_value::<ShellConfig>(Value::Object(trial)) {
            Ok(changed) => return Ok(changed),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("{key}={raw}: {last}"))
}

/// [`with_override`] for each in turn.
pub fn with_overrides(config: &ShellConfig, settings: &[(String, String)]) -> Result<ShellConfig, String> {
    let mut config = config.clone();
    for (key, raw) in settings {
        config = with_override(&config, key, raw)?;
    }
    Ok(config)
}

pub fn save(path: &Path, config: &ShellConfig) -> std::io::Result<()> {
    if unsaved() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(config).expect("ShellConfig always serialises");
    // Beside it and renamed over it, never written in place: `fs::write`
    // truncates first, so a full disk or a kill mid-write left a cut-off file,
    // `load` read that as "use the defaults", and the next save made it so.
    let tmp = path.with_extension("json.new");
    if let Err(e) = std::fs::write(&tmp, text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // A file that is not JSON was read as the defaults, so this save is about to
    // replace settings nobody has seen. One missing comma is easy to put back.
    let unreadable = std::fs::read(path)
        .is_ok_and(|old| serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&old).is_err());
    if unreadable {
        let kept = path.with_extension("json.broken");
        match std::fs::rename(path, &kept) {
            Ok(()) => tracing::warn!(
                target: "settings", "{} could not be read; kept as {}", path.display(), kept.display()
            ),
            Err(e) => tracing::warn!(target: "settings", "could not keep the unreadable {}: {e}", path.display()),
        }
    }
    std::fs::rename(&tmp, path)
}

/// Every setting moved off its default. No `..Default::default()`: a new field
/// does not compile until it is here, and so until `settings_table`'s test sees it.
#[cfg(test)]
pub(crate) fn every_setting_changed() -> ShellConfig {
    ShellConfig {
        appearance: AppearanceScheme::Dark,
        title_bar: TitleBar::Hidden,
        roblox: crate::install::RobloxInstall { apk: Some("/apk/base.apk".into()) },
        profile: "other".into(),
        gamemode: false,
        throttle: ThrottleWhen::Unfocused,
        pointer_acceleration: PointerAcceleration::UnlockedCursor,
        touchscreen: Touchscreen::Always,
        sound_delay: SoundDelay::Lowest,
        render_scale: 75,
        automatic_updates: cordial_update::settings::Automatic::Manual,
        download_on: cordial_update::settings::DownloadOn { metered: true },
        graphics: "gles".into(),
        graphics_optimization_mode: GraphicsOptimization::MobileTier,
        gpu: Some("10de:2882@0000:01:00.0".into()),
        present_mode: PresentMode::Fifo,
        gamepad: false,
        close_on_leave: true,
        unpacked_plugins: vec!["/plugins/a".into(), "/plugins/b".into()],
        carry_launch_ticket: true,
        mangohud: true,
        vkbasalt: true,
        launch_wrapper: "env".into(),
        launch_env: "CHANGED_BY=launch_env".into(),
        fullscreen_accel: "F10".into(),
        marketplace_index_dir: Some("/index".into()),
        vr_openxr_runtime: Some("wivrn".into()),
        game_runtime: Some("rosemary".into()),
        rosemary_build: Some("version-0123".into()),
        marketplace_public_key: Some("key".into()),
        logo_3d: false,
        launcher_layout: LauncherLayout::PlayerCard,
        multi_instance_warning_seen: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("cordial-shell-config-test");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn the_throttle_row_and_the_stored_word_agree() {
        // The `AdwComboRow` seam, and the word the client parses, checked
        // together — they are two encodings of the same three states and
        // nothing else would notice them drifting apart.
        for w in [ThrottleWhen::Visible, ThrottleWhen::Unfocused, ThrottleWhen::Off] {
            assert_eq!(ThrottleWhen::from_index(w.index()), w);
        }
        assert_eq!(ThrottleWhen::default(), ThrottleWhen::Visible);
        assert_eq!(ThrottleWhen::Visible.as_str(), "visible");
        assert_eq!(ThrottleWhen::Unfocused.as_str(), "unfocused");
        assert_eq!(ThrottleWhen::Off.as_str(), "off");
    }

    #[test]
    fn the_touchscreen_words_are_the_ones_the_client_parses() {
        assert_eq!(ShellConfig::default().touchscreen.as_env(), None);
        let base = ShellConfig::default();
        for word in ["never", "always"] {
            assert_eq!(with_override(&base, "touchscreen", word).unwrap().touchscreen.as_env(), Some(word));
        }
    }

    #[test]
    fn a_setting_is_typed_the_way_shell_json_types_it() {
        let base = ShellConfig::default();
        // A bool, an enum spelled as its stored word, and a plain string.
        assert!(with_override(&base, "mangohud", "true").unwrap().mangohud);
        assert_eq!(with_override(&base, "present_mode", "fifo").unwrap().present_mode, PresentMode::Fifo);
        assert_eq!(with_override(&base, "graphics", "vulkan").unwrap().graphics, "vulkan");
        // A string setting that happens to look like a number is still a string.
        assert_eq!(with_override(&base, "graphics", "123").unwrap().graphics, "123");
        // Nothing else about the config moves.
        let changed = with_override(&base, "mangohud", "true").unwrap();
        assert_eq!(ShellConfig { mangohud: false, ..changed }.profile, base.profile);
    }

    #[test]
    fn a_wrong_value_or_name_is_refused_with_what_would_have_been_right() {
        let base = ShellConfig::default();
        let e = with_override(&base, "mangohud", "yes").unwrap_err();
        assert!(e.contains("mangohud=yes"), "{e}");
        let e = with_override(&base, "present_mode", "warp").unwrap_err();
        assert!(e.contains("fifo"), "serde names the variants it knows: {e}");
        let e = with_override(&base, "mangohood", "true").unwrap_err();
        assert!(e.contains("mangohud") && e.contains("present_mode"), "the valid names are listed: {e}");
        // The profile has a flag of its own, with its own validation.
        assert!(with_override(&base, "profile", "x").unwrap_err().contains("--profile"));
    }

    #[test]
    fn an_optional_setting_that_is_not_set_yet_can_be_set() {
        let base = ShellConfig::default();
        assert_eq!(base.game_runtime, None);
        let changed = with_override(&base, "game_runtime", "rosemary").unwrap();
        assert_eq!(changed.game_runtime.as_deref(), Some("rosemary"));
        assert!(setting_keys().iter().any(|key| key == "game_runtime"));
    }

    #[test]
    fn every_listed_setting_can_be_set_to_its_own_default() {
        // The listing and the setter must agree on what a setting is, or `--set`
        // would advertise keys it then refuses.
        let base = ShellConfig::default();
        let doc = serde_json::to_value(&base).unwrap();
        for key in setting_keys() {
            if key == "profile" {
                continue;
            }
            let raw = serde_json::to_string(&doc[&key]).unwrap();
            with_override(&base, &key, &raw).unwrap_or_else(|e| panic!("{key}: {e}"));
        }
    }

    #[test]
    fn an_older_config_without_a_throttle_row_gets_the_visible_default() {
        // The row is new, so every existing shell.json lacks it. Landing on
        // anything but Visible would change behaviour for people who never
        // opened the setting.
        let p = scratch("no-throttle.json");
        std::fs::write(&p, br#"{"appearance":"dark","gamemode":true}"#).unwrap();
        assert_eq!(load(&p).throttle, ThrottleWhen::Visible);
    }

    #[test]
    fn a_missing_file_defaults_to_system() {
        let p = scratch("missing.json");
        let _ = std::fs::remove_file(&p);
        assert_eq!(load(&p).appearance, AppearanceScheme::System);
    }

    #[test]
    fn a_malformed_file_falls_back_to_defaults_rather_than_refusing_to_start() {
        let p = scratch("malformed.json");
        std::fs::write(&p, "{not json").unwrap();
        assert_eq!(load(&p).appearance, AppearanceScheme::System);
    }

    #[test]
    fn one_value_this_cordial_does_not_know_costs_only_that_setting() {
        let p = scratch("unknown-value.json");
        let mut written = serde_json::to_value(every_setting_changed()).unwrap();
        written["appearance"] = "sepia".into();
        written["gamepad"] = 3.into();
        written["not_a_setting"] = "kept out".into();
        std::fs::write(&p, written.to_string()).unwrap();

        let want = ShellConfig {
            appearance: ShellConfig::default().appearance,
            gamepad: ShellConfig::default().gamepad,
            ..every_setting_changed()
        };
        let got = load(&p);
        assert_eq!(serde_json::to_value(&got).unwrap(), serde_json::to_value(&want).unwrap());

        // It was JSON, so there is nothing to put aside.
        save(&p, &got).unwrap();
        assert!(!p.with_extension("json.broken").exists());
    }

    #[test]
    fn a_file_that_is_not_json_is_kept_beside_the_one_that_replaces_it() {
        let p = scratch("syntax-error.json");
        let kept = p.with_extension("json.broken");
        let _ = std::fs::remove_file(&kept);
        let typed = r#"{"appearance":"dark" "gamemode":false}"#;
        std::fs::write(&p, typed).unwrap();

        save(&p, &load(&p)).unwrap();
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), typed);

        // Once: the next save finds a readable file and leaves the copy alone.
        save(&p, &ShellConfig::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), typed);
    }

    #[test]
    fn a_saved_roblox_app_identity_is_the_default_now_and_windows_is_still_a_choice() {
        // `roblox-app` was its own entry while the default was a Windows PC.
        let mode = |text: &str| parse(text).expect("an object").graphics_optimization_mode;
        assert_eq!(mode(r#"{"graphics_optimization_mode": "roblox-app"}"#), GraphicsOptimization::Balanced);
        assert_eq!(GraphicsOptimization::Balanced.device_profile_env(), None);
        let windows = mode(r#"{"graphics_optimization_mode": "windows-pc"}"#);
        assert_eq!(windows.device_profile_env(), Some("pc-windows-11"));
        for index in 0..5 {
            assert_eq!(GraphicsOptimization::from_index(index).index(), index);
        }
    }

    #[test]
    fn a_saved_choice_round_trips() {
        let p = scratch("roundtrip.json");
        save(&p, &ShellConfig { appearance: AppearanceScheme::Dark, ..Default::default() }).unwrap();
        assert_eq!(load(&p).appearance, AppearanceScheme::Dark);
    }

    #[test]
    fn a_config_with_every_setting_changed_loads_and_saves_back_unchanged() {
        let p = scratch("every-setting.json");
        save(&p, &every_setting_changed()).unwrap();
        let written = std::fs::read_to_string(&p).unwrap();
        let stored: serde_json::Value = serde_json::from_str(&written).unwrap();
        let default = serde_json::to_value(ShellConfig::default()).unwrap();
        for (key, value) in stored.as_object().unwrap() {
            assert_ne!(default.get(key), Some(value), "{key} is still at its default, so this proves nothing about it");
        }
        save(&p, &load(&p)).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), written);
    }

    #[test]
    fn an_unusable_render_scale_is_native_and_costs_no_other_setting() {
        let p = scratch("render-scale.json");
        for (stored, expected) in [("75", 75), ("200", 200), ("0", 100), ("75.5", 100), ("\"big\"", 100), ("null", 100)]
        {
            std::fs::write(&p, format!(r#"{{"appearance":"dark","render_scale":{stored}}}"#)).unwrap();
            let config = load(&p);
            assert_eq!((config.render_scale, config.appearance), (expected, AppearanceScheme::Dark), "{stored}");
        }
    }

    #[test]
    fn a_config_written_before_the_roblox_fields_existed_still_loads() {
        // Everyone who has run this shell may have a `shell.json` holding only
        // `appearance`.
        let p = scratch("older-schema.json");
        std::fs::write(&p, r#"{"appearance":"dark"}"#).unwrap();
        let config = load(&p);
        assert_eq!(config.appearance, AppearanceScheme::Dark);
        assert_eq!(config.profile, DEFAULT_PROFILE);
        assert_eq!(config.roblox, crate::install::RobloxInstall::default());
        // The performance fields are newer still, and the same argument
        // applies to them: everybody's shell.json predates them.
        assert!(config.gamemode, "an older config must still get GameMode's default");
        assert!(!config.mangohud);
        assert!(!config.vkbasalt, "vkbasalt is newer still and every existing shell.json predates it");
    }

    #[test]
    fn a_layout_from_a_newer_cordial_is_the_shelf_and_the_rest_is_kept() {
        let p = scratch("newer-layout.json");
        std::fs::write(&p, r#"{"launcher_layout": "carousel", "profile": "kept", "mangohud": true}"#).unwrap();
        let config = load(&p);
        assert_eq!(config.launcher_layout, LauncherLayout::Shelf);
        assert_eq!((config.profile.as_str(), config.mangohud), ("kept", true));
    }

    #[test]
    fn the_update_settings_round_trip() {
        // Same shape as `a_saved_choice_round_trips`, for the same reason: a
        // control that accepts a choice and does not keep it is worse than one
        // that refuses, because the user finds out a launch later.
        use cordial_update::settings::{Automatic, DownloadOn};
        let p = scratch("updates.json");
        save(
            &p,
            &ShellConfig {
                automatic_updates: Automatic::Manual,
                download_on: DownloadOn { metered: true },
                ..Default::default()
            },
        )
        .unwrap();
        let back = load(&p);
        assert_eq!(back.automatic_updates, Automatic::Manual);
        assert!(back.download_on.metered);
    }

    #[test]
    fn a_config_written_before_the_update_settings_existed_gets_their_defaults() {
        // Everybody's shell.json predates these three controls, and a launcher
        // that refuses to start over a field it has just invented is a worse
        // failure than any it exists to report.
        use cordial_update::settings::Automatic;
        let p = scratch("pre-updates.json");
        std::fs::write(&p, r#"{"appearance":"dark","profile":"default"}"#).unwrap();
        let config = load(&p);
        assert_eq!(config.automatic_updates, Automatic::Background);
        assert!(!config.download_on.metered, "a data allowance is not the default to spend");
    }

    #[test]
    fn the_performance_switches_round_trip() {
        // Both directions, because both defaults are worth being able to
        // reverse and a setting that only saves the value it already had would
        // pass a one-way test.
        let p = scratch("performance.json");
        save(&p, &ShellConfig { gamemode: false, mangohud: true, vkbasalt: true, ..Default::default() }).unwrap();
        let back = load(&p);
        assert!(!back.gamemode);
        assert!(back.mangohud);
        assert!(back.vkbasalt);
    }

    #[test]
    fn the_roblox_apk_round_trips() {
        let p = scratch("roblox.json");
        let mut config = ShellConfig::default();
        config.roblox.apk = Some(PathBuf::from("/somewhere/base.apk"));
        config.profile = "alt_account".into();
        save(&p, &config).unwrap();
        let back = load(&p);
        assert_eq!(back.roblox.apk, config.roblox.apk);
        assert_eq!(back.profile, "alt_account");
    }

    #[test]
    fn an_unanswered_portal_is_dark_rather_than_light() {
        // Unknown is dark: without a session bus `Default` rendered light on a
        // `prefer-dark` desktop.
        assert_eq!(system_scheme(None), libadwaita::ColorScheme::ForceDark);
    }

    #[test]
    fn a_desktop_that_answers_is_still_followed_live() {
        // `Default` alone keeps tracking changes, and forcing dark would take
        // light from somebody who chose it.
        for reported in [0, 1, 2] {
            assert_eq!(system_scheme(Some(reported)), libadwaita::ColorScheme::Default);
        }
    }

    /// Files written while the launcher still had an audio picker and a
    /// recorder carry keys that no longer exist. They must load, not reset the
    /// rest of the file.
    #[test]
    fn a_file_with_the_removed_audio_and_recording_keys_still_loads() {
        let p = scratch("removed-keys.json");
        std::fs::write(
            &p,
            r#"{"appearance":"dark","audio_output":"some-sink","audio_input":"a-mic","record_session":true,"record_audio":true}"#,
        )
        .unwrap();
        assert_eq!(load(&p).appearance, AppearanceScheme::Dark);
    }

    #[test]
    fn index_and_from_index_agree_with_each_other() {
        for scheme in [AppearanceScheme::Light, AppearanceScheme::Dark, AppearanceScheme::System] {
            assert_eq!(AppearanceScheme::from_index(scheme.index()), scheme);
        }
    }

    /// Controllers are on by default and the off switch round-trips. A
    /// field-level `#[serde(default)]` would make them off for every existing
    /// install.
    #[test]
    fn controllers_are_on_unless_the_switch_says_otherwise() {
        assert!(ShellConfig::default().gamepad, "a fresh install has controllers on");
        let older = r#"{"gamemode":true,"graphics":"automatic","mangohud":false}"#;
        let parsed: ShellConfig = serde_json::from_str(older).expect("an older shell.json must load");
        assert!(parsed.gamepad, "a config predating the key must not read as controllers off");
        let off: ShellConfig = serde_json::from_str(r#"{"gamepad":false}"#).unwrap();
        assert!(!off.gamepad, "an explicit false must survive");
    }

    /// The default is MAILBOX. A user found FIFO's mouse floaty and confirmed
    /// Mailbox fixed it; moving back wants a power measurement first.
    #[test]
    fn a_fresh_install_is_responsive_rather_than_frugal() {
        assert_eq!(ShellConfig::default().present_mode, PresentMode::Mailbox);
        assert_eq!(PresentMode::default().as_env(), Some("mailbox"));
    }

    /// Automatic must send nothing, or ADR-020's plugin path is unreachable.
    #[test]
    fn automatic_sends_no_variable_at_all() {
        assert_eq!(PresentMode::Automatic.as_env(), None);
        for mode in [PresentMode::Fifo, PresentMode::Mailbox, PresentMode::Immediate] {
            assert!(mode.as_env().is_some(), "{mode:?} must name itself to the client");
        }
    }

    /// The combo's positions and the enum must not drift: only the list order
    /// in `settings/general.rs` ties them.
    #[test]
    fn present_mode_survives_the_combo_row_round_trip() {
        for mode in [PresentMode::Fifo, PresentMode::Mailbox, PresentMode::Immediate, PresentMode::Automatic] {
            assert_eq!(PresentMode::from_index(mode.index()), mode);
        }
    }

    /// A `shell.json` from a Cordial that predates this key must still load,
    /// and must read as FIFO rather than refusing to parse.
    #[test]
    fn an_older_config_without_the_key_keeps_the_feel_it_had() {
        let older = r#"{"gamemode":true,"graphics":"automatic","mangohud":false}"#;
        let parsed: ShellConfig = serde_json::from_str(older).expect("an older shell.json must load");
        assert_eq!(parsed.present_mode, PresentMode::Mailbox);
    }

    /// The Frame rate row writes a FastFlag now and not this key. A
    /// `shell.json` that still carries the key, in any spelling an earlier build
    /// wrote, must load and have it ignored rather than fail to parse.
    #[test]
    fn a_config_that_still_has_the_removed_frame_rate_limit_key_loads() {
        for old in [
            r#"{"frame_rate_limit":"cap240"}"#,
            r#"{"frame_rate_limit":"unlimited"}"#,
            r#"{"frame_rate_limit":"display"}"#,
        ] {
            serde_json::from_str::<ShellConfig>(old).unwrap_or_else(|e| panic!("{old}: {e}"));
        }
    }

    /// A saved config no longer carries the removed key, so a downgrade does not
    /// find a stale cap.
    #[test]
    fn a_saved_config_does_not_write_the_removed_key() {
        let text = serde_json::to_string(&ShellConfig::default()).unwrap();
        assert!(!text.contains("frame_rate_limit"), "{text}");
    }

    /// An older `shell.json` must load, with the warning unseen.
    #[test]
    fn an_older_config_without_the_multi_instance_flag_has_not_seen_the_warning() {
        let older = r#"{"gamemode":true,"profile":"default"}"#;
        let parsed: ShellConfig = serde_json::from_str(older).expect("an older shell.json must load");
        assert!(!parsed.multi_instance_warning_seen);
    }

    #[test]
    fn accepting_the_multi_instance_warning_round_trips() {
        let p = scratch("multi-instance.json");
        save(&p, &ShellConfig { multi_instance_warning_seen: true, ..Default::default() }).unwrap();
        assert!(load(&p).multi_instance_warning_seen);
    }

    /// Needs a directory on a small filesystem it may fill, so it does not run
    /// by default: `unshare -rm` and a 64 KiB tmpfs is enough, see the commit.
    #[test]
    #[ignore = "fills the filesystem under CORDIAL_TEST_FULL_FS_DIR"]
    fn a_save_on_a_full_disk_keeps_the_previous_settings() {
        use std::io::Write;
        let dir = PathBuf::from(std::env::var("CORDIAL_TEST_FULL_FS_DIR").expect("set CORDIAL_TEST_FULL_FS_DIR"));
        let p = dir.join("shell.json");
        save(&p, &ShellConfig { profile: "mine".into(), gamemode: false, ..Default::default() }).unwrap();
        let mut filler = std::fs::File::create(dir.join("filler")).unwrap();
        while filler.write_all(&[0u8; 4096]).is_ok() {}
        drop(filler);

        let bigger =
            ShellConfig { profile: "mine".into(), unpacked_plugins: vec!["x".repeat(16 * 1024)], ..Default::default() };
        assert!(save(&p, &bigger).is_err(), "the disk is full, so the save has to fail");
        let after = load_file(&p);
        assert_eq!(after.profile, "mine", "the settings that were on disk are gone");
        assert!(!after.gamemode);
    }
}

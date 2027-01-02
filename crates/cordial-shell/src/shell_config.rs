//! Cordial's own shell preferences, apart from engine flags and plugin grants:
//! `$XDG_CONFIG_HOME/cordial/shell.json`, else `$HOME/.config`. A missing or
//! malformed file means the defaults, and one value this version does not know
//! costs only that setting.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use cordial_shell::i18n::noop;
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
        (LauncherLayout::Shelf, noop("Shelf")),
        (LauncherLayout::Sidebar, noop("Sidebar")),
        (LauncherLayout::Backdrop, noop("Backdrop")),
        (LauncherLayout::PlayerCard, noop("Player card")),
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
    pub const ALL: [(Touchscreen, &'static str); 3] = [
        (Touchscreen::Never, noop("Never")),
        (Touchscreen::Automatic, noop("Automatic")),
        (Touchscreen::Always, noop("Always")),
    ];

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

/// Which server a game started from the launcher joins (ADR-098).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ServerChoice {
    /// Roblox picks, as it does without Cordial.
    #[default]
    Roblox,
    FewestPlayers,
}

impl ServerChoice {
    /// In the order the row shows them.
    pub const ALL: [(ServerChoice, &'static str); 2] =
        [(ServerChoice::Roblox, noop("Roblox decides")), (ServerChoice::FewestPlayers, noop("Fewest players"))];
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
        [(SoundDelay::Normal, noop("Normal")), (SoundDelay::Low, noop("Low")), (SoundDelay::Lowest, noop("Lowest"))];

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
/// lags by the queue, and IMMEDIATE tears. [`PresentMode::Automatic`] leaves
/// `CORDIAL_PRESENT_MODE` unset, so a plugin's `CordialPresentMode` counts
/// (ADR-007, ADR-020); with none the client takes MAILBOX, because FIFO's
/// "floaty" mouse was felt (ADR-044). Only FIFO is guaranteed; an unadvertised
/// mode leaves the engine's choice (`cordial_runtime::android::vulkan`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PresentMode {
    /// No opinion, so a plugin may have one. A saved `"mailbox"`, which was a
    /// choice of its own, reads as this.
    #[default]
    #[serde(alias = "mailbox")]
    Automatic,
    /// One image per refresh: no tearing, no wasted frames, and the latency of
    /// a queue. The power-saving choice.
    Fifo,
    /// Uncapped, unsynchronised, tears. The lowest latency there is.
    Immediate,
}

impl PresentMode {
    /// Order matches the `AdwComboRow` model in `settings/graphics.rs`, as
    /// [`ThrottleWhen::index`] does.
    pub fn index(self) -> u32 {
        match self {
            PresentMode::Automatic => 0,
            PresentMode::Fifo => 1,
            PresentMode::Immediate => 2,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            1 => PresentMode::Fifo,
            2 => PresentMode::Immediate,
            _ => PresentMode::Automatic,
        }
    }

    /// The word for `CORDIAL_PRESENT_MODE`, or `None` for Automatic: only an
    /// absent variable keeps the launcher out of the decision.
    pub fn as_env(self) -> Option<&'static str> {
        match self {
            PresentMode::Automatic => None,
            PresentMode::Fifo => Some("fifo"),
            PresentMode::Immediate => Some("immediate"),
        }
    }
}

/// Which device Cordial says it is running on. It is not established that
/// Roblox tiers graphics off it (only `isTablet` has been seen read, set only
/// by [`GraphicsOptimization::MobileTier`]), so the default sets nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsOptimization {
    /// The `roblox-app` identity, the only one claiming no form factor. Saved
    /// `roblox-app`, `more-cores` and `fewer-cores` values all set it, so they land here.
    #[default]
    #[serde(alias = "roblox-app", alias = "more-cores", alias = "fewer-cores")]
    Balanced,
    /// `pc-windows-11`, for a game that turns out to need it. It contradicts what a
    /// sign-in check's window says (ADR-063).
    WindowsPc,
    /// Claim an Android tablet, the only way to tell the engine it is mobile
    /// (`InitParams.isTablet`). Reported to break PC features; offered as the
    /// only route to mobile-tier defaults, not recommended.
    MobileTier,
}

impl GraphicsOptimization {
    /// Order matches the `AdwComboRow` model in `settings/general.rs`, on the same
    /// footing as [`ThrottleWhen::index`].
    pub fn index(self) -> u32 {
        match self {
            GraphicsOptimization::Balanced => 0,
            GraphicsOptimization::WindowsPc => 1,
            GraphicsOptimization::MobileTier => 2,
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            1 => GraphicsOptimization::WindowsPc,
            2 => GraphicsOptimization::MobileTier,
            _ => GraphicsOptimization::Balanced,
        }
    }

    /// The `CORDIAL_DEVICE_PROFILE` value, or `None` for the client's default.
    /// An absent variable is the one state in which a plugin's
    /// `CordialDeviceProfile` counts.
    pub fn device_profile_env(self) -> Option<&'static str> {
        match self {
            GraphicsOptimization::Balanced => None,
            GraphicsOptimization::WindowsPc => Some("pc-windows-11"),
            GraphicsOptimization::MobileTier => Some("android-tablet"),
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
    /// Whether Latest passes over a Roblox build that Cordial's repository lists as not working
    /// (ADR-106). No `#[serde(default)]` here, for the reason at `gamepad`.
    pub avoid_broken_builds: bool,
    /// The graphics backend offered to the engine, in
    /// `cordial_runtime::graphics::Backend`'s words, passed as
    /// `CORDIAL_GRAPHICS` since it is settled before the first `dlopen`.
    /// `"automatic"` is no user opinion, which lets a plugin have one
    /// (`graphics::resolve`).
    pub graphics: String,
    /// Which device Cordial claims to be ([`GraphicsOptimization`]). Independent of `graphics`, which is about
    /// this machine's drivers.
    #[serde(default)]
    pub graphics_optimization_mode: GraphicsOptimization,
    /// The graphics card Roblox is shown, as `cordial_host_core::gpu::id` writes
    /// it, passed as `CORDIAL_GPU`. `None` is Automatic, which sets nothing.
    pub gpu: Option<String>,
    /// Which present mode the client asks for ([`PresentMode`]). A file without
    /// the key reads as Automatic, which the client takes as MAILBOX.
    #[serde(default)]
    pub present_mode: PresentMode,
    /// Whether early frames are held for an even beat (ADR-086). Off becomes
    /// `CORDIAL_FRAME_SPACING=0`; on leaves the client's automatic mode.
    pub frame_spacing: bool,
    /// Whether Cordial reads `/dev/input/js*` and tells Roblox about pads. Off is for
    /// wrong button glyphs (Sober #584, #1810) or a
    /// device `gamepad::is_a_controller` wrongly accepts.
    ///
    /// No `#[serde(default)]` on this field: a field-level one would use `false` and turn
    /// controllers off for every existing install.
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
    pub server: ServerChoice,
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
    /// Whether the daily usage count is sent (ADR-100). No `#[serde(default)]`
    /// here, for the reason at `gamepad`.
    pub usage_count: bool,
    /// Whether a report on each session's log is sent (ADR-101).
    #[serde(default)]
    pub send_logs: bool,
    /// Whether the AppImage has asked to be put in the app menu.
    #[serde(default)]
    pub app_menu_offered: bool,
    /// Whether the launcher says there is a newer release, where nothing else
    /// updates this copy (`new_release`).
    #[serde(default = "on")]
    pub new_release_notice: bool,
}

fn on() -> bool {
    true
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
            avoid_broken_builds: true,
            gamemode: true,
            throttle: ThrottleWhen::default(),
            pointer_acceleration: PointerAcceleration::default(),
            touchscreen: Touchscreen::default(),
            sound_delay: SoundDelay::default(),
            render_scale: 100,
            frame_spacing: true,
            graphics: "automatic".to_string(),
            graphics_optimization_mode: GraphicsOptimization::default(),
            gpu: None,
            present_mode: PresentMode::default(),
            gamepad: true,
            close_on_leave: false,
            unpacked_plugins: Vec::new(),
            mangohud: false,
            vkbasalt: false,
            launch_wrapper: String::new(),
            launch_env: String::new(),
            fullscreen_accel: default_fullscreen_accel(),
            marketplace_index_dir: None,
            vr_openxr_runtime: None,
            server: ServerChoice::default(),
            game_runtime: None,
            rosemary_build: None,
            marketplace_public_key: None,
            logo_3d: true,
            launcher_layout: LauncherLayout::default(),
            multi_instance_warning_seen: false,
            usage_count: true,
            send_logs: false,
            app_menu_offered: false,
            new_release_notice: true,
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
    // A file that cannot be read may have said no to the usage count (ADR-100).
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            let first = e.kind() == std::io::ErrorKind::NotFound;
            return ShellConfig { usage_count: first, new_release_notice: first, ..ShellConfig::default() };
        }
    };
    parse(&text).unwrap_or_else(|e| {
        tracing::warn!(target: "settings", "{} is not usable ({e}); using defaults", path.display());
        ShellConfig { usage_count: false, new_release_notice: false, ..ShellConfig::default() }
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
/// `launch::spawn` and `live_settings` read the file themselves; only changing `main`'s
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
        frame_spacing: false,
        automatic_updates: cordial_update::settings::Automatic::Manual,
        download_on: cordial_update::settings::DownloadOn { metered: true },
        avoid_broken_builds: false,
        graphics: "gles".into(),
        graphics_optimization_mode: GraphicsOptimization::MobileTier,
        gpu: Some("10de:2882@0000:01:00.0".into()),
        present_mode: PresentMode::Fifo,
        gamepad: false,
        close_on_leave: true,
        unpacked_plugins: vec!["/plugins/a".into(), "/plugins/b".into()],
        mangohud: true,
        vkbasalt: true,
        launch_wrapper: "env".into(),
        launch_env: "CHANGED_BY=launch_env".into(),
        fullscreen_accel: "F10".into(),
        marketplace_index_dir: Some("/index".into()),
        vr_openxr_runtime: Some("wivrn".into()),
        server: ServerChoice::FewestPlayers,
        game_runtime: Some("rosemary".into()),
        rosemary_build: Some("version-0123".into()),
        marketplace_public_key: Some("key".into()),
        logo_3d: false,
        launcher_layout: LauncherLayout::PlayerCard,
        multi_instance_warning_seen: true,
        usage_count: false,
        send_logs: true,
        app_menu_offered: true,
        new_release_notice: false,
    }
}

#[cfg(test)]
mod tests;

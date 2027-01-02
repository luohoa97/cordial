//! Every `shell.json` key, described once: when a change applies, the variable
//! the launch passes it in and why Cordial (rosemary) cannot use it. In the
//! library so the runtime's tests can check their list against it. To add one,
//! see "Adding a setting" in CONTRIBUTING.md.

use crate::i18n::noop;

/// When a change to a `shell.json` key reaches the thing it configures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applies {
    /// Sent to every running client of this shell, and in force within a
    /// moment. Exactly the keys in `cordial_protocol::settings::KEYS`.
    Live,
    /// Read by the shell itself, when it next needs the value. There is no
    /// running client to tell.
    Shell,
    /// The client reads it once at startup, or it decides what the client
    /// builds at startup. The Settings row says so.
    NextLaunch,
}

pub struct Setting {
    /// The `ShellConfig` field, and the name its Settings row carries.
    pub key: &'static str,
    pub applies: Applies,
    /// Why it applies then.
    pub why: &'static str,
    /// The one variable `launch.rs` passes it in. `None` for a setting the
    /// client is not told about, and for one that is not one variable; those
    /// have a comment here and are written out in `launch.rs`.
    pub env: Option<&'static str>,
    /// Why Cordial (rosemary) cannot honour it, shown under its greyed row
    /// (ADR-071).
    pub rosemary_cannot: Option<&'static str>,
}

pub fn setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "appearance",
        applies: Applies::Shell,
        why: "the shell's own theme, applied by the row itself",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "logo_3d",
        applies: Applies::Shell,
        why: "the row has the launcher's page look at it again",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "launcher_layout",
        applies: Applies::Shell,
        why: "the row has the launcher's page look at it again",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "title_bar",
        applies: Applies::Live,
        why: "the header bar is revealed, hidden or restyled on the game window in place; the window keeps its size, so the canvas takes the difference",
        env: Some("CORDIAL_TITLE_BAR"),
        rosemary_cannot: Some(noop("Rosemary draws its own window.")),
    },
    Setting {
        key: "roblox",
        applies: Applies::NextLaunch,
        why: "which build to run is located at launch",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "profile",
        applies: Applies::NextLaunch,
        why: "names the profile the next client runs",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "gamemode",
        applies: Applies::Live,
        why: "registration with gamemoded is per pid and can be made or withdrawn at any time",
        env: Some("CORDIAL_GAMEMODE"),
        rosemary_cannot: None,
    },
    Setting {
        key: "throttle",
        applies: Applies::Live,
        why: "the pump reads the policy every tick",
        env: Some("CORDIAL_THROTTLE"),
        rosemary_cannot: None,
    },
    Setting {
        key: "pointer_acceleration",
        applies: Applies::Live,
        why: "read on every locked-pointer motion event",
        env: Some("CORDIAL_POINTER_ACCEL"),
        rosemary_cannot: None,
    },
    Setting {
        key: "touchscreen",
        applies: Applies::NextLaunch,
        why: "the engine is told about the touchscreen once, while it starts",
        env: Some("CORDIAL_TOUCHSCREEN"),
        rosemary_cannot: Some(noop("Only the Android client is told about one.")),
    },
    Setting {
        key: "sound_delay",
        applies: Applies::NextLaunch,
        why: "Roblox sizes its own sound buffer from the block it is given when it opens its stream",
        env: Some("CORDIAL_AUDIO_LATENCY"),
        rosemary_cannot: Some(noop("Rosemary plays sound its own way.")),
    },
    Setting {
        key: "render_scale",
        applies: Applies::NextLaunch,
        why: "Roblox reads its interface density once, while it starts, and the two have to move together",
        env: Some("CORDIAL_RENDER_SCALE"),
        rosemary_cannot: Some(noop("Rosemary draws at its own size.")),
    },
    Setting {
        key: "frame_spacing",
        applies: Applies::NextLaunch,
        why: "the client reads it at its first present",
        env: Some("CORDIAL_FRAME_SPACING"),
        rosemary_cannot: Some(noop("Only the Android client takes it.")),
    },
    Setting {
        key: "automatic_updates",
        applies: Applies::Shell,
        why: "read by the shell when a check runs",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "avoid_broken_builds",
        applies: Applies::Shell,
        why: "read by the shell when a check runs",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "download_on",
        applies: Applies::Shell,
        why: "read by the shell when a download starts",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "graphics",
        applies: Applies::NextLaunch,
        why: "the backend is settled before the engine's first dlopen of libvulkan",
        env: Some("CORDIAL_GRAPHICS"),
        rosemary_cannot: Some(noop("Rosemary translates Metal itself, so there is no backend to choose.")),
    },
    Setting {
        key: "graphics_optimization_mode",
        applies: Applies::NextLaunch,
        why: "the device profile is read during engine initialisation",
        // Not for a VR launch, so written out in `launch.rs`.
        env: None,
        rosemary_cannot: Some(noop("Tunes the Android phone build.")),
    },
    Setting {
        key: "gpu",
        applies: Applies::NextLaunch,
        why: "the card is settled before Vulkan or OpenGL ES starts",
        env: Some("CORDIAL_GPU"),
        rosemary_cannot: Some(noop("Only the Android client takes it so far.")),
    },
    Setting {
        key: "present_mode",
        applies: Applies::NextLaunch,
        why: "a field of the swapchain, and Cordial never rebuilds a swapchain: the engine does, when the extent it reads changes, and nothing in Cordial can ask for one at the same size",
        env: Some("CORDIAL_PRESENT_MODE"),
        rosemary_cannot: Some(noop("Handled inside Rosemary.")),
    },
    Setting {
        key: "gamepad",
        applies: Applies::Live,
        why: "the pump polls it each tick; switching off sends the engine a disconnect for every announced pad, the same call an unplugged one gets",
        env: Some("CORDIAL_GAMEPAD"),
        rosemary_cannot: Some(noop("Rosemary passes every connected controller to Roblox itself; this switch is for the Android client's experimental support.")),
    },
    Setting {
        key: "close_on_leave",
        applies: Applies::Live,
        why: "consulted when the engine's log reports leaving a game",
        env: Some("CORDIAL_CLOSE_ON_LEAVE"),
        rosemary_cannot: None,
    },
    Setting {
        key: "unpacked_plugins",
        applies: Applies::NextLaunch,
        why: "the folder list is an environment variable of the client, and the hot-swap reconciler is built never to see unpacked plugins (ADR-038); edits inside a listed folder already reload",
        env: Some("CORDIAL_UNPACKED_PLUGINS"),
        rosemary_cannot: None,
    },
    Setting {
        key: "mangohud",
        applies: Applies::NextLaunch,
        why: "a Vulkan layer, loaded at instance creation",
        // The layer's own two variables, and only when it is installed.
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "vkbasalt",
        applies: Applies::NextLaunch,
        why: "a Vulkan layer, loaded at instance creation",
        // As for `mangohud`.
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "launch_wrapper",
        applies: Applies::NextLaunch,
        why: "the client is started behind it",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "launch_env",
        applies: Applies::NextLaunch,
        why: "variables of the client",
        // The user's own names.
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "fullscreen_accel",
        applies: Applies::NextLaunch,
        why: "bound when the launcher window is built; no Settings row",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "marketplace_index_dir",
        applies: Applies::Shell,
        why: "read when the Plugins page loads",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "marketplace_public_key",
        applies: Applies::Shell,
        why: "read when the Plugins page loads",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "vr_openxr_runtime",
        applies: Applies::NextLaunch,
        why: "an OpenXR session is opened with the runtime the client started with",
        // `XR_RUNTIME_JSON`, which is the OpenXR loader's: only for a VR launch,
        // with the manifest `vr.rs` finds for the choice stored here.
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "server",
        applies: Applies::Shell,
        why: "the launcher picks the server before it starts the game",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "game_runtime",
        applies: Applies::NextLaunch,
        why: "decides which client Play starts",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "rosemary_build",
        applies: Applies::NextLaunch,
        why: "which macOS build to run is located at launch",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "multi_instance_warning_seen",
        applies: Applies::Shell,
        why: "shell state, not a setting",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "usage_count",
        applies: Applies::Shell,
        why: "read by the shell when it starts",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "send_logs",
        applies: Applies::Shell,
        why: "read by the shell when it starts",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "app_menu_offered",
        applies: Applies::Shell,
        why: "shell state, not a setting",
        env: None,
        rosemary_cannot: None,
    },
    Setting {
        key: "new_release_notice",
        applies: Applies::Shell,
        why: "read by the shell when it starts",
        env: None,
        rosemary_cannot: None,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_settings_share_a_key_or_a_variable() {
        let keys = SETTINGS.iter().map(|s| s.key);
        let vars = SETTINGS.iter().filter_map(|s| s.env);
        for mut names in [keys.collect::<Vec<_>>(), vars.collect()] {
            names.sort_unstable();
            for pair in names.windows(2) {
                assert_ne!(pair[0], pair[1], "listed twice");
            }
        }
    }
}

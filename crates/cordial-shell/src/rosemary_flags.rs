//! The profile's FastFlags and frame rate limit, handed to the macOS client.
//!
//! The macOS engine reads `Contents/MacOS/ClientSettings/ClientAppSettings.json`
//! inside the application bundle and logs `LoadClientSettingsFromLocal` with
//! what it found. Measured on 2026-12-19 against 0.751.0: with
//! `{"FLogGraphics":"6"}` in that file the client's log carried 524 `FLog::Graphics`
//! lines, and 33 without it. So a flag written here reaches the engine, and one
//! file serves what the Android client takes from `flags.json`.
//!
//! Only the profile's own `flags.json` and the frame rate row are staged.
//! Cordial's built-in flag set and its performance modes are tuned for the
//! Android build's Vulkan renderer and are deliberately left out: a flag
//! the macOS engine reads differently would be a silent change.
//!
//! The bundle is shared by every profile that uses the same build, so the file
//! is rewritten at each launch, and removed when this profile has nothing to
//! say, rather than left for the next profile to inherit.
//!
//! INFERRED: whether every flag name is honoured (the engine drops names it
//! does not know, as on Android) and whether a `DF` flag changes live.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::frame_rate_limit::FrameRateLimit;

/// Where the engine looks, inside the bundle.
pub fn path_in(app: &Path) -> PathBuf {
    app.join("Contents").join("MacOS").join("ClientSettings").join("ClientAppSettings.json")
}

/// The flags this profile asks for: its own file, plus the frame limit unless
/// the file already names the same flag.
pub fn wanted(user_flags: Option<&str>, limit: FrameRateLimit) -> Result<BTreeMap<String, String>, String> {
    let mut values = match user_flags {
        Some(text) => cordial_plugins::flag_document::parse(text)?,
        None => BTreeMap::new(),
    };
    if let Ok(fps) = limit.as_env().parse::<u32>() {
        values.entry("DFIntTaskSchedulerTargetFps".to_string()).or_insert_with(|| fps.to_string());
    }
    Ok(values)
}

/// Write, or remove, the bundle's settings file. Returns how many flags it
/// now carries.
pub fn stage(app: &Path, profile_dir: &Path, limit: FrameRateLimit) -> Result<usize, String> {
    let user = std::fs::read_to_string(cordial_plugins::flag_document::path_in(profile_dir)).ok();
    let values = wanted(user.as_deref(), limit)?;
    let path = path_in(app);
    if values.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(0),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(format!("could not remove {}: {e}", path.display())),
        };
    }
    let dir = path.parent().ok_or("no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    let text = serde_json::to_string(&values).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(values.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_users_flags_pass_through_and_a_cap_adds_the_scheduler_flag() {
        let v = wanted(Some(r#"{"FLogGraphics": 6, "FFlagX": true}"#), FrameRateLimit::Cap144).unwrap();
        assert_eq!(v["FLogGraphics"], "6");
        assert_eq!(v["FFlagX"], "true");
        assert_eq!(v["DFIntTaskSchedulerTargetFps"], "144");
    }

    #[test]
    fn a_flag_the_user_set_beats_the_frame_rate_row() {
        let v = wanted(Some(r#"{"DFIntTaskSchedulerTargetFps": 75}"#), FrameRateLimit::Cap144).unwrap();
        assert_eq!(v["DFIntTaskSchedulerTargetFps"], "75");
    }

    #[test]
    fn nothing_asked_means_nothing_staged() {
        assert!(wanted(None, FrameRateLimit::Display).unwrap().is_empty());
    }

    #[test]
    fn staging_writes_then_removes() {
        let root = std::env::temp_dir().join(format!("cordial-rosemary-flags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (app, profile) = (root.join("A.app"), root.join("p"));
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(cordial_plugins::flag_document::path_in(&profile), r#"{"FLogGraphics":"6"}"#).unwrap();
        assert_eq!(stage(&app, &profile, FrameRateLimit::Display).unwrap(), 1);
        assert!(path_in(&app).is_file());
        std::fs::remove_file(cordial_plugins::flag_document::path_in(&profile)).unwrap();
        assert_eq!(stage(&app, &profile, FrameRateLimit::Display).unwrap(), 0);
        assert!(!path_in(&app).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

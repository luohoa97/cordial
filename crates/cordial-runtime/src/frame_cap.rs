//! Roblox's own frame rate setting, and limits above 240
//! ([ADR-095](../../../docs/adr/ADR-095-limits-above-240-go-through-robloxs-own-setting.md)).
//!
//! The engine treats `DFIntTaskSchedulerTargetFps` as at most 240. Its own frame rate
//! setting, `FramerateCap` in the preferences file, has no such ceiling, but counts
//! only with [`SWITCH`] on and the scheduler target at 0. The engine reads both once,
//! at startup, so a limit above 240 is arranged before the launch or not at all.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::flags::{Resolved, Source};

const TARGET: &str = "DFIntTaskSchedulerTargetFps";

/// Shows Maximum Frame Rate in Roblox's in-game settings and lets the engine follow
/// `FramerateCap`, which it saves. Roblox turns it on for Windows, macOS and iOS but
/// not Android, so it is one of Cordial's own flags. The 5 is part of the name: Roblox
/// raises it to void old overrides, and one without it is ignored without a word.
pub(crate) const SWITCH: &str = "FFlagGameBasicSettingsFramerateCap5";

/// The most the engine takes from [`TARGET`].
const CEILING: u32 = 240;

/// The highest limit seen working.
const MOST: u32 = 1000;

/// `FramerateCap` in a profile nobody has set it in.
const UNSET: i32 = -1;

const OPEN: &str = r#"<int name="FramerateCap">"#;

/// Whether this launch's preferences file carries the limit.
static LIFTED: AtomicBool = AtomicBool::new(false);

/// The target last resolved for the engine and the layer that asked, for the health line.
static ASKED: Mutex<Option<(u32, &'static str)>> = Mutex::new(None);

/// Remember the target in `resolved`, as asked for: [`lift`] may send 0 in its place.
pub(crate) fn note_asked(resolved: &BTreeMap<String, Resolved>) {
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = asked(resolved);
}

/// A number and one of three words, as the line goes into log reports (ADR-101): not a
/// plugin's name, and not a value that is no number.
fn asked(resolved: &BTreeMap<String, Resolved>) -> Option<(u32, &'static str)> {
    let target = resolved.get(TARGET)?;
    let from = match target.source {
        Source::DisplayRefresh => "display",
        Source::Plugin(_) => "plugin",
        // The Frame rate row in Settings writes the user's file.
        _ => "setting",
    };
    Some((target.value.trim().parse().ok()?, from))
}

/// The health line's account of what frame rate was asked for, and whether a game was on.
pub(crate) fn health(prefs: &Path, in_game: bool) -> String {
    describe(*ASKED.lock().unwrap_or_else(|e| e.into_inner()), std::fs::read_to_string(prefs).ok().as_deref(), in_game)
}

fn describe(asked: Option<(u32, &str)>, prefs: Option<&str>, in_game: bool) -> String {
    let target = asked.map_or("none".to_string(), |(fps, from)| format!("{fps}({from})"));
    let cap = prefs.and_then(saved_cap).filter(|&cap| cap > 0).map_or("none".to_string(), |cap| cap.to_string());
    format!("target={target} roblox_cap={cap} in_game={}", if in_game { "yes" } else { "no" })
}

/// Put a limit above 240 in the engine's preferences file, or take an old one out.
/// Must run before the engine reads the file and before the flags are delivered.
pub fn prepare(prefs: &Path) {
    let resolved = crate::flags::resolve(crate::flags::collect());
    // Whoever sets the switch themselves looks after the file themselves.
    if resolved.get(SWITCH).is_some_and(|r| r.source != Source::Builtin) {
        return;
    }
    let limit = above_ceiling(&resolved);
    match write(prefs, limit) {
        Ok(()) => {
            if let Some(fps) = limit {
                LIFTED.store(true, Ordering::Relaxed);
                tracing::info!(target: "flags", "frame rate limit of {fps} set in Roblox's own settings, since {TARGET} stops at {CEILING}");
            }
        }
        Err(e) => match limit {
            Some(fps) => {
                tracing::warn!(target: "flags", "the frame rate stops at {CEILING} instead of {fps}: {}: {e}", prefs.display())
            }
            None => tracing::warn!(target: "flags", "an old frame rate limit was left in {}: {e}", prefs.display()),
        },
    }
}

/// Whether the player picked a rate in Roblox's own menu. The scheduler target wins
/// over that rate, so Cordial's display default has to stand down for it. A rate above
/// [`CEILING`] is from [`prepare`], and must not outlive the limit it was written for.
pub(crate) fn chosen_in_roblox(prefs: &Path) -> bool {
    std::fs::read_to_string(prefs)
        .ok()
        .and_then(|xml| saved_cap(&xml))
        .is_some_and(|cap| (1..=CEILING as i32).contains(&cap))
}

fn above_ceiling(resolved: &BTreeMap<String, Resolved>) -> Option<u32> {
    let fps: u32 = resolved.get(TARGET)?.value.trim().parse().ok()?;
    (fps > CEILING).then_some(fps.min(MOST))
}

fn write(prefs: &Path, limit: Option<u32>) -> io::Result<()> {
    let old = match std::fs::read_to_string(prefs) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let cap = match (limit, &old) {
        (Some(fps), _) => fps as i32,
        // Only a value that has to be from here: Roblox's own choices are left alone.
        (None, Some(text)) if saved_cap(text).is_some_and(|cap| cap > CEILING as i32) => UNSET,
        (None, _) => return Ok(()),
    };
    let new = match &old {
        Some(text) if saved_cap(text) == Some(cap) => return Ok(()),
        Some(text) => with_cap(text, cap).ok_or_else(|| io::Error::other("not in the expected shape"))?,
        None => format!(
            "<roblox version=\"4\">\n\t<Item class=\"UserGameSettings\" referent=\"RBX0\">\n\t\t<Properties>\n\t\t\t{OPEN}{cap}</int>\n\t\t</Properties>\n\t</Item>\n</roblox>\n"
        ),
    };
    if let Some(dir) = prefs.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::rename(crate::roblox_theme::write_beside(prefs, &new)?, prefs)
}

fn saved_cap(xml: &str) -> Option<i32> {
    xml.split_once(OPEN)?.1.split_once("</int>")?.0.trim().parse().ok()
}

/// `xml` with the one value changed or added, and every other byte kept.
fn with_cap(xml: &str, cap: i32) -> Option<String> {
    if let Some((before, rest)) = xml.split_once(OPEN) {
        let (_, after) = rest.split_once("</int>")?;
        return Some(format!("{before}{OPEN}{cap}</int>{after}"));
    }
    let settings = xml.find(r#"class="UserGameSettings""#)?;
    let at = settings + xml[settings..].find("<Properties>")? + "<Properties>".len();
    Some(format!("{}\n\t\t\t{OPEN}{cap}</int>{}", &xml[..at], &xml[at..]))
}

/// Point the engine at the preferences file, if [`prepare`] put a limit there. Also for
/// a re-apply: a running client keeps the limit it started with, and still follows a
/// target of 240 or less.
pub(crate) fn lift(overrides: &mut serde_json::Map<String, serde_json::Value>) {
    if LIFTED.load(Ordering::Relaxed) {
        point_at_preferences(overrides);
    }
}

fn point_at_preferences(overrides: &mut serde_json::Map<String, serde_json::Value>) {
    // Also in VR, where the switch is not one of Cordial's own flags.
    overrides.insert(SWITCH.into(), "True".into());
    let target = overrides.get(TARGET).and_then(|v| v.as_str()?.trim().parse::<u32>().ok());
    if target.is_some_and(|fps| fps > CEILING) {
        // 0 and not absent: the engine can bring back the last launch's value.
        overrides.insert(TARGET.into(), "0".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flags::{resolve, Layer, Source};

    fn limit(fps: &str) -> Option<u32> {
        let values = [(TARGET.to_string(), fps.to_string())].into_iter().collect();
        above_ceiling(&resolve(vec![Layer { source: Source::User, values }]))
    }

    #[test]
    fn only_a_limit_the_flag_cannot_reach_goes_through_the_file() {
        assert_eq!(["30", "240", "0", "-1", "fast"].map(limit), [None; 5]);
        assert_eq!(["241", "360", "99999999"].map(limit), [Some(241), Some(360), Some(MOST)]);
    }

    #[test]
    fn the_health_line_says_what_was_asked_and_not_who() {
        let from = |source, value: &str| {
            let values = [(TARGET.to_string(), value.to_string())].into_iter().collect();
            asked(&resolve(vec![Layer { source, values }]))
        };
        assert_eq!(from(Source::DisplayRefresh, "180"), Some((180, "display")));
        assert_eq!(from(Source::User, "360"), Some((360, "setting")));
        assert_eq!(from(Source::Plugin("somebody".into()), "30"), Some((30, "plugin")));
        assert_eq!(from(Source::User, "fast"), None);

        let prefs = format!("{OPEN}30</int>");
        assert_eq!(
            describe(Some((180, "display")), Some(&prefs), true),
            "target=180(display) roblox_cap=30 in_game=yes"
        );
        assert_eq!(
            describe(None, Some(&format!("{OPEN}{UNSET}</int>")), false),
            "target=none roblox_cap=none in_game=no"
        );
        assert_eq!(describe(None, None, false), "target=none roblox_cap=none in_game=no");
    }

    #[test]
    fn the_engine_gets_the_switch_and_a_target_only_up_to_240() {
        for (asked, told) in [("360", "0"), ("240", "240"), ("60", "60")] {
            let mut flags = serde_json::Map::from_iter([(TARGET.to_string(), asked.into())]);
            point_at_preferences(&mut flags);
            assert_eq!((&flags[SWITCH], &flags[TARGET]), (&"True".into(), &told.into()), "{asked}");
        }
    }

    #[test]
    fn the_file_keeps_everything_but_the_limit() {
        let dir = std::env::temp_dir().join(format!("cordial-frame-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let prefs = dir.join("appData/GlobalBasicSettings_13.xml");
        let read = || std::fs::read_to_string(&prefs).unwrap();
        // Nothing to write, so no file is made.
        write(&prefs, None).unwrap();
        assert!(!prefs.exists());
        write(&prefs, Some(360)).unwrap();
        assert_eq!(saved_cap(&read()), Some(360));

        let saved = |cap: &str| {
            format!("<roblox>\n<Item class=\"UserGameSettings\">\n<Properties>{cap}\n<float name=\"MouseSensitivity\">0.4</float></Properties></Item></roblox>")
        };
        let with = |cap: i32| saved(&format!("\n\t\t\t{OPEN}{cap}</int>"));
        for start in [with(-1), with(60), saved("")] {
            std::fs::write(&prefs, &start).unwrap();
            write(&prefs, Some(360)).unwrap();
            assert_eq!(read(), with(360));
            assert!(!chosen_in_roblox(&prefs), "that one is Cordial's");
        }
        // Back to 240 or less: ours goes, and one Roblox could have saved stays.
        write(&prefs, None).unwrap();
        assert_eq!(read(), with(-1));
        assert!(!chosen_in_roblox(&prefs));
        std::fs::write(&prefs, with(120)).unwrap();
        write(&prefs, None).unwrap();
        assert_eq!(read(), with(120));
        assert!(chosen_in_roblox(&prefs));

        std::fs::write(&prefs, "not settings").unwrap();
        assert!(write(&prefs, Some(360)).is_err());
        assert_eq!(read(), "not settings");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

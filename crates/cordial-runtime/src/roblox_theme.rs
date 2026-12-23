//! Mode "System" as the default theme of an account that is new to a profile.
//!
//! Roblox saves Mode "Light" for an account the moment it signs in, whatever the
//! desktop uses, and that is indistinguishable from somebody choosing Light. So
//! each account is changed once and written down, and its Mode is its own after
//! that ([ADR-085](../../../docs/adr/ADR-085-new-accounts-start-on-the-system-theme.md)).

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

/// Give every account in `app_storage` that `record` does not list the desktop's
/// theme, and list it. Call it before the engine loads its storage, which it does
/// once and then saves over the file. Returns how many accounts changed.
pub fn default_to_system(app_storage: &Path, record: &Path, dark: bool) -> io::Result<usize> {
    let text = match std::fs::read_to_string(app_storage) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        text => text?,
    };
    let mut seen: BTreeSet<String> = match std::fs::read_to_string(record) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeSet::new(),
        list => list?.lines().map(str::to_owned).collect(),
    };
    let known = seen.len();
    let (changed, storage) = with_system_mode(&text, &mut seen, dark);
    if seen.len() == known {
        return Ok(0);
    }
    // The record first: if the second write fails an account stays on Light, and the
    // other way round a Light chosen later would be undone at the next launch.
    replace(record, &seen.into_iter().map(|id| id + "\n").collect::<String>())?;
    if let Some(storage) = storage {
        replace(app_storage, &storage)?;
    }
    Ok(changed)
}

/// The storage with "light" replaced for accounts not in `seen`, or `None` when
/// nothing changes or it is not in the shape expected. Adds every account to `seen`.
fn with_system_mode(app_storage: &str, seen: &mut BTreeSet<String>, dark: bool) -> (usize, Option<String>) {
    use serde_json::{Map, Value};
    let Ok(mut saved) = serde_json::from_str::<Map<String, Value>>(app_storage) else { return (0, None) };
    // An object inside a string, from account ID to Mode.
    let modes = saved.get("DeviceLevelTheme").and_then(Value::as_str);
    let Some(mut modes) = modes.and_then(|m| serde_json::from_str::<Map<String, Value>>(m).ok()) else {
        return (0, None);
    };
    let mut changed = 0;
    for (id, mode) in &mut modes {
        if seen.insert(id.clone()) && mode == "light" {
            // Roblox corrects this one at every start, to what the desktop uses then.
            *mode = if dark { "systemDark" } else { "systemLight" }.into();
            changed += 1;
        }
    }
    if changed == 0 {
        return (0, None);
    }
    saved.insert("DeviceLevelTheme".into(), Value::Object(modes).to_string().into());
    (changed, Some(Value::Object(saved).to_string()))
}

/// Through a copy beside it, so a crash leaves the old file and the mode is kept.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    let new = path.with_extension("cordial-new");
    if path.exists() {
        std::fs::copy(path, &new)?;
    }
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage(modes: &str) -> String {
        serde_json::json!({ "UserId": "7", "AuthenticatedTheme": "dark", "DeviceLevelTheme": modes }).to_string()
    }

    fn modes(path: &Path) -> String {
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!((&saved["UserId"], &saved["AuthenticatedTheme"]), (&"7".into(), &"dark".into()));
        saved["DeviceLevelTheme"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_new_account_gets_system_once_and_a_later_choice_stays() {
        let dir = std::env::temp_dir().join(format!("cordial-roblox-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (app, record) = (dir.join("appStorage.json"), dir.join("theme-accounts"));
        // Nobody has started Roblox here yet.
        assert_eq!(default_to_system(&app, &record, true).unwrap(), 0);
        assert!(!record.exists());

        std::fs::write(&app, storage(r#"{"7":"light","8":"dark"}"#)).unwrap();
        assert_eq!(default_to_system(&app, &record, true).unwrap(), 1);
        assert_eq!(modes(&app), r#"{"7":"systemDark","8":"dark"}"#);

        // Light chosen in Roblox, by both, and a third account signs in.
        std::fs::write(&app, storage(r#"{"7":"light","8":"light","9":"light"}"#)).unwrap();
        assert_eq!(default_to_system(&app, &record, false).unwrap(), 1);
        assert_eq!(modes(&app), r#"{"7":"light","8":"light","9":"systemLight"}"#);
        assert_eq!(default_to_system(&app, &record, true).unwrap(), 0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn storage_in_another_shape_is_left_alone() {
        for text in ["", "not json", "[]", "{}", r#"{"DeviceLevelTheme":7}"#, r#"{"DeviceLevelTheme":"light"}"#] {
            let mut seen = BTreeSet::new();
            assert_eq!(with_system_mode(text, &mut seen, true), (0, None), "{text}");
            assert!(seen.is_empty(), "{text}");
        }
    }
}

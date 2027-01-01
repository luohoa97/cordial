//! Roblox builds known not to work with Cordial, from a list in Cordial's repository
//! ([ADR-106](../../../docs/adr/ADR-106-a-list-of-builds-known-not-to-work.md)).
//!
//! The list only names builds. All it can do is make [`crate::store::latest`] prefer an older build
//! that is already here, so nothing may be added to it that a launch or a download acts on. A list
//! that cannot be had or read is no list.

use crate::store::{compare, is_valid_version};
use crate::{http, version};
use serde::Deserialize;
use std::io;
use std::path::Path;
use std::time::Duration;

pub const URL: &str = "https://raw.githubusercontent.com/luohoa97/cordial/main/known-broken-builds.json";

/// The last list fetched, in the store's root, where the launcher page sees it change.
const KEPT: &str = ".known-broken-builds.json";

/// Short, because the check for a new build waits for it.
const LIMIT: Duration = Duration::from_secs(5);

const MAX_BYTES: usize = 16 * 1024;
const MAX_BUILDS: usize = 64;

/// An unknown field refuses the whole list, so that it cannot quietly grow a URL or a flag.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: u32,
    builds: Vec<Build>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    /// The engine's own version, `2.738.0.1397`.
    roblox: String,
    /// The first Cordial release that runs it, once there is one.
    fixed_in: Option<String>,
}

/// The builds that do not work with this Cordial.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownBroken(Vec<String>);

impl KnownBroken {
    /// Whether `version` is listed, in the engine's spelling or the mirror's.
    pub fn lists(&self, version: &str) -> bool {
        self.0.iter().any(|listed| version::same_build(listed, version))
    }
}

/// Exactly `parts` numbers with dots between them.
fn is_version_of(text: &str, parts: usize) -> bool {
    is_valid_version(text) && text.split('.').count() == parts && text.split('.').all(|p| p.parse::<u32>().is_ok())
}

/// Read a list as the Cordial called `cordial` sees it. One bad entry refuses all of it.
fn parse(body: &[u8], cordial: &str) -> Result<KnownBroken, String> {
    if body.len() > MAX_BYTES {
        return Err(format!("it is {} bytes, and {MAX_BYTES} is the most it may be", body.len()));
    }
    let list: Document = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if list.format != 1 {
        return Err(format!("it is in format {}, which this Cordial does not know", list.format));
    }
    if list.builds.len() > MAX_BUILDS {
        return Err(format!("it names {} builds, and {MAX_BUILDS} is the most it may name", list.builds.len()));
    }
    let mut broken = Vec::new();
    for Build { roblox, fixed_in } in list.builds {
        if !is_version_of(&roblox, 4) {
            return Err(format!("{roblox:?} is not a Roblox version"));
        }
        match fixed_in {
            Some(fixed) if !is_version_of(&fixed, 3) => return Err(format!("{fixed:?} is not a Cordial version")),
            Some(fixed) if compare(cordial, &fixed).is_ge() => {}
            _ => broken.push(roblox),
        }
    }
    Ok(KnownBroken(broken))
}

/// The list kept in the store at `root`, or an empty one.
pub fn kept(root: &Path) -> KnownBroken {
    let Ok(body) = std::fs::read(root.join(KEPT)) else { return KnownBroken::default() };
    parse(&body, env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

/// Fetch the list and keep it in the store at `root`. Anything but a good answer drops the one
/// kept before.
pub fn refresh(root: &Path) {
    let fetched = match http::get_within(URL, LIMIT) {
        Ok(answer) if answer.status == 200 => Ok(answer.body),
        Ok(answer) => Err(format!("HTTP {}", answer.status)),
        Err(e) => Err(e.to_string()),
    };
    if let Err(why) = fetched.and_then(|body| keep(root, &body)) {
        tracing::info!(target: "update", "no list of builds known not to work: {why}");
        forget(root);
    }
}

fn keep(root: &Path, body: &[u8]) -> Result<(), String> {
    parse(body, env!("CARGO_PKG_VERSION"))?;
    // Unchanged, which is nearly always: the launcher page looks at the store again at each write.
    if std::fs::read(root.join(KEPT)).is_ok_and(|before| before == body) {
        return Ok(());
    }
    let partial = root.join(format!("{KEPT}.{}", std::process::id()));
    std::fs::create_dir_all(root)
        .and_then(|()| std::fs::write(&partial, body))
        .and_then(|()| std::fs::rename(&partial, root.join(KEPT)))
        .map_err(|e| format!("{}: {e}", root.display()))
}

/// Drop the kept list: the setting is off, or the last answer was no list.
pub fn forget(root: &Path) {
    match std::fs::remove_file(root.join(KEPT)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            tracing::warn!(target: "update", "could not remove {}: {e}", root.join(KEPT).display());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(builds: &str) -> Vec<u8> {
        format!(r#"{{"format":1,"builds":[{builds}]}}"#).into_bytes()
    }

    /// The list every installed Cordial fetches. CI runs this on a change to it.
    #[test]
    fn the_list_in_the_repository_can_be_read() {
        parse(include_bytes!("../../../known-broken-builds.json"), "0.0.0").unwrap();
    }

    #[test]
    fn a_build_is_listed_until_the_cordial_that_fixes_it() {
        let body = list(r#"{"roblox":"2.738.0.1397"},{"roblox":"2.740.0.5","fixed_in":"0.38.0"}"#);
        let before = parse(&body, "0.37.10").unwrap();
        assert!(before.lists("2.738.0.1397") && before.lists("2.738.1397"), "the mirror's spelling too");
        assert!(before.lists("2.740.0.5") && !before.lists("2.740.0.6") && !before.lists("nonsense"));
        for fixed in ["0.38.0", "0.38.1", "1.0.0"] {
            let after = parse(&body, fixed).unwrap();
            assert!(after.lists("2.738.0.1397") && !after.lists("2.740.0.5"), "{fixed}");
        }
    }

    #[test]
    fn anything_but_a_short_list_of_versions_is_refused_whole() {
        let many = vec![r#"{"roblox":"2.738.0.1397"}"#; MAX_BUILDS + 1].join(",");
        let good = r#"{"roblox":"2.738.0.1397"}"#;
        let refused: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"<html>Sign in to this network</html>".to_vec(),
            b"[]".to_vec(),
            b"{}".to_vec(),
            br#"{"format":2,"builds":[]}"#.to_vec(),
            br#"{"format":1,"builds":[],"url":"https://example.invalid"}"#.to_vec(),
            list(r#"{"roblox":"2.738.0.1397","flags":{}}"#),
            list(&format!(r#"{good},{{"roblox":"*"}}"#)),
            list(&format!(r#"{good},{{"roblox":"../../x"}}"#)),
            list(r#"{"roblox":"2.738"}"#),
            list(r#"{"roblox":"2.738.0.99999999999999"}"#),
            list(r#"{"roblox":2.738}"#),
            list(r#"{"roblox":"2.738.0.1397","fixed_in":"soon"}"#),
            list(&many),
            [list(good), vec![b' '; MAX_BYTES]].concat(),
        ];
        for body in refused {
            assert!(parse(&body, "0.37.8").is_err(), "{}", String::from_utf8_lossy(&body));
        }
    }

    #[test]
    fn a_list_is_kept_until_it_is_forgotten_and_a_damaged_one_lists_nothing() {
        let root = crate::scratch("kept").join("builds");
        assert_eq!(kept(&root), KnownBroken::default());
        keep(&root, &list(r#"{"roblox":"2.738.0.1397"}"#)).unwrap();
        assert!(kept(&root).lists("2.738.0.1397"));
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "nothing else is left behind");
        std::fs::write(root.join(KEPT), b"{").unwrap();
        assert_eq!(kept(&root), KnownBroken::default());
        assert!(keep(&root, b"garbage").is_err());
        forget(&root);
        forget(&root);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }
}

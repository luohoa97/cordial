//! Roblox builds known not to work with Cordial, from a list in Cordial's repository
//! ([ADR-106](../../../docs/adr/ADR-106-a-list-of-builds-known-not-to-work.md)).
//!
//! The list only names builds. All it can do is make [`crate::store::latest`] prefer an older build
//! that is already here, so nothing may be added to it that a launch or a download acts on. A list
//! that cannot be read is no list, and one that cannot be fetched again counts for [`MAX_AGE`].

use crate::store::{compare, is_valid_version};
use crate::{http, version};
use serde::Deserialize;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

pub const URL: &str = "https://raw.githubusercontent.com/luohoa97/cordial/main/known-broken-builds.json";

/// The last list fetched, in the store's root, where the launcher page sees it change.
const KEPT: &str = ".known-broken-builds.json";

/// Short, because the check for a new build waits for it.
const LIMIT: Duration = Duration::from_secs(5);

/// How long a list counts after GitHub last confirmed it, so that one which was taken back does not
/// hold on for as long as GitHub cannot be reached.
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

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

/// The list kept in the store at `root`, or an empty one. The file's date is when it was last
/// confirmed, and one in the future is not believed.
pub fn kept(root: &Path) -> KnownBroken {
    let file = root.join(KEPT);
    let confirmed = std::fs::metadata(&file).and_then(|m| m.modified());
    if !confirmed.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < MAX_AGE)) {
        return KnownBroken::default();
    }
    let body = std::fs::read(&file).unwrap_or_default();
    parse(&body, env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

/// How often [`forget`] has run. Locked while the kept list changes.
static FORGOTTEN: Mutex<u64> = Mutex::new(0);

fn forgotten() -> MutexGuard<'static, u64> {
    FORGOTTEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A wish for the list, which a later [`forget`] ends. Make it where the setting is read, and not
/// in the worker, or turning the setting off in between is missed.
pub struct Wanted(u64);

pub fn wanted() -> Wanted {
    Wanted(*forgotten())
}

/// Fetch the list and keep it in the store at `root`.
pub fn refresh(root: &Path, wanted: Wanted) {
    let answer = http::get_within(URL, LIMIT).map(|answer| (answer.status, answer.body));
    settle(root, wanted, answer.map_err(|e| e.to_string()));
}

/// Act on the answer. GitHub being out of reach or out of order says nothing about the list, so the
/// one kept before stays. Any other answer that is not a list drops it.
fn settle(root: &Path, wanted: Wanted, answer: Result<(u16, Vec<u8>), String>) {
    let forgotten = forgotten();
    if *forgotten != wanted.0 {
        return;
    }
    let why = match answer {
        Ok((200, body)) => match keep(root, &body) {
            Ok(()) => return,
            Err(why) => why,
        },
        Ok((status @ (429 | 500..=599), _)) => {
            return tracing::info!(target: "update", "the list of builds known not to work: HTTP {status}");
        }
        Err(why) => return tracing::info!(target: "update", "the list of builds known not to work: {why}"),
        Ok((status, _)) => format!("HTTP {status}"),
    };
    tracing::info!(target: "update", "no list of builds known not to work: {why}");
    remove(root);
}

fn keep(root: &Path, body: &[u8]) -> Result<(), String> {
    parse(body, env!("CARGO_PKG_VERSION"))?;
    // Unchanged, which is nearly always: only the date moves.
    if std::fs::read(root.join(KEPT)).is_ok_and(|before| before == body) {
        let file = std::fs::File::options().write(true).open(root.join(KEPT));
        return file.and_then(|f| f.set_modified(SystemTime::now())).map_err(|e| e.to_string());
    }
    let partial = root.join(format!("{KEPT}.{}", std::process::id()));
    std::fs::create_dir_all(root)
        .and_then(|()| std::fs::write(&partial, body))
        .and_then(|()| std::fs::rename(&partial, root.join(KEPT)))
        .map_err(|e| format!("{}: {e}", root.display()))
}

/// Drop the kept list because the setting is off, and whatever a running [`refresh`] brings.
pub fn forget(root: &Path) {
    let mut forgotten = forgotten();
    *forgotten += 1;
    remove(root);
}

fn remove(root: &Path) {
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
        remove(&root);
        remove(&root);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    /// One test and not two, because [`forget`] ends every wish in the process.
    #[test]
    fn only_an_answer_about_the_list_changes_it_and_none_does_once_it_is_forgotten() {
        let root = crate::scratch("settled").join("builds");
        let held = || kept(&root).lists("2.738.0.1397");
        let good = || Ok((200, list(r#"{"roblox":"2.738.0.1397"}"#)));
        settle(&root, wanted(), Err("no route to host".into()));
        assert!(!held(), "nothing was kept, so there is nothing to hold on to");

        for no_answer in [Err("timed out".to_string()), Ok((429, vec![])), Ok((500, vec![])), Ok((503, b"{}".to_vec()))]
        {
            settle(&root, wanted(), good());
            settle(&root, wanted(), no_answer.clone());
            assert!(held(), "{no_answer:?}");
        }
        for not_a_list in [Ok((404, vec![])), Ok((403, vec![])), Ok((200, b"<html>".to_vec())), Ok((200, list("")))] {
            settle(&root, wanted(), good());
            assert!(held());
            settle(&root, wanted(), not_a_list.clone());
            assert!(!held(), "{not_a_list:?}");
        }

        // The setting is turned off while a check is out.
        settle(&root, wanted(), good());
        let asked = wanted();
        forget(&root);
        settle(&root, asked, good());
        assert!(!held() && !root.join(KEPT).exists());
        // And on again.
        settle(&root, wanted(), good());
        assert!(held());
    }

    #[test]
    fn a_list_nobody_has_confirmed_for_a_week_no_longer_counts() {
        let root = crate::scratch("aged").join("builds");
        let body = list(r#"{"roblox":"2.738.0.1397"}"#);
        keep(&root, &body).unwrap();
        let dated = |at| std::fs::File::options().write(true).open(root.join(KEPT)).unwrap().set_modified(at).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        dated(SystemTime::now() - day * 6);
        assert!(kept(&root).lists("2.738.0.1397"));
        dated(SystemTime::now() + day);
        assert_eq!(kept(&root), KnownBroken::default(), "the clock was wrong then or is now");
        dated(SystemTime::now() - day * 8);
        assert_eq!(kept(&root), KnownBroken::default());
        // The same list again counts from now.
        keep(&root, &body).unwrap();
        assert!(kept(&root).lists("2.738.0.1397"));
    }
}

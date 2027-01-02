//! Telling somebody whose copy nothing updates that there is a newer release: an
//! AppImage, or a `.deb` or `.rpm` installed without a repository. Flatpak,
//! pacman, Nix and source builds are updated, or rebuilt, by other means.
//!
//! One anonymous request to GitHub a day at most, for the latest release's tag.
//! Nothing is downloaded or installed by that. Settings > General turns it off. An AppImage is
//! replaced when the user asks (`self_update`); the others get the page to download from.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use cordial_shell::{network, profile, session_log, version};
use cordial_update::provider::Cancel;
use cordial_update::rosemary::Http;
use cordial_update::self_update::{Failure, Running};
use cordial_update::Unreachable;
use libadwaita::glib;

const LATEST: &str = "https://api.github.com/repos/luohoa97/cordial/releases/latest";
/// Where the notice sends people. Fixed, so that nothing in the answer can.
pub const PAGE: &str = "https://github.com/luohoa97/cordial/releases/latest";

/// Whether this copy has nothing that updates it. Asks the package manager, once.
pub fn applies() -> bool {
    static APPLIES: OnceLock<bool> = OnceLock::new();
    *APPLIES.get_or_init(|| {
        !crate::diagnostics::from_checkout()
            && unmanaged(crate::diagnostics::install_method().split(' ').next().unwrap_or_default(), Path::new("/etc"))
    })
}

fn unmanaged(method: &str, etc: &Path) -> bool {
    match method {
        "appimage" => true,
        "deb" => !has_repository(&[etc.join("apt/sources.list"), etc.join("apt/sources.list.d")]),
        "rpm" => !has_repository(&[etc.join("yum.repos.d"), etc.join("zypp/repos.d")]),
        _ => false,
    }
}

/// Whether a package source on this system names Cordial: ours, a COPR or a mirror.
// ponytail: reads the files rather than asking apt or dnf, so a repository whose
// address does not say "cordial" is missed and its users see the notice too.
fn has_repository(places: &[PathBuf]) -> bool {
    let named = |file: &Path| {
        std::fs::read_to_string(file).is_ok_and(|text| {
            text.lines()
                .map(str::trim)
                .any(|line| !line.starts_with('#') && line.to_ascii_lowercase().contains("cordial"))
        })
    };
    places.iter().any(|place| match std::fs::read_dir(place) {
        Ok(files) => files.flatten().any(|file| named(&file.path())),
        Err(_) => named(place),
    })
}

/// The newest release's version when it is newer than this one. Blocking. Every
/// failure, being offline among them, is `None` and a line in the debug log.
pub fn newer(profile_name: &str) -> Option<String> {
    if !applies() {
        return None;
    }
    let state = state_path()?;
    let today = glib::DateTime::now_utc().ok()?.format("%Y-%m-%d").ok()?;
    let latest = latest(&state, &today, || {
        may_connect(profile_name)?;
        ask()
    })?;
    offered(&state, &latest, version::VERSION)
}

/// A profile that must not be seen without its VPN is not given away here (ADR-016).
fn may_connect(profile_name: &str) -> Result<(), String> {
    let dir = profile::dir(profile_name).map_err(|e| e.to_string())?;
    match network::passes_within(&dir, Duration::from_secs(10)) {
        true => Ok(()),
        false => Err("this profile's VPN is not up".into()),
    }
}

/// Put `version` in the place of the AppImage this runs from. Blocking, and only for a click.
pub fn replace(
    profile_name: &str,
    appimage: &Running,
    version: &str,
    cancel: &Cancel,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), Failure> {
    may_connect(profile_name).map_err(|why| Failure::Net(Unreachable::NoSource { why }))?;
    appimage.update(version::VERSION, version, &Http { quick: true }, cancel, progress)
}

fn state_path() -> Option<PathBuf> {
    Some(session_log::logs_dir()?.with_file_name("new-release"))
}

/// `latest`'s version if it is newer than `this` and has not been skipped.
fn offered(state: &Path, latest: &str, this: &str) -> Option<String> {
    let version = latest.trim_start_matches('v');
    let skipped = std::fs::read_to_string(state.with_extension("skipped")).is_ok_and(|kept| kept == version);
    (is_newer(latest, this) && !skipped).then(|| version.to_string())
}

/// Say no more about `version`; a later one is offered again.
pub fn skip(version: &str) {
    let Some(state) = state_path() else { return };
    if let Err(e) = std::fs::write(state.with_extension("skipped"), version) {
        tracing::warn!(target: "cordial", "could not keep the skipped version: {e}");
    }
}

/// The latest tag, asked for once a day and otherwise read back from `state`,
/// which holds the day it was asked and the answer.
fn latest(state: &Path, today: &str, ask: impl FnOnce() -> Result<String, String>) -> Option<String> {
    let _claim = crate::usage::claim(state).ok()??;
    let before = std::fs::read_to_string(state).unwrap_or_default();
    let (day, kept) = before.trim().split_once(' ').unwrap_or((before.trim(), ""));
    let kept = Some(kept.to_string()).filter(|tag| !tag.is_empty());
    if day == today {
        return kept;
    }
    // Before asking, so that a failure is not retried at every start.
    let write = |tag: &Option<String>| std::fs::write(state, format!("{today} {}", tag.as_deref().unwrap_or_default()));
    write(&kept).ok()?;
    match ask() {
        Ok(tag) => {
            let tag = Some(tag);
            let _ = write(&tag);
            tag
        }
        Err(why) => {
            tracing::debug!(target: "cordial", "could not ask for the latest release: {why}");
            kept
        }
    }
}

fn ask() -> Result<String, String> {
    let agent = cordial_update::url_policy::agent(Duration::from_secs(10), Duration::from_secs(20));
    let mut response = agent.get(LATEST).call().map_err(|e| e.to_string())?;
    if response.status() != 200 {
        return Err(format!("GitHub answered {}", response.status()));
    }
    let body = response.body_mut().with_config().limit(1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
    tag(&body).ok_or_else(|| "no tag in GitHub's answer".into())
}

/// `tag_name`, if it looks like one of ours.
fn tag(body: &str) -> Option<String> {
    let release: serde_json::Value = serde_json::from_str(body).ok()?;
    let tag = release.get("tag_name")?.as_str()?;
    numbers(tag).map(|_| tag.to_string())
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let numbers = [parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?];
    parts.next().is_none().then_some(numbers)
}

fn is_newer(latest: &str, this: &str) -> bool {
    matches!((numbers(latest), numbers(this)), (Some(a), Some(b)) if a > b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_release_is_newer() {
        assert!(is_newer("v0.37.10", "0.37.9"));
        assert!(is_newer("v0.38.0", "0.37.9"));
        assert!(!is_newer("v0.37.8", "0.37.8"));
        assert!(!is_newer("v0.37.7", "0.37.8"));
        assert!(!is_newer("nightly", "0.37.8"));
        assert_eq!(tag(r#"{"tag_name":"v1.2.3","html_url":"x"}"#).as_deref(), Some("v1.2.3"));
        assert_eq!(tag(r#"{"tag_name":"<b>"}"#), None);
        assert_eq!(tag("offline"), None);
    }

    #[test]
    fn a_skipped_version_is_quiet_until_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("new-release");
        assert_eq!(offered(&state, "v9.0.0", "0.37.9").as_deref(), Some("9.0.0"));
        std::fs::write(state.with_extension("skipped"), "9.0.0").unwrap();
        assert_eq!(offered(&state, "v9.0.0", "0.37.9"), None);
        assert_eq!(offered(&state, "v9.0.1", "0.37.9").as_deref(), Some("9.0.1"));
    }

    #[test]
    fn github_is_asked_once_a_day_and_a_failure_is_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("new-release");
        let not_again = || panic!("asked twice in a day");

        assert_eq!(latest(&state, "2027-01-01", || Err("offline".into())), None);
        assert_eq!(latest(&state, "2027-01-01", not_again), None);
        assert_eq!(latest(&state, "2027-01-02", || Ok("v9.0.0".into())).as_deref(), Some("v9.0.0"));
        assert_eq!(latest(&state, "2027-01-02", not_again).as_deref(), Some("v9.0.0"));
        assert_eq!(latest(&state, "2027-01-03", || Err("offline".into())).as_deref(), Some("v9.0.0"));
    }

    #[test]
    fn a_package_from_a_repository_is_left_to_the_package_manager() {
        let etc = tempfile::tempdir().unwrap();
        let etc = etc.path();
        assert!(unmanaged("appimage", etc));
        assert!(unmanaged("deb", etc) && unmanaged("rpm", etc));
        for method in ["flatpak", "arch", "nix", "cargo", "unknown"] {
            assert!(!unmanaged(method, etc), "{method}");
        }
        std::fs::create_dir_all(etc.join("apt/sources.list.d")).unwrap();
        std::fs::create_dir_all(etc.join("yum.repos.d")).unwrap();
        let list = etc.join("apt/sources.list.d/x.list");
        std::fs::write(&list, "# deb https://luohoa97.github.io/cordial/apt stable main\n").unwrap();
        assert!(unmanaged("deb", etc), "commented out");
        std::fs::write(&list, "deb https://luohoa97.github.io/cordial/apt stable main\n").unwrap();
        assert!(!unmanaged("deb", etc));
        std::fs::write(etc.join("yum.repos.d/c.repo"), "[cordial]\nbaseurl=https://example.invalid/\n").unwrap();
        assert!(!unmanaged("rpm", etc));
    }
}

//! The daily usage count (ADR-100): on the first start of a day, one event to
//! Aptabase saying which Cordial this is and what it runs on. [`event`] is all
//! of it. On unless turned off at the bottom of Settings > General.
//!
//! No identifier is made or kept. The file behind [`state_path`] holds the last
//! day, week and month counted, so that this machine can say "the first this
//! month" and nobody has to recognise it to count months.

use crate::shell_config::ShellConfig;
use cordial_shell::{gpu, network, profile, session_log};
use cordial_update::store::Held;
use libadwaita::glib;
use serde_json::{json, Value};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const ENDPOINT: &str = "https://eu.aptabase.com/api/v0/event";
/// Public by design: it only lets a sender add events. Anyone can add false
/// ones with it, so the numbers are an estimate.
const APP_KEY: &str = "A-EU-7028957623";

/// Whether this copy is ever counted. A checkout is somebody working on
/// Cordial, or a test; `DO_NOT_TRACK` is the answer given for every program.
pub fn counted_here() -> bool {
    let refused = std::env::var("DO_NOT_TRACK").is_ok_and(|v| !v.is_empty() && v != "0");
    !refused && !crate::diagnostics::from_checkout()
}

/// Count today, unless that is turned off or done already. Off the main
/// thread: it asks a package manager and the network.
pub fn count(config: &ShellConfig) {
    if !config.usage_count || !counted_here() {
        return;
    }
    let profile = config.profile.clone();
    let spawned = std::thread::Builder::new().name("usage-count".into()).spawn(move || match count_today(&profile) {
        Ok(true) => tracing::debug!(target: "usage", "today is counted"),
        Ok(false) => {}
        Err(why) => tracing::info!(target: "usage", "today is not counted: {why}"),
    });
    if let Err(why) = spawned {
        tracing::info!(target: "usage", "today is not counted: {why}");
    }
}

fn count_today(profile: &str) -> Result<bool, String> {
    let state = state_path().ok_or("neither XDG_STATE_HOME nor HOME is set")?;
    let Some(_claim) = claim(&state).map_err(|e| format!("could not use {}: {e}", state.display()))? else {
        return Ok(false);
    };
    let before = std::fs::read_to_string(&state).unwrap_or_default();
    let now = glib::DateTime::now_utc().map_err(|e| e.to_string())?;
    let today = periods(&now)?;
    let Some(first) = first_in(&before, &today) else { return Ok(false) };

    // A profile that must not be seen without its VPN is not to be given away
    // by the launcher either (ADR-016).
    let dir = profile::dir(profile).map_err(|e| e.to_string())?;
    if !network::passes_within(&dir, Duration::from_secs(10)) {
        return Err("this profile's VPN is not up".into());
    }

    let event = event(&now, first, &Machine::here())?;
    // Before sending, so that a file that cannot be written means no event
    // rather than one at every start.
    std::fs::write(&state, &today).map_err(|e| format!("could not write {}: {e}", state.display()))?;
    post(ENDPOINT, &event).inspect_err(|_| {
        let _ = std::fs::write(&state, &before);
    })?;
    Ok(true)
}

fn state_path() -> Option<PathBuf> {
    Some(session_log::logs_dir()?.with_file_name("usage-count"))
}

/// The state file, locked until dropped, or `None` while another launcher has it.
/// Several games started at once (ADR-058) are one user, not one each.
pub fn claim(path: &Path) -> std::io::Result<Option<Held>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::options().create(true).append(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Held(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(why)) => Err(why),
    }
}

/// The day, ISO week and month of `now`: `2026-12-28 2026-W53 2026-12`.
fn periods(now: &glib::DateTime) -> Result<String, String> {
    now.format("%Y-%m-%d %G-W%V %Y-%m").map(String::from).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct First {
    this_week: bool,
    this_month: bool,
}

/// `None` when the day in `before` is today, so there is nothing to send.
fn first_in(before: &str, today: &str) -> Option<First> {
    let (mut before, mut today) = (before.trim().split(' '), today.split(' '));
    let [day, this_week, this_month] = std::array::from_fn(|_| before.next() != today.next());
    day.then_some(First { this_week, this_month })
}

/// What the event, and a log report (ADR-101), say about the machine.
pub struct Machine {
    pub package: String,
    pub os: (String, String),
    pub desktop: String,
    pub session: String,
    pub gpu: String,
    /// Only for a log report (ADR-101), not the event.
    pub hardware: Option<&'static str>,
}

impl Machine {
    pub fn here() -> Self {
        let var = |name| clean(&std::env::var(name).unwrap_or_default());
        // The first is the host's, seen from inside a Flatpak.
        let os_release = ["/run/host/os-release", "/etc/os-release", "/usr/lib/os-release"]
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        Machine {
            package: package(),
            os: os(&os_release),
            desktop: var("XDG_CURRENT_DESKTOP"),
            session: var("XDG_SESSION_TYPE"),
            gpu: gpu_makes(gpu::cards().iter().map(|card| card.vendor)),
            hardware: crate::diagnostics::hardware(),
        }
    }
}

/// `flatpak`, `appimage`, `deb`, `rpm`, `nix`, `unknown`, or for pacman the
/// package's own name, as there are three in the AUR.
fn package() -> String {
    let method = crate::diagnostics::install_method();
    // The rest of an `unknown (...)` is prose for a bug report.
    let word = method.split(' ').next().unwrap_or_default();
    if word != "arch" {
        return clean(word);
    }
    let owner = std::env::current_exe().ok().and_then(|exe| Command::new("pacman").arg("-Qoq").arg(exe).output().ok());
    let owner = owner.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    pacman_package(&owner).into()
}

/// Only names the project publishes; somebody's own package may be named after them.
fn pacman_package(owner: &str) -> &'static str {
    match owner {
        "cordial" => "arch cordial",
        "cordial-bin" => "arch cordial-bin",
        "cordial-git" => "arch cordial-git",
        _ => "arch other",
    }
}

/// `ID` and `VERSION_ID`. A rolling distribution has no version.
fn os(os_release: &str) -> (String, String) {
    let field = |key: &str| {
        let value = os_release.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
        value.unwrap_or_default().trim().trim_matches(['"', '\'']).to_string()
    };
    let version = field("VERSION_ID");
    (clean(&field("ID")), if version.is_empty() { "rolling".into() } else { clean(&version) })
}

fn gpu_makes(vendors: impl Iterator<Item = u32>) -> String {
    let mut makes: Vec<_> = vendors
        .map(|vendor| match vendor {
            0x10de => "nvidia",
            0x1002 | 0x1022 => "amd",
            0x8086 => "intel",
            _ => "other",
        })
        .collect();
    makes.sort_unstable();
    makes.dedup();
    clean(&makes.join("+"))
}

/// These come from files and variables anybody can edit, and Aptabase refuses an
/// `osName` over 30 characters.
fn clean(text: &str) -> String {
    let kept: String = text.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.:+".contains(*c)).take(30).collect();
    if kept.is_empty() {
        "unknown".into()
    } else {
        kept
    }
}

/// Everything that is sent. Adding to it means changing `docs/usage-count.md`,
/// which lists it, and ADR-100.
fn event(now: &glib::DateTime, first: First, machine: &Machine) -> Result<Value, String> {
    let version = cordial_shell::version::VERSION;
    Ok(json!({
        "timestamp": now.format("%Y-%m-%dT%H:%M:%SZ").map_err(|e| e.to_string())?.as_str(),
        // Required. New each time, so it joins nothing to anything.
        "sessionId": glib::uuid_string_random().as_str(),
        "eventName": "daily",
        "systemProps": {
            // Kept apart from the real numbers in Aptabase.
            "isDebug": cfg!(debug_assertions),
            "osName": machine.os.0,
            "osVersion": machine.os.1,
            "appVersion": version,
            "sdkVersion": format!("cordial@{version}"),
        },
        "props": {
            // What this Cordial was built for.
            "arch": std::env::consts::ARCH,
            "package": machine.package,
            "desktop": machine.desktop,
            "session": machine.session,
            "gpu": machine.gpu,
            "first_this_week": first.this_week,
            "first_this_month": first.this_month,
        },
    }))
}

/// Hand `body` to Aptabase as Cordial's.
pub fn post(endpoint: &str, body: &Value) -> Result<(), String> {
    let agent = cordial_update::url_policy::agent(Duration::from_secs(10), Duration::from_secs(20));
    let mut response = agent
        .post(endpoint)
        .header("App-Key", APP_KEY)
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| e.to_string())?;
    let body = response.body_mut().with_config().limit(64 * 1024).read_to_string().map_err(|e| e.to_string())?;
    recorded(response.status().as_u16(), &body)
}

/// Aptabase answers 200 to an event it drops, for an unknown key or a full
/// plan, and says so only in the body.
fn recorded(status: u16, body: &str) -> Result<(), String> {
    let error = serde_json::from_str::<Value>(body).ok().and_then(|v| Some(v.get("error")?.to_string()));
    match (status, error) {
        (200..=299, None) => Ok(()),
        (_, Some(error)) => Err(format!("Aptabase answered {status}: {error}")),
        (_, None) => Err(format!("Aptabase answered {status}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i32, month: i32, day: i32) -> glib::DateTime {
        glib::DateTime::from_utc(year, month, day, 13, 5, 9.0).unwrap()
    }

    #[test]
    fn a_day_is_counted_once_and_says_whether_it_opens_a_week_or_month() {
        let on = |y, m, d| periods(&at(y, m, d)).unwrap();
        let first = |this_week, this_month| Some(First { this_week, this_month });
        assert_eq!(on(2026, 12, 28), "2026-12-28 2026-W53 2026-12");

        assert_eq!(first_in("", &on(2026, 12, 28)), first(true, true), "never counted");
        assert_eq!(first_in(&on(2026, 12, 28), &on(2026, 12, 28)), None);
        assert_eq!(first_in(&on(2026, 12, 28), &on(2026, 12, 29)), first(false, false));
        assert_eq!(first_in(&on(2026, 12, 20), &on(2026, 12, 21)), first(true, false), "Sunday to Monday");
        // The same ISO week on both sides of the year.
        assert_eq!(first_in(&on(2026, 12, 31), &on(2027, 1, 1)), first(false, true));
        assert_eq!(first_in(&on(2025, 12, 28), &on(2026, 12, 28)), first(true, true), "a year later");
        assert_eq!(first_in("damaged", &on(2026, 12, 28)), first(true, true));
    }

    /// The whole event, so that nothing joins it without this test, and the
    /// documents that list it, being changed.
    #[test]
    fn the_event_is_what_the_user_page_lists_and_no_more() {
        let machine = Machine {
            package: "arch cordial-bin".into(),
            os: ("fedora".into(), "44".into()),
            desktop: "KDE".into(),
            session: "wayland".into(),
            gpu: "amd".into(),
            hardware: Some("PS4"),
        };
        let mut event = event(&at(2026, 12, 28), First { this_week: true, this_month: false }, &machine).unwrap();
        let session = event["sessionId"].take();
        assert_eq!(session.as_str().unwrap().len(), 36, "Aptabase refuses a longer one");
        let version = cordial_shell::version::VERSION;
        let expected = json!({
            "timestamp": "2026-12-28T13:05:09Z",
            "sessionId": null,
            "eventName": "daily",
            "systemProps": {
                "isDebug": cfg!(debug_assertions),
                "osName": "fedora",
                "osVersion": "44",
                "appVersion": version,
                "sdkVersion": format!("cordial@{version}"),
            },
            "props": {
                "arch": std::env::consts::ARCH,
                "package": "arch cordial-bin",
                "desktop": "KDE",
                "session": "wayland",
                "gpu": "amd",
                "first_this_week": true,
                "first_this_month": false,
            },
        });
        assert_eq!(event, expected);
    }

    #[test]
    fn the_machine_is_described_in_a_few_known_words() {
        assert_eq!(os("NAME=\"Fedora Linux\"\nVERSION_ID=44\nID=fedora\n"), ("fedora".into(), "44".into()));
        assert_eq!(os("ID=\"opensuse-leap\"\nVERSION_ID=\"15.6\""), ("opensuse-leap".into(), "15.6".into()));
        assert_eq!(os("ID=arch\nBUILD_ID=rolling"), ("arch".into(), "rolling".into()));
        assert_eq!(os("").0, "unknown");
        assert_eq!(gpu_makes([0x1002, 0x10de, 0x1002].into_iter()), "amd+nvidia");
        assert_eq!(gpu_makes(std::iter::empty()), "unknown");
        assert_eq!(pacman_package("cordial-git"), "arch cordial-git");
        assert_eq!(pacman_package("cordial-of-jane"), "arch other");
        assert_eq!(clean("ubuntu:GNOME"), "ubuntu:GNOME");
        assert_eq!(clean("/home/jane \n{}"), "homejane");
        assert_eq!(clean(&"x".repeat(99)).len(), 30);
    }

    #[test]
    fn a_dropped_event_is_not_taken_for_a_recorded_one() {
        assert_eq!(recorded(200, "{}"), Ok(()));
        let dropped = r#"{"error":"Application not found. Events are not being recorded."}"#;
        assert!(recorded(200, dropped).unwrap_err().contains("not found"));
        assert!(recorded(400, "Event is too old.").is_err());
    }

    #[test]
    fn launchers_started_together_are_counted_once() {
        let dir = std::env::temp_dir().join(format!("cordial-usage-claim-{}", std::process::id()));
        let state = dir.join("not-there-yet/usage-count");
        let first = claim(&state).unwrap();
        assert!(first.is_some());
        assert!(claim(&state).unwrap().is_none(), "a second launcher while the first is sending");
        drop(first);
        assert!(claim(&state).unwrap().is_some(), "a later start");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_checkout_is_never_counted() {
        use crate::diagnostics::{from_checkout, in_build_tree};
        let built = |path: &str| in_build_tree(std::path::Path::new(path));
        assert!(built("/src/cordial/target/debug/deps/cordial_shell"));
        assert!(built("/src/target-worktree/release/cordial"));
        assert!(!built("/usr/bin/cordial"));
        // This test binary is in one only if the target directory is so named.
        assert!(!from_checkout() || !counted_here());
    }
}

//! The half of the doctor that needs the launcher's own state, and the `cordial
//! --doctor` command. The machine checks are in `cordial_shell::doctor`.
//!
//! Never calls `install::resolve`, which may verify a signature and stall the
//! report screen; it reads what the store's entries record, as
//! `diagnostics::roblox` does.

use crate::install;
use cordial_shell::doctor::{self, check, Check, Inputs, Level};
use cordial_update::store::{self, Entry, Refusal};
use std::time::Duration;

/// Every check, in the order a reader wants them: can it run at all, then the
/// Roblox build, then the machine. `offline` skips the one network question,
/// whether a newer build is on offer.
pub fn checks(offline: bool) -> Vec<Check> {
    let config = crate::shell_config::load(&crate::shell_config::path());
    let mut out = vec![loader()];
    out.extend(roblox(offline));
    out.extend(doctor::machine(&Inputs { gamemode: config.gamemode, probe_vulkan: true }));
    if cordial_shell::vr::HOST_SUPPORTED {
        let setting = config.vr_openxr_runtime.as_deref();
        out.extend(doctor::vr(&cordial_shell::vr::Readiness::gather(setting), setting.is_some()));
    }
    out.extend(rosemary(crate::launch::effective_runtime(config.game_runtime.as_deref()) == Some("rosemary")));
    out
}

/// Cordial (rosemary) (ADR-066): its runtime, a Rosemary to run and a kept
/// macOS build. Silent unless chosen or installed; chosen and incomplete is
/// `Fail`, because Play would refuse.
fn rosemary(chosen: bool) -> Vec<Check> {
    let runtime = crate::launch::rosemary_runtime_path();
    if !chosen && runtime.is_err() {
        return Vec::new();
    }
    let missing = if chosen { Level::Fail } else { Level::Info };
    let mut out = Vec::new();
    out.push(match &runtime {
        Ok(path) => check(Level::Ok, format!("Rosemary: cordial-rosemary is at {}", path.display()), ""),
        Err(why) => check(
            missing,
            "Rosemary: cordial-rosemary, the macOS runtime, is missing",
            format!("{why}\nInstall it beside cordial-shell."),
        ),
    });
    let found = cordial_update::rosemary::present_now();
    out.push(match found {
        Some(path) => check(Level::Ok, format!("Rosemary: rosemary is at {}", path.display()), ""),
        None => check(
            missing,
            "Rosemary: no Rosemary is downloaded, on PATH, or named by CORDIAL_ROSEMARY",
            "Press Play with Rosemary chosen and Cordial downloads it (ADR-068), or point CORDIAL_ROSEMARY at the executable.",
        ),
    });
    let root = store::macos_root();
    out.push(match cordial_update::mac::install::kept(&root).last() {
        Some(upload) => check(Level::Ok, format!("Rosemary: macOS build {upload} is kept"), ""),
        None => check(
            missing,
            "Rosemary: no macOS Roblox build has been downloaded",
            "Open Settings, then Version, and download the macOS build.",
        ),
    });
    out
}

/// `cordial --doctor [--offline]`. Returns the exit status: 1 only when a
/// check failed, so a script can tell "will not start" from "worth a look".
pub fn run(args: &[String]) -> u8 {
    let offline = args.iter().any(|a| a == "--offline");
    if let Some(other) = args.iter().find(|a| !matches!(a.as_str(), "--offline" | "--doctor")) {
        eprintln!("cordial: unexpected argument {other:?}; --doctor takes only --offline");
        return 2;
    }
    let checks = checks(offline);
    print!("{}", doctor::render(&checks));
    doctor::exit_status(&checks)
}

fn loader() -> Check {
    match crate::launch::loader_path() {
        Ok(path) => check(Level::Ok, format!("cordial-run is at {}", path.display()), ""),
        Err(why) => check(
            Level::Fail,
            "cordial-run, the program that runs Roblox, is missing",
            format!(
                "{why}\nInstall both binaries into one directory, e.g.\n\
                 install -Dm755 target/release/cordial-shell target/release/cordial-run -t ~/.local/bin/"
            ),
        ),
    }
}

fn roblox(offline: bool) -> Vec<Check> {
    let config = crate::shell_config::load(&crate::shell_config::path());
    let pinned =
        cordial_shell::profile::dir(&config.profile).ok().and_then(|d| cordial_shell::profile::pinned_version(&d));
    let (mut out, installed) = store_checks(&store::list(), pinned.as_deref(), install::override_apk().as_deref());
    let Some(installed) = installed else { return out };
    if offline || install::updates_blocked().is_some() {
        return out;
    }
    match newest_online(Duration::from_secs(5)) {
        Some(newest)
            if cordial_update::version::is_newer(&newest, &installed)
                && cordial_update::broken::kept(&store::root()).lists(&newest) =>
        {
            out.push(check(Level::Info, install::held_back_line(&installed, &newest), ""))
        }
        Some(newest) if cordial_update::version::is_newer(&newest, &installed) => {
            out.push(check(Level::Info, format!("Roblox {newest} is available"), "Settings, Version installs it."))
        }
        Some(_) => out.push(check(Level::Ok, "Roblox is the newest build on offer", "")),
        None => out.push(check(
            Level::Warn,
            "could not reach the download mirror to check for updates",
            "Roblox refuses clients that are too old. If joining fails with an update message, \
             check the connection and update from Settings.",
        )),
    }
    out
}

/// What the store says, with no network: the check naming the build the chosen
/// profile runs, and the version to compare with what is on offer. None for a
/// pinned profile, which a newer build would not move.
fn store_checks(
    entries: &[Entry],
    pinned: Option<&str>,
    overridden: Option<&std::path::Path>,
) -> (Vec<Check>, Option<String>) {
    if let Some(apk) = overridden {
        return (
            vec![if apk.is_file() {
                check(
                    Level::Info,
                    format!("CORDIAL_APK names {} for this run", apk.display()),
                    "The store is not used while it is set, and nothing is downloaded for it.",
                )
            } else {
                check(
                    Level::Fail,
                    format!("CORDIAL_APK names {}, which does not exist", apk.display()),
                    "CORDIAL_APK points at a file that is not there; unset it or correct it.",
                )
            }],
            None,
        );
    }
    if entries.is_empty() {
        return (
            vec![check(
                Level::Info,
                "Roblox is not installed yet",
                "Press Download Roblox in the launcher. It fetches a build once, about 230 MB.",
            )],
            None,
        );
    }
    let build = match install::chosen(entries, pinned) {
        Ok(build) => build,
        Err(Refusal::NothingUsable { .. }) => {
            return (
                vec![check(
                    Level::Fail,
                    "Cordial's store holds Roblox builds it cannot run",
                    "A build is only run once it holds its own APK and Cordial has checked who signed \
                     it. Download Roblox again from Settings.",
                )],
                None,
            );
        }
        Err(refusal) => {
            return (vec![check(Level::Fail, refusal.to_string(), "Choose another version in Settings.")], None)
        }
    };
    let how = build.provenance.map(|p| p.label()).unwrap_or_else(|| "source not recorded".into());
    let pin = if pinned.is_some() { ", pinned" } else { "" };
    let newer_matters = pinned.is_none().then(|| build.version.clone());
    (vec![check(Level::Ok, format!("Roblox {} ({how}{pin})", build.version), "")], newer_matters)
}

/// The newest build any source can supply, or `None` if nothing answered in
/// `limit`. An overrunning request thread is left to die with the process,
/// which `--doctor` is about to end; the report screen never asks.
fn newest_online(limit: Duration) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(cordial_update::provider::newest_obtainable());
    });
    rx.recv_timeout(limit).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DESKTOP_ID` lives in the library and `APP_ID` in `main.rs`; the Play
    /// button check compares against the first, so a rename that changed only
    /// the second would report a healthy registration as somebody else's.
    #[test]
    fn the_desktop_id_is_the_application_id() {
        assert_eq!(doctor::DESKTOP_ID, format!("{}.desktop", crate::APP_ID));
    }

    #[test]
    fn an_unknown_argument_is_refused_rather_than_ignored() {
        assert_eq!(run(&["--doctor".into(), "--bogus".into()]), 2);
    }

    fn entry(version: &str, launchable: bool) -> Entry {
        Entry {
            version: version.into(),
            dir: std::path::PathBuf::from("/x").join(version),
            loaded_by: None,
            bytes: 0,
            complete: launchable,
            content_hash: None,
            signer: launchable.then(|| "ab".repeat(32)),
            provenance: Some(store::Provenance { source: store::Source::Mirror, at: Some(1_791_081_816) }),
            version_code: None,
            known_broken: false,
        }
    }

    #[test]
    fn an_empty_store_says_to_download_and_a_good_one_names_its_build_and_how_it_came() {
        let (out, installed) = store_checks(&[], None, None);
        assert_eq!(out[0].level, Level::Info);
        assert!(out[0].fix.contains("Download Roblox"));
        assert_eq!(installed, None);

        let (out, installed) = store_checks(&[entry("2.736.0.1408", true), entry("2.738.0.1397", true)], None, None);
        assert_eq!(out[0].level, Level::Ok);
        assert!(
            out[0].what.contains("2.738.0.1397") && out[0].what.contains("Downloaded on 4 Oct 2026"),
            "{:?}",
            out[0]
        );
        assert_eq!(installed.as_deref(), Some("2.738.0.1397"));

        let both = [entry("2.736.0.1408", true), entry("2.738.0.1397", true)];
        let (out, installed) = store_checks(&both, Some("2.736.0.1408"), None);
        assert!(out[0].what.contains("2.736.0.1408") && out[0].what.contains("pinned"), "{:?}", out[0]);
        assert_eq!(installed, None);
    }

    #[test]
    fn a_store_with_nothing_runnable_is_a_failure_with_a_fix() {
        let (out, installed) = store_checks(&[entry("2.738.0.1397", false)], None, None);
        assert_eq!(out[0].level, Level::Fail);
        assert!(!out[0].fix.is_empty());
        assert_eq!(installed, None);
    }

    #[test]
    fn a_missing_override_is_a_failure_with_a_fix_and_a_present_one_is_only_said() {
        let dir = tempfile::tempdir().unwrap();
        let (out, _) = store_checks(&[], None, Some(&dir.path().join("not-there.apk")));
        assert_eq!(out[0].level, Level::Fail, "{out:?}");
        assert!(!out[0].fix.is_empty());
        let there = dir.path().join("there.apk");
        std::fs::write(&there, b"x").unwrap();
        let (out, installed) = store_checks(&[entry("2.738.0.1397", true)], None, Some(&there));
        assert_eq!(out[0].level, Level::Info);
        assert_eq!(installed, None, "the store says nothing about what an override runs");
    }
}

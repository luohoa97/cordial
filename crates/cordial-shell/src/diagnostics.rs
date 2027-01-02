//! One block of text that makes a bug report actionable. The Roblox build and
//! how Cordial was installed matter most, as the packages fail differently
//! (ADR-032).
//!
//! It gets pasted into a public issue, so no account name, token or profile
//! name (profile names often name the account, ADR-007) and no path under
//! `$HOME`. `uname -a` includes the hostname; it is kept for the kernel and
//! architecture, and the user can delete it.
//!
//! No `Engine` line, since `Roblox` already is the engine's version and a
//! second reading scans the 118 MB library. No `Audio` line, since only the
//! client knows which backend answered.
//!
//! A field that cannot be established says `unknown`; it is never omitted or
//! guessed.

use std::path::{Path, PathBuf};

/// Whether this runs from a build tree. `/target/` or `/target-` anywhere, since
/// `CARGO_TARGET_DIR` and custom profiles move the tree.
pub fn from_checkout() -> bool {
    std::env::current_exe().is_ok_and(|exe| in_build_tree(&exe))
}

pub(crate) fn in_build_tree(exe: &Path) -> bool {
    let shown = exe.display().to_string();
    shown.contains("/target/") || shown.contains("/target-")
}

/// For a copy no package claims, which is the only clue to where it came from.
pub fn log_unknown_install() {
    // Every unowned answer starts with it; `/opt` and `/home` add why in brackets.
    if !install_method().starts_with("unknown") {
        return;
    }
    if let Some(folder) = std::env::current_exe().ok().as_deref().and_then(top_folder) {
        tracing::info!(target: "cordial", "install type unknown, running from {folder}");
    }
}

/// `/opt` of `/opt/cordial/bin/cordial-shell`, and never anything below it,
/// which can name the user.
fn top_folder(exe: &Path) -> Option<String> {
    let mut parts = exe.parent()?.components().skip(1);
    Some(format!("/{}", parts.next()?.as_os_str().to_string_lossy()))
}

/// How this copy was installed, detected at run time because a constant baked
/// in at build time would be wrong for a checkout.
pub fn install_method() -> String {
    // Flatpak first, and by the file rather than by `FLATPAK_ID`: the variable
    // is set for anything the sandbox spawns, the file is the sandbox itself.
    if Path::new("/.flatpak-info").exists() {
        return "flatpak".into();
    }
    // Before the package managers, because an AppImage on a Fedora host would
    // otherwise fall through to them and be reported as not-installed.
    if appimage().is_some() {
        return "appimage".into();
    }

    let Ok(exe) = std::env::current_exe() else {
        return "unknown".into();
    };
    let shown = exe.display().to_string();
    if from_checkout() {
        return "cargo (built from a checkout)".into();
    }
    // The flake's package, or a nixpkgs one. No package manager below owns a
    // store path, so the first Nix build reported `unknown`.
    if shown.starts_with("/nix/store/") {
        return "nix".into();
    }

    // Ask each package manager present who owns the binary; all exit non-zero
    // when nothing does.
    for (tool, args, name) in [
        ("dpkg", vec!["-S", shown.as_str()], "deb"),
        ("rpm", vec!["-qf", shown.as_str()], "rpm"),
        ("pacman", vec!["-Qo", shown.as_str()], "arch"),
    ] {
        let ok = std::process::Command::new(tool)
            .args(&args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return name.into();
        }
    }
    // Say roughly where it is rather than a bare `unknown`. Top-level directory
    // only: a path under `$HOME` is usually somebody's name.
    let root = std::path::Path::new(&shown).components().nth(1).map(|c| c.as_os_str().to_string_lossy().to_string());
    match root.as_deref() {
        Some("usr") | Some("opt") => "unknown (installed under /usr or /opt, no package owns it)".into(),
        Some("home") | Some("var") | Some("root") => "unknown (a local copy, not from a package)".into(),
        _ => "unknown".into(),
    }
}

/// The AppImage this program is in, and where that is mounted.
pub fn appimage() -> Option<(PathBuf, PathBuf)> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    appimage_of(&std::env::current_exe().ok()?, var("APPIMAGE")?, var("APPDIR")?)
}

/// The variables alone do not say: whatever a terminal or an editor that is itself
/// an AppImage starts inherits them, a packaged Cordial among it.
fn appimage_of(exe: &Path, image: PathBuf, appdir: PathBuf) -> Option<(PathBuf, PathBuf)> {
    let mounted = appdir.canonicalize().ok()?;
    exe.starts_with(mounted).then_some((image, appdir))
}

/// `PRETTY_NAME` out of `/etc/os-release`, which is the one field every
/// distribution sets and the one a human recognises.
fn distro() -> String {
    distro_in(&["/etc/os-release", "/usr/lib/os-release"])
}

fn distro_in(paths: &[&str]) -> String {
    // `/etc/os-release` first and `/usr/lib/os-release` second, which is the
    // order the spec gives: the first is the local override and the second is
    // the vendor's, and an image-based system may have only the latter.
    for path in paths {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
                return value.trim().trim_matches('"').to_string();
            }
        }
    }
    "unknown".into()
}

fn uname(what: &str) -> String {
    std::process::Command::new("uname")
        .arg(what)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn session() -> String {
    let kind = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());
    match std::env::var("XDG_CURRENT_DESKTOP") {
        Ok(desktop) if !desktop.is_empty() => format!("{kind} ({desktop})"),
        _ => kind,
    }
}

/// The Roblox build the chosen profile runs and how Cordial came to know it,
/// read from the store as a launch does (ADR-054). `CORDIAL_APK` is said when
/// set, since the store then says nothing about what runs.
fn roblox() -> String {
    if let Some(apk) = crate::install::override_apk() {
        let engine = roblox_in(&crate::install::engine_cache());
        return format!("{engine}, CORDIAL_APK override ({})", apk.file_name().and_then(|n| n.to_str()).unwrap_or("?"));
    }
    let config = crate::shell_config::load(&crate::shell_config::path());
    let pinned =
        cordial_shell::profile::dir(&config.profile).ok().and_then(|d| cordial_shell::profile::pinned_version(&d));
    roblox_from(&cordial_update::store::list(), pinned.as_deref())
}

/// Split from [`roblox`] so the branches are testable without a store.
fn roblox_from(entries: &[cordial_update::store::Entry], pinned: Option<&str>) -> String {
    use cordial_update::store::Refusal;
    match crate::install::chosen(entries, pinned) {
        Ok(e) => {
            let how = e.provenance.map(|p| p.label()).unwrap_or_else(|| "source not recorded".into());
            let pin = if pinned.is_some() { ", pinned" } else { "" };
            format!("{} ({how}{pin})", e.version)
        }
        Err(Refusal::Empty) => "none (nothing in Cordial's store yet)".into(),
        Err(Refusal::NothingUsable { .. }) => {
            "none runnable (the store holds builds without an APK or a checked signature)".into()
        }
        // A pin that cannot be honoured: say which, not the newest build.
        Err(refusal) => format!("none ({refusal})"),
    }
}

/// Split from [`roblox`] to be testable: `engine_cache()` reads the
/// process-wide `XDG_CACHE_HOME`.
fn roblox_in(dir: &std::path::Path) -> String {
    if let Some(v) = cordial_update::cache::recorded_version(dir) {
        return format!("{v} (fetched by Cordial)");
    }
    match cordial_update::engine::installed_version(dir) {
        Some(v) => format!("{v} (read from the extracted library)"),
        None => "unknown (no extracted library to read a version from)".into(),
    }
}

/// Which runtime Play starts, and for Cordial (rosemary) the macOS build it
/// would run. The `Roblox` row is the Android build whichever this says.
fn runtime() -> String {
    let config = crate::shell_config::load(&crate::shell_config::path());
    runtime_from(
        crate::launch::effective_runtime(config.game_runtime.as_deref()),
        config.rosemary_build.as_deref(),
        &cordial_update::store::macos_root(),
    )
}

fn runtime_from(runtime: Option<&str>, pinned: Option<&str>, macos_root: &Path) -> String {
    if runtime != Some("rosemary") {
        return "Android".into();
    }
    match cordial_update::mac::install::playable(macos_root, pinned) {
        Some(build) => format!("Rosemary, macOS build {build}"),
        None => "Rosemary, no macOS build kept".into(),
    }
}

/// The Quest build, the OpenXR runtime "Play in VR" would use, and WiVRn's
/// server when that is the runtime (ADR-053).
fn vr() -> String {
    if !cordial_shell::vr::COMPILED_IN {
        return "not in this build (built without the `vr` feature)".into();
    }
    if !cordial_shell::vr::HOST_SUPPORTED {
        return "not available on this architecture".into();
    }
    let config = crate::shell_config::load(&crate::shell_config::path());
    cordial_shell::vr::Readiness::gather(config.vr_openxr_runtime.as_deref()).summary()
}

/// `PS4`, or `None` on anything else. Said in saved logs and log reports, since a
/// PS4 running Linux otherwise looks like any PC with an AMD card. Nothing else
/// about the hardware is told.
pub fn hardware() -> Option<&'static str> {
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    hardware_of(&read("/proc/sys/kernel/osrelease"), &read("/sys/class/dmi/id/board_name"))
}

/// The board name needs `CONFIG_DMIID`, so the kernel's release is read too.
fn hardware_of(kernel: &str, board: &str) -> Option<&'static str> {
    (board.trim() == "PlayStation 4" || kernel.to_ascii_lowercase().contains("ps4")).then_some("PS4")
}

/// The machine in one line, for the top of the session log. Not the hostname,
/// so not `uname -a`. No install method: asking the package manager took up to
/// 7.8 s (ADR-045), and this runs before the window.
pub fn machine() -> String {
    format!("{}, {}, {}", distro(), session(), uname("-srm"))
}

/// The whole block, ready to paste into an issue.
pub fn report() -> String {
    let mut out = String::new();
    let rows = [
        // Two rows: one would read as two bracket groups with different
        // meanings.
        ("Cordial", cordial_shell::version::full()),
        // The identifier only: the row above names the version, and the block
        // is pasted into the project's own tracker.
        ("Licence", "GPL-3.0-or-later".into()),
        ("Install", install_method()),
        // Whether the release workflows built this or somebody else did. A
        // hint for triage and nothing more; see `version::Origin`, and it names
        // a public repository, never a path.
        ("Build", cordial_shell::version::origin().text()),
        ("Roblox", roblox()),
        ("Runtime", runtime()),
        ("System", uname("-a")),
        ("Distro", distro()),
        ("Session", session()),
        // Always present, saying so when there is no NVIDIA module: a
        // mismatched Flatpak driver extension looks like "no supported graphics
        // device".
        ("Graphics", cordial_shell::nvidia::graphics_line()),
        // Always present, like Graphics: "no Quest build" is itself the
        // answer to most VR reports. Names, never paths -- a Flatpak manifest
        // path is fine, a home-directory one is a person's name.
        ("VR", vr()),
    ];
    for (label, value) in rows {
        out.push_str(&format!("{label:<9} {value}\n"));
    }
    if let Some(hardware) = hardware() {
        out.push_str(&format!("hardware: {hardware}\n"));
    }
    out
}

/// [`report`] with the doctor's checks under it, for Copy and Save.
/// `doctor::render` shows the home directory as `~` and names no profile, so it
/// is still safe to paste.
pub fn with_checks(block: &str, checks: &[cordial_shell::doctor::Check]) -> String {
    format!("{block}\nChecks\n{}", cordial_shell::doctor::render(checks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_top_folder_of_an_unknown_install_is_told() {
        assert_eq!(top_folder(Path::new("/home/sam/apps/cordial-shell")).as_deref(), Some("/home"));
        assert_eq!(top_folder(Path::new("/cordial-shell")), None);
    }

    /// Every label is present with a value: a field that silently vanishes
    /// reads as a complete report.
    #[test]
    fn every_field_is_present_and_says_something() {
        // Counted from this list, so no separate literal can drift.
        const LABELS: [&str; 11] = [
            "Cordial", "Licence", "Install", "Build", "Roblox", "Runtime", "System", "Distro", "Session", "Graphics",
            "VR",
        ];
        let text = report();
        for label in LABELS {
            let line =
                text.lines().find(|l| l.starts_with(label)).unwrap_or_else(|| panic!("no {label} line in:\n{text}"));
            let value = line[label.len()..].trim();
            assert!(!value.is_empty(), "{label} has no value in:\n{text}");
        }
        let extra = usize::from(hardware().is_some());
        assert_eq!(text.lines().count(), LABELS.len() + extra, "unexpected line count:\n{text}");
    }

    #[test]
    fn only_a_ps4_is_named() {
        assert_eq!(hardware_of("6.15.4\n", "PlayStation 4\n"), Some("PS4"));
        assert_eq!(hardware_of("5.4.247-PS4-baikal\n", ""), Some("PS4"));
        assert_eq!(hardware_of("7.3.11-zen1-2-zen\n", "B650 GAMING PLUS\n"), None);
    }

    #[test]
    fn the_runtime_row_names_the_macos_build_that_would_run() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(runtime_from(None, None, root), "Android");
        assert_eq!(runtime_from(Some("rosemary"), None, root), "Rosemary, no macOS build kept");
        let build = root.join("version-0123456789abcdef");
        std::fs::create_dir_all(build.join("RobloxPlayer.app/Contents/MacOS")).unwrap();
        std::fs::write(build.join("RobloxPlayer.app/Contents/MacOS/RobloxPlayer"), "").unwrap();
        std::fs::write(build.join("verified"), "").unwrap();
        assert_eq!(runtime_from(Some("rosemary"), None, root), "Rosemary, macOS build version-0123456789abcdef");
    }

    /// The block is pasted in public, so no line may carry a home directory.
    #[test]
    fn the_block_carries_no_home_directory() {
        let text = report();
        if let Some(home) = std::env::var_os("HOME") {
            let home = home.to_string_lossy().to_string();
            if !home.is_empty() && home != "/" {
                assert!(!text.contains(&home), "the diagnostics block leaked {home}:\n{text}");
            }
        }
    }

    /// `uname -a` has the hostname as its second word; `-srm` is three words.
    #[test]
    fn the_machine_line_names_the_kernel_and_not_the_host() {
        let kernel = uname("-srm");
        assert_eq!(kernel.split_whitespace().count(), 3, "{kernel}");
        assert!(machine().ends_with(&kernel), "{}", machine());
    }

    /// The copied text is the block and then the checks, and the block is
    /// unchanged: `--diagnostics` and the templates read it by its labels.
    #[test]
    fn the_checks_follow_the_block_without_changing_it() {
        use cordial_shell::doctor::{check, Level};
        let block = report();
        let full = with_checks(&block, &[check(Level::Warn, "odd", "do this")]);
        assert!(full.starts_with(&block));
        assert!(full.contains("\nChecks\nwarn  odd\n      do this\n"), "{full}");
        assert!(full.trim_end().ends_with("1 warning; Roblox should still start."), "{full}");
    }

    #[test]
    fn an_appimage_that_only_started_cordial_is_not_cordials() {
        let appdir = tempfile::tempdir().unwrap();
        let of = |exe: &Path| appimage_of(exe, "/x/Editor.AppImage".into(), appdir.path().into());
        assert_eq!(of(Path::new("/usr/bin/cordial-shell")), None);
        assert!(of(&appdir.path().canonicalize().unwrap().join("usr/bin/cordial-shell")).is_some());
    }

    /// An unreadable `os-release` is `unknown`, not a panic and not a blank.
    #[test]
    fn a_missing_field_says_unknown_rather_than_nothing() {
        assert_eq!(distro_in(&["/nonexistent/os-release"]), "unknown");
        assert_eq!(uname("--not-an-option"), "unknown");
        let m = install_method();
        assert!(!m.is_empty(), "install_method must always answer something");
    }
}

#[cfg(test)]
mod roblox_version_tests {
    use super::{roblox_from, roblox_in};

    /// With neither a record nor a library, "unknown" must say why. See
    /// `roblox_in`.
    #[test]
    fn an_empty_cache_says_there_is_nothing_to_read_rather_than_blaming_the_apk() {
        let dir = std::env::temp_dir().join("cordial-diag-empty-cache");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let out = roblox_in(&dir);
        assert!(out.starts_with("unknown"), "{out}");
        assert!(out.contains("no extracted library"), "{out}");
        assert!(!out.contains("did not fetch"), "the old wording is the bug: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recorded version still wins, and still says so. It is the stronger
    /// claim about provenance even though the scan is the stronger claim about
    /// what will actually load.
    #[test]
    fn a_recorded_version_is_reported_as_fetched() {
        let dir = std::env::temp_dir().join("cordial-diag-recorded-cache");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        cordial_update::cache::record_version(&dir, "2.736.0.1408").expect("record");
        assert_eq!(roblox_in(&dir), "2.736.0.1408 (fetched by Cordial)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn kept(
        version: &str,
        runnable: bool,
        source: Option<cordial_update::store::Source>,
    ) -> cordial_update::store::Entry {
        cordial_update::store::Entry {
            version: version.into(),
            dir: std::path::PathBuf::from("/x").join(version),
            loaded_by: None,
            bytes: 0,
            complete: runnable,
            content_hash: None,
            signer: runnable.then(|| "ab".repeat(32)),
            provenance: source.map(|source| cordial_update::store::Provenance { source, at: Some(1_791_081_816) }),
            version_code: None,
            known_broken: false,
        }
    }

    /// The report names the build a profile on Latest runs and how it came,
    /// and says plainly when there is none, which are different claims.
    #[test]
    fn the_report_names_the_latest_runnable_build_and_how_it_arrived() {
        use cordial_update::store::Source;
        let both = [kept("2.736.0.1408", true, Some(Source::Sober)), kept("2.738.0.1397", true, Some(Source::Mirror))];
        assert_eq!(roblox_from(&both, None), "2.738.0.1397 (Downloaded on 4 Oct 2026)");
        assert_eq!(roblox_from(&[kept("2.736.0.1408", true, None)], None), "2.736.0.1408 (source not recorded)");
        assert!(roblox_from(&[], None).starts_with("none (nothing"));
        assert!(roblox_from(&[kept("2.740.0.1", false, None)], None).starts_with("none runnable"));
    }

    #[test]
    fn a_pinned_profile_is_reported_as_its_pin_and_never_as_the_newest() {
        let both = [kept("2.742.0.1", true, None), kept("2.748.0.1", true, None)];
        assert_eq!(roblox_from(&both, Some("2.742.0.1")), "2.742.0.1 (source not recorded, pinned)");
        let gone = roblox_from(&both, Some("2.700.0.1"));
        assert!(gone.starts_with("none (") && gone.contains("2.700.0.1") && !gone.contains("2.748"), "{gone}");
    }
}

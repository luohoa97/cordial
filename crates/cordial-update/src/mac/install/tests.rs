//! A signed Player cannot be built or committed here, so the keep path is
//! proved by the ignored live test in `mac/mod.rs`; these prove the refusals,
//! which are the half that must never regress.

use super::*;
use crate::provider::Cancel;
use crate::scratch;
use std::io::Write;

fn zip_with(path: &Path, files: &[(&str, &[u8])]) {
    let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in files {
        w.start_file(*name, zip::write::SimpleFileOptions::default().unix_permissions(0o755)).unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap();
}

const UPLOAD: &str = "version-0123456789abcdef";

/// Unlocks and then closes. Closing alone is not enough to assert on: another
/// test starting a process holds a copy of the descriptor until it execs, and
/// the lock lasts as long as any copy, so `remove` straight afterwards was
/// refused now and then. The launcher must not unlock, see [`hold_in_use`].
fn release(held: std::fs::File) {
    drop(crate::store::Held(held));
}

#[test]
fn a_key_that_is_not_a_cdn_build_name_is_never_joined_to_a_path() {
    let root = scratch("badkey");
    for bad in ["../x", "version-", "version-zz", "x/y", ""] {
        assert!(
            matches!(
                install_archive(&root, bad, Path::new("/nonexistent"), &Trust::ROBLOX),
                Err(InstallError::BadUpload)
            ),
            "{bad}"
        );
        assert!(installed_app(&root, bad).is_none());
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_unsigned_executable_is_refused_and_nothing_is_left_installed() {
    let root = scratch("unsigned");
    let zip = root.join("p.zip");
    zip_with(&zip, &[("RobloxPlayer.app/Contents/MacOS/RobloxPlayer", b"not a mach-o at all")]);
    let err = install_archive(&root, UPLOAD, &zip, &Trust::ROBLOX).unwrap_err();
    assert!(matches!(err, InstallError::Verify(_)), "{err}");
    assert!(installed_app(&root, UPLOAD).is_none());
    assert!(kept(&root).is_empty());
    assert!(!root.join(format!(".staging-{UPLOAD}")).exists(), "staging is cleaned up");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_bundle_without_the_executable_is_refused_by_name() {
    let root = scratch("noexe");
    let zip = root.join("p.zip");
    zip_with(&zip, &[("RobloxPlayer.app/Contents/Info.plist", b"<plist/>")]);
    assert!(matches!(install_archive(&root, UPLOAD, &zip, &Trust::ROBLOX), Err(InstallError::NoExecutable)));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_failed_install_does_not_leave_an_earlier_marker_standing() {
    let root = scratch("stale");
    let dir = root.join(UPLOAD);
    std::fs::create_dir_all(dir.join(APP_NAME).join("Contents/MacOS")).unwrap();
    std::fs::write(dir.join(APP_NAME).join(EXECUTABLE), b"x").unwrap();
    std::fs::write(dir.join(MARKER), b"old").unwrap();
    assert!(installed_app(&root, UPLOAD).is_some());
    let zip = root.join("p.zip");
    zip_with(&zip, &[("RobloxPlayer.app/Contents/MacOS/RobloxPlayer", b"bad")]);
    assert!(install_archive(&root, UPLOAD, &zip, &Trust::ROBLOX).is_err());
    assert!(installed_app(&root, UPLOAD).is_none(), "a build that failed re-verification is not still listed");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
#[ignore = "downloads about 166 MB from Roblox's CDN; set CORDIAL_MAC_LIVE_DIR to an empty directory"]
fn live_install_keeps_a_verified_build_and_reuses_it() {
    let root = PathBuf::from(std::env::var("CORDIAL_MAC_LIVE_DIR").expect("CORDIAL_MAC_LIVE_DIR"));
    let version = crate::mac::latest_player().expect("version endpoint");
    let cancel = Cancel::new();
    let mut last = 0;
    let got = install_player(&root, &version, &cancel, &mut |n, _| last = n).expect("install");
    println!(
        "installed {} at {} after {last} bytes; identifier {}",
        got.upload,
        got.app.display(),
        got.report.identifier
    );
    assert!(got.report.trusted());
    assert_eq!(kept(&root), vec![version.upload.clone()]);
    // Second call: no download, same answer.
    let mut again = 0;
    let second = install_player(&root, &version, &cancel, &mut |n, _| again = n).expect("reuse");
    assert_eq!(again, 0, "an installed build is not fetched again");
    assert_eq!(second.app, got.app);
    assert!(
        !root.join(".downloads").read_dir().map(|mut d| d.next().is_some()).unwrap_or(false),
        "the archive is not kept"
    );
}

#[test]
fn a_second_download_is_refused_while_one_runs() {
    let root = scratch("busy");
    let version = ClientVersion { version: "0.1".into(), upload: UPLOAD.into() };
    // Stopped already, so that nothing here can reach the network.
    let cancel = Cancel::new();
    cancel.stop();
    let first = crate::provider::exclusive(&root.join(".downloading"), "").unwrap();
    let refused = install_player(&root, &version, &cancel, &mut |_, _| {}).unwrap_err();
    assert!(refused.to_string().contains("already downloading"), "{refused}");
    drop(first);
    let next = install_player(&root, &version, &cancel, &mut |_, _| {}).unwrap_err();
    assert!(matches!(next, InstallError::Fetch(Unreachable::Cancelled)), "{next}");
    let _ = std::fs::remove_dir_all(root);
}

fn fake_kept(root: &Path, upload: &str) {
    let exe = root.join(upload).join(APP_NAME).join(EXECUTABLE);
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, b"x").unwrap();
    std::fs::write(root.join(upload).join(MARKER), b"").unwrap();
}

#[test]
fn playable_follows_the_pin_and_falls_back_to_the_newest_kept() {
    let root = scratch("playable");
    let (old, new) = ("version-aaaaaaaaaaaaaaaa", "version-bbbbbbbbbbbbbbbb");
    fake_kept(&root, old);
    // Distinct filed times: `kept` orders by directory mtime.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fake_kept(&root, new);
    assert_eq!(playable(&root, None).as_deref(), Some(new));
    assert_eq!(playable(&root, Some(old)).as_deref(), Some(old), "a kept pin wins over the newer build");
    assert_eq!(
        playable(&root, Some("version-cccccccccccccccc")).as_deref(),
        Some(new),
        "a pin that is gone follows Latest"
    );
    assert_eq!(playable(&scratch("empty"), Some(old)), None);
}

#[test]
fn a_build_in_use_is_not_removed_and_playing_one_does_not_make_it_the_newest() {
    let root = scratch("in-use");
    let (old, new) = ("version-aaaaaaaaaaaaaaaa", "version-bbbbbbbbbbbbbbbb");
    fake_kept(&root, old);
    std::thread::sleep(std::time::Duration::from_millis(30));
    fake_kept(&root, new);

    let app = installed_app(&root, old).unwrap();
    let first = hold_in_use(&app).unwrap();
    let second = hold_in_use(&app).expect("two clients may run one build");
    assert_eq!(kept(&root), [old, new], "holding a build does not refile it");
    release(first);
    let refused = remove(&root, old).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::WouldBlock, "{refused}");
    assert!(app.join(EXECUTABLE).is_file(), "nothing was deleted");
    remove(&root, new).expect("another build is not in use");
    release(second);
    remove(&root, old).expect("nobody runs it now");
    assert!(kept(&root).is_empty());
}

#[test]
fn a_damaged_build_is_downloaded_again_unless_a_client_runs_it() {
    let root = scratch("damaged");
    fake_kept(&root, UPLOAD);
    let version = ClientVersion { version: "0.1".into(), upload: UPLOAD.into() };
    // Stopped already, so that reaching the download is all this can do.
    let cancel = Cancel::new();
    cancel.stop();
    let app = installed_app(&root, UPLOAD).unwrap();
    let held = hold_in_use(&app).unwrap();
    let refused = install_player(&root, &version, &cancel, &mut |_, _| {}).unwrap_err();
    assert!(refused.to_string().contains("running in a client"), "{refused}");
    release(held);
    let asked = install_player(&root, &version, &cancel, &mut |_, _| {}).unwrap_err();
    assert!(matches!(asked, InstallError::Fetch(Unreachable::Cancelled)), "{asked}");
    assert!(installed_app(&root, UPLOAD).is_some(), "a download that did not happen takes nothing away");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_build_started_during_its_repair_download_stays_listed() {
    let root = scratch("repair-started");
    fake_kept(&root, UPLOAD);
    let zip = root.join("p.zip");
    zip_with(&zip, &[("RobloxPlayer.app/Contents/MacOS/RobloxPlayer", b"bad")]);
    let held = hold_in_use(&installed_app(&root, UPLOAD).unwrap()).unwrap();
    let refused = install_archive(&root, UPLOAD, &zip, &Trust::ROBLOX).unwrap_err();
    assert!(refused.to_string().contains("running in a client"), "{refused}");
    assert_eq!(kept(&root), [UPLOAD]);
    drop(held);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn robloxs_own_updater_goes_and_the_client_stays() {
    let root = scratch("updater");
    fake_kept(&root, UPLOAD);
    let app = installed_app(&root, UPLOAD).unwrap();
    std::fs::create_dir_all(app.join(UPDATER).join("Contents")).unwrap();
    remove_updater(&app).unwrap();
    assert!(!app.join(UPDATER).exists());
    assert_eq!(installed_app(&root, UPLOAD), Some(app.clone()));
    remove_updater(&app).expect("already gone is not an error");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn automatic_builds_are_pruned_but_never_the_pin_a_running_one_or_one_fetched_by_hand() {
    let root = scratch("prune");
    let file = |upload: &str, pinned| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        fake_kept(&root, upload);
        filed_automatically(&root, upload, pinned);
    };
    fake_kept(&root, "version-f0");
    file("version-e1", None);
    let running = hold_in_use(&installed_app(&root, "version-e1").unwrap()).unwrap();
    file("version-d2", None);
    file("version-c3", None);
    file("version-b4", Some("version-d2"));
    assert_eq!(kept(&root), ["version-f0", "version-e1", "version-d2", "version-c3", "version-b4"]);
    release(running);
    file("version-a5", None);
    assert_eq!(kept(&root), ["version-f0", "version-b4", "version-a5"]);
    let _ = std::fs::remove_dir_all(root);
}

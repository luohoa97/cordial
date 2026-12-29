//! Cordial (rosemary): plays Roblox's macOS client through
//! [Rosemary](https://github.com/microlift/rosemary) (ADR-066). Rosemary is
//! GPL-3.0-only, and is launched, never linked or copied (ADR-050). The launcher
//! protocol server is `cordial-runtime-core`, shared with the Android runtime,
//! and `cordial_update::rosemary` fetches and checks Rosemary (ADR-068).
//!
//! **Not done yet.** It does not download the macOS client, build a prefix or
//! verify the client's signature, so it needs an `.app` already there. Every
//! setting is declared `unsupported`, and only join and leave events are
//! published.

pub mod events;
pub mod gamemode;
pub mod history;

use cordial_host_core::profile::rosemary_processes;
use cordial_host_core::{find_program, is_program};
use cordial_protocol::msg::{ClientIdent, RuntimeIdent};
use cordial_protocol::settings::{Applies, Update};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The manifest's `id`. The launcher trusts this one, never the handshake's.
pub const RUNTIME_ID: &str = "io.github.luohoa97.cordial.rosemary";

/// Overrides where the Rosemary executable is looked for.
pub const ROSEMARY_ENV: &str = "CORDIAL_ROSEMARY";

/// What the launcher asks of this process, and the one thing it can do about
/// it: set a flag the supervising loop reads.
#[derive(Default)]
pub struct Rosemary {
    stop: AtomicBool,
}

impl Rosemary {
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

impl cordial_runtime_core::Backend for Rosemary {
    fn apply(&self, update: &Update) -> Option<String> {
        // Not in `declared`, so a well-behaved launcher never sends one; if one
        // arrives it is reported as not applied rather than quietly accepted.
        Some(format!("{} is not supported by this runtime", update.key()))
    }

    fn current(&self) -> BTreeMap<String, Value> {
        BTreeMap::new()
    }

    fn declared(&self) -> BTreeMap<String, Applies> {
        cordial_protocol::settings::KEYS.iter().map(|k| (k.to_string(), Applies::Unsupported)).collect()
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn client(&self) -> ClientIdent {
        ClientIdent {
            name: "Roblox".into(),
            version: "unknown".into(),
            build: format!("macos-{}", std::env::consts::ARCH),
        }
    }

    fn runtime(&self) -> RuntimeIdent {
        RuntimeIdent { id: RUNTIME_ID.into(), version: env!("CARGO_PKG_VERSION").into() }
    }
}

/// Where the Rosemary executable is: `CORDIAL_ROSEMARY` (the only answer when
/// set, so a typo is not papered over), then the copy Cordial manages and checked
/// (ADR-068, `managed`), then `rosemary` on `PATH`, passed in for tests.
pub fn find_rosemary(explicit: Option<&Path>, managed: Option<&Path>, path: Option<&OsString>) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return is_program(p).then(|| p.to_path_buf());
    }
    if let Some(m) = managed.filter(|m| is_program(m)) {
        return Some(m.to_path_buf());
    }
    find_program("rosemary", path.map(OsString::as_os_str))
}

/// Where Cordial keeps the Rosemary it downloaded, `<data>/cordial/rosemary`.
/// Repeated from `cordial_update::rosemary::root` to avoid linking that crate's
/// HTTP and D-Bus; a test below keeps the two together.
pub fn managed_root() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial")
        .join("rosemary")
}

/// The AppImage the `current` pointer under `root` names, if it is there. The
/// pointer is a version number and nothing else; anything with a separator in
/// it is not followed.
pub fn managed_appimage(root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(root.join("current")).ok()?;
    let v = text.trim();
    if v.is_empty()
        || v.len() > 32
        || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || v.starts_with('.')
    {
        return None;
    }
    let p = root.join(v).join("Rosemary.AppImage");
    p.is_file().then_some(p)
}

/// Whether `path` is an AppImage: an ELF whose bytes 8 to 10 are `AI` and the
/// type (1 or 2). That is how the AppImage format marks itself, so a renamed
/// one on `PATH` is still recognised.
pub fn is_appimage(path: &Path) -> bool {
    use std::io::Read as _;
    let mut head = [0u8; 11];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && &head[..4] == b"\x7fELF"
        && &head[8..10] == b"AI"
        && matches!(head[10], 1 | 2)
}

/// Whether an AppImage can mount itself here (`/dev/fuse` and `libfuse.so.2`; a
/// Flatpak sandbox cannot mount). Any doubt answers no: a wrong no is only a
/// slower start, a wrong yes an obscure FUSE error. `exists` is for tests.
pub fn fuse_usable(exists: &dyn Fn(&Path) -> bool) -> bool {
    const LIBS: [&str; 8] = [
        "/usr/lib",
        "/usr/lib64",
        "/lib",
        "/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/lib/x86_64-linux-gnu",
        "/lib/aarch64-linux-gnu",
    ];
    exists(Path::new("/dev/fuse"))
        && !exists(Path::new("/.flatpak-info"))
        && LIBS.iter().any(|d| exists(&Path::new(d).join("libfuse.so.2")))
}

/// Extra environment for an AppImage Rosemary without FUSE:
/// `APPIMAGE_EXTRACT_AND_RUN`, which unpacks into `$TMPDIR` on each start. A
/// value the user set wins.
pub fn appimage_environment(rosemary: &Path, exists: &dyn Fn(&Path) -> bool) -> Vec<(&'static str, OsString)> {
    if !is_appimage(rosemary) || std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_some() || fuse_usable(exists) {
        return Vec::new();
    }
    vec![("APPIMAGE_EXTRACT_AND_RUN", "1".into())]
}

/// The directory an AppImage is unpacked into, beside the AppImage.
pub const UNPACKED: &str = "squashfs-root";

/// What to execute for `rosemary`. An AppImage that cannot mount is unpacked once
/// and its `AppRun` run directly. Anything else, or a failed unpack, returns
/// `rosemary`, with [`appimage_environment`] as the fallback.
pub fn launch_target(rosemary: &Path, exists: &dyn Fn(&Path) -> bool) -> PathBuf {
    if !is_appimage(rosemary) || fuse_usable(exists) {
        return rosemary.to_path_buf();
    }
    unpack_once(rosemary).unwrap_or_else(|_| rosemary.to_path_buf())
}

/// Unpack `appimage` beside itself and return the `AppRun` inside. A previous
/// unpacking is reused only if its `AppRun` has the AppImage's own date, which is
/// put there below: a newer date alone would also fit an older image put in place
/// of the one that was unpacked.
fn unpack_once(appimage: &Path) -> std::io::Result<PathBuf> {
    let appimage = appimage.canonicalize()?;
    let parent = appimage.parent().ok_or(std::io::ErrorKind::NotFound)?;
    let target = parent.join(UNPACKED);
    let app_run = target.join("AppRun");
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified());
    // Two profiles can start at once, and the second would replace the tree the first
    // is already running from. Best effort: not every filesystem has locks.
    let one_at_a_time = std::fs::File::open(&appimage)?;
    let _ = one_at_a_time.lock();
    let image = modified(&appimage)?;
    if modified(&app_run).is_ok_and(|unpacked| unpacked == image) {
        return Ok(app_run);
    }
    // The AppImage only ever unpacks into `./squashfs-root`, hence the scratch
    // directory as its working directory.
    let scratch = parent.join(format!(".unpack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir(&scratch)?;
    let result = (|| {
        let status = std::process::Command::new(&appimage)
            .arg("--appimage-extract")
            .current_dir(&scratch)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if !status.success() || !scratch.join(UNPACKED).join("AppRun").is_file() {
            return Err(std::io::Error::other("the AppImage did not unpack"));
        }
        std::fs::File::open(scratch.join(UNPACKED).join("AppRun"))?.set_modified(image)?;
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(scratch.join(UNPACKED), &target)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result.map(|()| app_run)
}

/// The arguments for one run: `rosemary run <bundle> [<link>]`, the link passed
/// as Roblox's installer passes it to the Player. **INFERRED** that Rosemary
/// forwards it and the Player acts on it.
pub fn run_arguments(app: &Path, join_url: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["run".into(), app.into()];
    args.extend(join_url.map(OsString::from));
    args
}

/// Whether `url` may be handed to the client. A second wall after the shell's
/// check, because it lands in an argv where a leading `-` would be an option:
/// only Roblox's two schemes, and no whitespace or control characters.
pub fn acceptable_join_url(url: &str) -> bool {
    (url.starts_with("roblox-player:") || url.starts_with("roblox://"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The environment Rosemary is given: the prefix, and
/// `ROSEMARY_PREFIX_SETUP=download`, or a prefix without a Darwin base opens a
/// dialog on first Play. The user's own value wins (`fail` is offline). Cordial
/// neither shows progress nor checks the hash yet.
pub fn run_environment(prefix: &Path) -> Vec<(&'static str, OsString)> {
    let mut env = vec![("ROSEMARY_PREFIX", OsString::from(prefix))];
    if std::env::var_os("ROSEMARY_PREFIX_SETUP").is_none() {
        env.push(("ROSEMARY_PREFIX_SETUP", "download".into()));
    }
    // The fork draws Roblox's window inside a libadwaita window only when
    // asked; without this the client keeps macOS-style decorations. A value
    // already set (ROSEMARY_HOST=none turns it off) is the user's.
    if std::env::var_os("ROSEMARY_HOST").is_none() {
        env.push(("ROSEMARY_HOST", "cordial-adw".into()));
    }
    if std::env::var_os("CORDIAL_WINDOW_TITLE").is_none() {
        env.push(("CORDIAL_WINDOW_TITLE", format!("Cordial {} (rosemary)", env!("CARGO_PKG_VERSION")).into()));
    }
    env
}

/// Where Flatpak lists the library directories of the sandbox's extensions,
/// the GL drivers among them. The directory only exists inside a sandbox.
pub const FLATPAK_LD_CONF: &str = "/run/flatpak/ld.so.conf.d";

/// `LD_LIBRARY_PATH` for Rosemary in a Flatpak: the user's, then every directory
/// the `*.conf` files under `conf` name. Rosemary's AppImage runs on its own
/// glibc, whose loader misses Flatpak's included `runtime-*.conf`, so the GL
/// extension was not found and it aborted (#304). Read from the files, since the
/// extension and directory vary by driver and architecture.
pub fn flatpak_library_path(conf: &Path, user: Option<&OsStr>) -> Option<OsString> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(conf)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension() == Some("conf".as_ref()))
        .collect();
    // Flatpak numbers them in the order its own `ld.so.cache` searches them.
    files.sort();
    let mut dirs: Vec<PathBuf> =
        user.map(|u| std::env::split_paths(u).filter(|d| !d.as_os_str().is_empty()).collect()).unwrap_or_default();
    let theirs = dirs.len();
    for text in files.iter().filter_map(|f| std::fs::read_to_string(f).ok()) {
        for dir in text.lines().map(str::trim).filter(|l| l.starts_with('/')).map(PathBuf::from) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    if dirs.len() == theirs {
        return None;
    }
    std::env::join_paths(dirs).ok()
}

/// Forgets an update Roblox's own updater downloaded into `prefix`. The client
/// would hand over to it and exit, and [`sweep`] then ends it half way, so every
/// later start did the same. Letting it finish is no better: it puts a client
/// nobody verified beside the kept build. Cordial downloads the new one itself.
/// Run with no client on `prefix`.
///
/// The status file goes first, being what the client acts on; the rest is about
/// 600 MB nothing reads again.
pub fn forget_staged_update(prefix: &Path) {
    let Ok(users) = std::fs::read_dir(prefix.join("root/Users")) else { return };
    for dir in users.flatten().map(|user| user.path().join("Library/Roblox")) {
        let status = dir.join("RobloxPlayerInstaller/InstallerInfo.log");
        let (bundle, zip) = (dir.join("UnzippedBundle"), dir.join("RobloxPlayer.zip"));
        for (path, gone) in [
            (&status, std::fs::remove_file(&status)),
            (&bundle, std::fs::remove_dir_all(&bundle)),
            (&zip, std::fs::remove_file(&zip)),
        ] {
            match gone {
                Ok(()) => tracing::info!(target: "launch", "removed Roblox's own update, {}", path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!(target: "launch", "could not remove {}: {e}", path.display()),
            }
        }
    }
}

/// End everything left on `prefix`: ask, wait a moment, then insist. Run when
/// the client has exited, because closing its window used to leave the server
/// running and holding the profile lock.
pub fn sweep(prefix: &Path) {
    let signal = |sig: &str, pids: &[u32]| {
        for pid in pids {
            let _ = std::process::Command::new("kill").arg(sig).arg(pid.to_string()).status();
        }
    };
    let found = rosemary_processes(prefix);
    if found.is_empty() {
        return;
    }
    signal("-TERM", &found);
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if rosemary_processes(prefix).is_empty() {
            return;
        }
    }
    signal("-KILL", &rosemary_processes(prefix));
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordial_protocol::conformance::{run_against_runtime, Link, RuntimeOpts};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn every_setting_is_declared_unsupported_and_none_applies() {
        let r = Rosemary::default();
        use cordial_runtime_core::Backend;
        assert!(r.declared().values().all(|a| *a == Applies::Unsupported));
        assert_eq!(r.declared().len(), cordial_protocol::settings::KEYS.len());
        assert!(r.current().is_empty());
    }

    #[test]
    fn the_command_line_is_run_bundle_and_the_environment_names_the_prefix() {
        let args = run_arguments(Path::new("/x/RobloxPlayer.app"), None);
        assert_eq!(args, vec![OsString::from("run"), OsString::from("/x/RobloxPlayer.app")]);
        let env = run_environment(Path::new("/p"));
        assert_eq!(env[0], ("ROSEMARY_PREFIX", OsString::from("/p")));
        // Never the dialog: either the user chose a setup mode or it is `download`.
        assert!(
            std::env::var_os("ROSEMARY_PREFIX_SETUP").is_some()
                || env.contains(&("ROSEMARY_PREFIX_SETUP", "download".into()))
        );
    }

    #[test]
    fn a_staged_update_is_forgotten_and_nothing_else_is() {
        let prefix = std::env::temp_dir().join(format!("cordial-rose-staged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        forget_staged_update(&prefix);
        let roblox = prefix.join("root/Users/someone/Library/Roblox");
        for file in [
            "RobloxPlayerInstaller/InstallerInfo.log",
            "UnzippedBundle/RobloxPlayer.app/x",
            "RobloxPlayer.zip",
            "LocalStorage/appStorage.json",
        ] {
            std::fs::create_dir_all(roblox.join(file).parent().unwrap()).unwrap();
            std::fs::write(roblox.join(file), b"x").unwrap();
        }
        forget_staged_update(&prefix);
        assert!(!roblox.join("RobloxPlayerInstaller/InstallerInfo.log").exists());
        assert!(!roblox.join("UnzippedBundle").exists());
        assert!(!roblox.join("RobloxPlayer.zip").exists());
        assert!(roblox.join("LocalStorage/appStorage.json").exists(), "the player's own data stays");
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn a_join_link_follows_the_bundle_and_only_a_roblox_link_is_accepted() {
        let url = "roblox-player:1+launchmode:play+placeId:1818";
        let args = run_arguments(Path::new("/x/RobloxPlayer.app"), Some(url));
        assert_eq!(args.len(), 3);
        assert_eq!(args[2], OsString::from(url));
        assert!(acceptable_join_url(url));
        assert!(acceptable_join_url("roblox://experiences/start?placeId=1"));
        for bad in ["--flag", "https://example.com", "roblox-player:1 --x", "roblox-player:1\n", ""] {
            assert!(!acceptable_join_url(bad), "{bad:?}");
        }
    }

    fn runnable(file: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn rosemary_is_found_on_path_or_by_override_and_not_otherwise() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rosemary");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(find_rosemary(Some(&exe), Some(&exe), Some(&dir.clone().into_os_string())), None, "cannot be run");
        assert_eq!(find_rosemary(None, Some(&exe), Some(&dir.clone().into_os_string())), None, "cannot be run");
        runnable(&exe);
        assert_eq!(find_rosemary(None, None, Some(&dir.clone().into_os_string())), Some(exe.clone()));
        assert_eq!(find_rosemary(Some(&exe), None, None), Some(exe.clone()));
        assert_eq!(find_rosemary(Some(&dir.join("missing")), None, Some(&dir.clone().into_os_string())), None);
        assert_eq!(find_rosemary(None, None, None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_order_is_explicit_then_the_managed_copy_then_path() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (bin, other) = (dir.join("bin"), dir.join("other"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let (on_path, managed, explicit) = (bin.join("rosemary"), other.join("managed"), other.join("explicit"));
        for f in [&on_path, &managed, &explicit] {
            std::fs::write(f, b"").unwrap();
            runnable(f);
        }
        let path = bin.clone().into_os_string();
        assert_eq!(find_rosemary(None, Some(&managed), Some(&path)), Some(managed.clone()), "managed beats PATH");
        assert_eq!(
            find_rosemary(Some(&explicit), Some(&managed), Some(&path)),
            Some(explicit.clone()),
            "explicit beats managed"
        );
        assert_eq!(
            find_rosemary(None, Some(&other.join("gone")), Some(&path)),
            Some(on_path.clone()),
            "a dangling managed path falls through"
        );
        assert_eq!(
            find_rosemary(Some(&other.join("gone")), Some(&managed), Some(&path)),
            None,
            "a wrong explicit path is not replaced"
        );
        assert_eq!(find_rosemary(None, None, Some(&path)), Some(on_path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_managed_pointer_is_a_version_and_never_a_path() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-ptr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("0.1.0")).unwrap();
        std::fs::write(dir.join("0.1.0").join("Rosemary.AppImage"), b"").unwrap();
        std::fs::write(dir.join("evil"), b"").unwrap();
        for (pointer, found) in [
            ("0.1.0\n", true),
            ("../evil", false),
            ("/etc/passwd", false),
            (".hidden", false),
            ("0.2.0", false),
            ("", false),
        ] {
            std::fs::write(dir.join("current"), pointer).unwrap();
            assert_eq!(managed_appimage(&dir).is_some(), found, "{pointer:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_appimage_without_fuse_runs_from_its_unpacked_tree() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(UNPACKED)).unwrap();
        let ai = dir.join("Rosemary.AppImage");
        // Valid AppImage magic, but not executable, so unpacking it must fail.
        std::fs::write(&ai, b"\x7fELF\x02\x01\x01\0AI\x02\0").unwrap();
        let no_fuse: &dyn Fn(&Path) -> bool = &|_| false;
        // No unpacked tree yet and the image cannot unpack: the AppImage itself.
        assert_eq!(launch_target(&ai, no_fuse), ai);
        // A tree newer than the image may be from the image before it.
        let app_run = dir.canonicalize().unwrap().join(UNPACKED).join("AppRun");
        std::fs::write(&app_run, b"").unwrap();
        let date = std::fs::metadata(&ai).unwrap().modified().unwrap();
        let dated = |date| std::fs::File::open(&app_run).unwrap().set_modified(date).unwrap();
        dated(date + std::time::Duration::from_secs(60));
        assert_eq!(launch_target(&ai, no_fuse), ai);
        // One with the image's own date is used without running anything.
        dated(date);
        assert_eq!(launch_target(&ai, no_fuse), app_run);
        // With working FUSE the AppImage mounts itself and is left alone.
        let with_fuse: &dyn Fn(&Path) -> bool =
            &|p| p.ends_with("fuse") || p.ends_with("libfuse.so.2") && p.starts_with("/usr/lib");
        if !Path::new("/.flatpak-info").exists() {
            assert_eq!(launch_target(&ai, with_fuse), ai);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_starts_at_once_unpack_once() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cordial-rose-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ai = dir.join("Rosemary.AppImage");
        let script =
            "#!/bin/sh\necho >> \"${0%/*}/unpacked\"\nsleep 0.2\nmkdir squashfs-root\n: > squashfs-root/AppRun\n";
        std::fs::write(&ai, script).unwrap();
        std::fs::set_permissions(&ai, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::thread::scope(|s| {
            let starts = [(); 2].map(|()| s.spawn(|| unpack_once(&ai).unwrap()));
            for start in starts {
                assert!(start.join().unwrap().is_file());
            }
        });
        assert_eq!(std::fs::read_to_string(dir.join("unpacked")).unwrap(), "\n", "unpacked more than once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_flatpak_adds_its_extension_directories_after_the_users_own() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-ld-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Outside a sandbox there is no such directory, and nothing is set.
        assert_eq!(flatpak_library_path(&dir, Some(OsStr::new("/mine"))), None);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(flatpak_library_path(&dir, None), None);
        std::fs::write(dir.join("runtime-002-GL.nvidia.conf"), "/usr/lib/GL/nvidia/lib\n").unwrap();
        std::fs::write(dir.join("runtime-001-GL.default.conf"), "/usr/lib/GL/default/lib\n\n").unwrap();
        std::fs::write(dir.join("runtime-003-again.conf"), "/usr/lib/GL/default/lib\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "/ignored\n").unwrap();
        assert_eq!(
            flatpak_library_path(&dir, Some(OsStr::new("/mine:"))),
            Some("/mine:/usr/lib/GL/default/lib:/usr/lib/GL/nvidia/lib".into())
        );
        assert_eq!(flatpak_library_path(&dir, None), Some("/usr/lib/GL/default/lib:/usr/lib/GL/nvidia/lib".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_managed_layout_is_the_one_cordial_update_writes() {
        use cordial_update::rosemary as fetch;
        assert_eq!(managed_root(), fetch::root());
        let root = std::env::temp_dir().join(format!("cordial-rose-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("0.3.0")).unwrap();
        std::fs::write(root.join("0.3.0").join(fetch::APPIMAGE), b"").unwrap();
        // The writer is covered in cordial-update; here the two readers must agree.
        std::fs::write(root.join("current"), "0.3.0\n").unwrap();
        assert_eq!(managed_appimage(&root), fetch::current_appimage(&root));
        assert!(managed_appimage(&root).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_appimage_without_fuse_runs_extracted_and_one_with_fuse_does_not() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-ai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut image = vec![0u8; 64];
        image[..4].copy_from_slice(b"\x7fELF");
        image[8..11].copy_from_slice(b"AI\x02");
        let ai = dir.join("renamed");
        std::fs::write(&ai, &image).unwrap();
        let plain = dir.join("plain");
        std::fs::write(&plain, b"#!/bin/sh\n").unwrap();
        assert!(is_appimage(&ai) && !is_appimage(&plain) && !is_appimage(&dir.join("absent")));

        let with_fuse = |p: &Path| p == Path::new("/dev/fuse") || p == Path::new("/usr/lib64/libfuse.so.2");
        let no_device = |p: &Path| p == Path::new("/usr/lib64/libfuse.so.2");
        let no_lib = |p: &Path| p == Path::new("/dev/fuse");
        let sandboxed = |p: &Path| with_fuse(p) || p == Path::new("/.flatpak-info");
        if std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_none() {
            assert!(appimage_environment(&ai, &with_fuse).is_empty());
            for missing in [&no_device as &dyn Fn(&Path) -> bool, &no_lib, &sandboxed] {
                assert_eq!(appimage_environment(&ai, missing), vec![("APPIMAGE_EXTRACT_AND_RUN", OsString::from("1"))]);
            }
            // Not an AppImage: nothing added whatever the host has.
            assert!(appimage_environment(&plain, &no_device).is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_shipped_manifest_parses_and_names_this_runtime() {
        let m = cordial_protocol::manifest::Manifest::parse(include_str!(
            "../../../packaging/runtimes/rosemary/runtime.json"
        ))
        .expect("the manifest parses");
        assert_eq!(m.id, RUNTIME_ID);
        assert!(m.speaks());
        assert_eq!(m.version, env!("CARGO_PKG_VERSION"), "bump the manifest with the workspace version");
    }

    #[test]
    fn it_passes_the_conformance_harness_and_stop_reaches_the_flag() {
        let root = std::env::temp_dir().join(format!("cordial-rose-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("runtime").join(cordial_protocol::socket::session_id());
        let backend = Arc::new(Rosemary::default());
        let _server = cordial_runtime_core::serve_in(&dir, backend.clone()).unwrap();
        let mut connect = || -> std::io::Result<Link> {
            Link::unix(cordial_protocol::socket::connect(&dir)?, Duration::from_secs(5))
        };
        let opts = RuntimeOpts { manifest_id: Some(RUNTIME_ID.into()), test_stop: true, ..RuntimeOpts::default() };
        let report = run_against_runtime(&mut connect, &opts);
        assert!(report.ok(), "{report}");
        assert!(backend.stop_requested());
        let _ = std::fs::remove_dir_all(&root);
    }
}

//! Cordial (rosemary): the runtime that plays Roblox's macOS client through
//! [Rosemary](https://github.com/microlift/rosemary) (ADR-066).
//!
//! Rosemary is somebody else's program, GPL-3.0-only, and it is launched here,
//! never linked or copied: this crate builds a command line and supervises the
//! process, which is the arrangement ADR-050 allowed for "another runtime the
//! user already has". Everything that talks to the launcher is
//! `cordial-runtime-core`, the same server the Android runtime uses.
//!
//! Rosemary itself is fetched and checked by `cordial_update::rosemary`
//! (ADR-068); this crate only finds it, preferring that copy to one on `PATH`.
//!
//! **What it does not do yet, and says so.** It does not download Roblox's
//! macOS client, build a Rosemary prefix, or verify the client's code
//! signature, so it is given an `.app` that is already there and refuses to
//! start without one. Every setting is declared `unsupported`. Join and leave
//! events come from the client's output (`events`), and no other event is
//! published. A runtime that claimed
//! otherwise would be the stub that lies (AGENTS.md).

pub mod events;
pub mod gamemode;
pub mod history;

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

/// Where the Rosemary executable is, in this order: `CORDIAL_ROSEMARY` (and
/// when that is set it is the only answer, so a typo is not papered over by a
/// different Rosemary), then the copy Cordial manages (`managed`, see
/// [`managed_appimage`]), then `rosemary` on `PATH`. `path` is the value of
/// `PATH`, passed in so the lookup can be tested.
///
/// The managed copy outranks `PATH` because it is the one Cordial downloaded and
/// checked (ADR-068); a Rosemary somebody installed themselves is still found
/// when there is no managed one, which is what this lookup did before.
pub fn find_rosemary(explicit: Option<&Path>, managed: Option<&Path>, path: Option<&OsString>) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return p.is_file().then(|| p.to_path_buf());
    }
    if let Some(m) = managed.filter(|m| m.is_file()) {
        return Some(m.to_path_buf());
    }
    std::env::split_paths(path?).map(|d| d.join("rosemary")).find(|c| c.is_file())
}

/// Where Cordial keeps the Rosemary it downloaded: `<data>/cordial/rosemary`.
///
/// The same path `cordial_update::rosemary::root` computes. It is written out
/// here as well because this binary links neither an HTTP client nor D-Bus, and
/// pulling `cordial-update` in for a path would add both; a test below installs
/// through the real code and finds the result through this, so the two cannot
/// drift apart unnoticed.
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

/// Whether an AppImage can mount itself here. It needs the `/dev/fuse` device
/// and `libfuse.so.2`, and a Flatpak sandbox has neither a usable `fusermount`
/// nor the permission to mount. Conservative on purpose: any doubt answers no,
/// because the alternative to a wrong "no" is a slower start and the
/// alternative to a wrong "yes" is an AppImage that exits with a FUSE error
/// that mentions nothing about Cordial. `exists` is passed in to test it.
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

/// Extra environment for a Rosemary that is an AppImage: without FUSE it is
/// told to unpack itself to a temporary directory and run from there
/// (`APPIMAGE_EXTRACT_AND_RUN`), which costs a few seconds and the unpacked
/// size in `$TMPDIR` on each start. A value the user already set wins.
pub fn appimage_environment(rosemary: &Path, exists: &dyn Fn(&Path) -> bool) -> Vec<(&'static str, OsString)> {
    if !is_appimage(rosemary) || std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_some() || fuse_usable(exists) {
        return Vec::new();
    }
    vec![("APPIMAGE_EXTRACT_AND_RUN", "1".into())]
}

/// The directory an AppImage is unpacked into, beside the AppImage.
pub const UNPACKED: &str = "squashfs-root";

/// What to execute for `rosemary`. An AppImage that cannot mount itself (no
/// FUSE: a Flatpak sandbox, a container) is unpacked once and its `AppRun`
/// executed directly, so the runtime's mount path, which is what failed with
/// "Cannot mount AppImage", is never reached and nothing is unpacked again on
/// later starts. Anything else, or any failure to unpack, returns `rosemary`
/// unchanged and [`appimage_environment`] remains the fallback.
pub fn launch_target(rosemary: &Path, exists: &dyn Fn(&Path) -> bool) -> PathBuf {
    if !is_appimage(rosemary) || fuse_usable(exists) {
        return rosemary.to_path_buf();
    }
    unpack_once(rosemary).unwrap_or_else(|_| rosemary.to_path_buf())
}

/// Unpack `appimage` beside itself and return the `AppRun` inside. A previous
/// unpacking is reused only if it is newer than the AppImage, so a replaced
/// file is never run from stale contents.
fn unpack_once(appimage: &Path) -> std::io::Result<PathBuf> {
    let appimage = appimage.canonicalize()?;
    let parent = appimage.parent().ok_or(std::io::ErrorKind::NotFound)?;
    let target = parent.join(UNPACKED);
    let app_run = target.join("AppRun");
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified());
    if matches!((modified(&app_run), modified(&appimage)), (Ok(unpacked), Ok(image)) if unpacked >= image) {
        return Ok(app_run);
    }
    // The AppImage only ever unpacks into `./squashfs-root`, hence the scratch
    // directory as its working directory. Moving it into place is the atomic
    // step, so a start that races this one never sees half a tree.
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
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(scratch.join(UNPACKED), &target)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result.map(|()| app_run)
}

/// The arguments for one run: `rosemary run <bundle> [<link>]`.
///
/// The link is appended after the bundle the way Roblox's own installer hands
/// it to the Player, as its first argument. **INFERRED**: Rosemary's source was
/// not readable from the machine this was written on, so that it forwards
/// arguments past the bundle to the client is not confirmed, and neither is that
/// the Player acts on one. `None` unless the launcher had a link to deliver.
pub fn run_arguments(app: &Path, join_url: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["run".into(), app.into()];
    args.extend(join_url.map(OsString::from));
    args
}

/// Whether `url` is something this runtime will hand to the client. The shell
/// has already validated the link; this is the second wall, because the string
/// lands in an argv and a value starting with `-` would be read as an option by
/// whatever parses it. Only the two schemes Roblox registers are accepted, and
/// no whitespace or control characters.
pub fn acceptable_join_url(url: &str) -> bool {
    (url.starts_with("roblox-player:") || url.starts_with("roblox://"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The environment Rosemary is given: the prefix, and the instruction to fetch
/// a missing Darwin base itself.
///
/// Left at its default, a prefix without a base opens Rosemary's own "Download
/// the Darwin base system?" dialog on first Play, which looks like a fault in a
/// launcher that already asked to play. `download` makes it fetch silently, once;
/// the base is cached and shared. A user's own `ROSEMARY_PREFIX_SETUP` still wins
/// (`fail` is the offline setting). Cordial showing its own progress and checking
/// the hash is not built yet. Stud sets a dozen more variables for its own window
/// and settings; none is assumed.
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

/// `LD_LIBRARY_PATH` for Rosemary in a Flatpak: what the user had, then every
/// directory the `*.conf` files under `conf` name. `None` when there are none.
///
/// Rosemary's AppImage runs on its own glibc where the runtime's is older, and
/// that loader reads no `ld.so.cache`. Its launcher reads `/etc/ld.so.conf`
/// instead, but not Flatpak's `include .../runtime-*.conf`, so the GL
/// extension was never searched: no Vulkan device, no EGL display, SIGABRT
/// (#304). Read from the files rather than naming `GL/default`, because an
/// NVIDIA driver is a different extension and aarch64 a different directory.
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

/// Processes of this user whose environment names `prefix` as their Rosemary
/// prefix: the client, and the `rosemary server` it starts, which is not a
/// child and outlives it. Found by the variable Cordial itself set, so another
/// Rosemary on another prefix is left alone. This crate has no unsafe code
/// (ADR-036), so a subreaper is not an option; `/proc` is.
///
/// The variable alone is not enough: a link opened from the game starts
/// `xdg-open` with it, and a browser started that way would be killed with the
/// game. So the process must also be running Rosemary.
pub fn stragglers(prefix: &Path) -> Vec<u32> {
    let want = format!("ROSEMARY_PREFIX={}", prefix.display());
    let me = std::process::id();
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .filter(|pid| *pid != me)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .map(|raw| raw.split(|b| *b == 0).any(|entry| entry == want.as_bytes()))
                .unwrap_or(false)
        })
        .filter(|pid| runs_rosemary(*pid))
        .collect()
}

/// Whether `pid` has a program called `rosemary` mapped. Not `/proc/<pid>/exe`,
/// which is the dynamic loader when the AppImage uses its own glibc. The second
/// name is what the Nix package's wrapper runs.
fn runs_rosemary(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/maps")).is_ok_and(|maps| {
        String::from_utf8_lossy(&maps).lines().any(|line| {
            let line = line.trim_end_matches(" (deleted)");
            line.ends_with("/rosemary") || line.ends_with("/.rosemary-wrapped")
        })
    })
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
    let found = stragglers(prefix);
    if found.is_empty() {
        return;
    }
    signal("-TERM", &found);
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if stragglers(prefix).is_empty() {
            return;
        }
    }
    signal("-KILL", &stragglers(prefix));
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

    #[test]
    fn rosemary_is_found_on_path_or_by_override_and_not_otherwise() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rosemary");
        std::fs::write(&exe, b"").unwrap();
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
        // A tree at least as new as the image is used without running anything.
        std::fs::write(dir.join(UNPACKED).join("AppRun"), b"").unwrap();
        assert_eq!(launch_target(&ai, no_fuse), dir.canonicalize().unwrap().join(UNPACKED).join("AppRun"));
        // With working FUSE the AppImage mounts itself and is left alone.
        let with_fuse: &dyn Fn(&Path) -> bool =
            &|p| p.ends_with("fuse") || p.ends_with("libfuse.so.2") && p.starts_with("/usr/lib");
        if !Path::new("/.flatpak-info").exists() {
            assert_eq!(launch_target(&ai, with_fuse), ai);
        }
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

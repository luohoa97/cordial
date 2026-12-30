//! Cordial (rosemary): plays Roblox's macOS client through
//! [Rosemary](https://github.com/microlift/rosemary) (ADR-066). Rosemary is
//! GPL-3.0-only, and is launched, never linked or copied (ADR-050). The launcher
//! protocol server is `cordial-protocol-runtime`, shared with the Android runtime,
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

impl cordial_protocol_runtime::Backend for Rosemary {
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
mod tests;

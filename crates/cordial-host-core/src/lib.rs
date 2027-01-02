//! What the launcher and the runtime both need from the host, with no GTK (ADR-055).
//! `cordial-shell` re-exports each under its old path.
//!
//! [`profile`] holds ADR-012's claim on a profile, [`network`] is the `vpn-required`
//! gate, so both entry points refuse a profile the same way, and [`nvidia`] is what
//! Cordial does only on an NVIDIA GPU.

// ADR-036. Syscalls and extern calls with no safe wrapper, not an Android ABI
// edge: `profile.rs` takes the ADR-012 lock with `flock` and `fcntl`,
// `profile/holder.rs` signals its holder with `kill`,
// `network.rs` kills a VPN check that hangs, `vulkan_probe.rs` asks the Vulkan
// loader through `dlopen`, `startup_watch.rs` signals a stuck main thread for
// its backtrace, and `branding.rs` calls `localtime_r`
// and `i18n.rs` the C library's gettext.
#![allow(unsafe_code)]

pub mod branding;
mod build_remote;
pub mod cause;
// Which display backend a gamescope session gets; the launcher, `--doctor` and
// the loader all ask it, so it is here and not in any one of them.
pub mod gamescope;
pub mod gpu;
pub mod i18n;
pub mod network;
pub mod nvidia;
pub mod play_history;
pub mod profile;
pub mod secrets;
pub mod stacking_gate;
pub mod startup_watch;
pub mod title_bar;
pub mod version;
pub mod vulkan_probe;
pub mod web_sandbox;

/// The status the client's teardown watchdog exits with. 124 is `timeout(1)`'s
/// own "the command timed out", which is what this is, and no other exit path
/// in `cordial-run` uses it.
pub const TEARDOWN_TIMEOUT_EXIT: i32 = 124;
/// What the watchdog's last line says. The launcher wants this and the status
/// before it calls the exit harmless, since `timeout` itself also exits 124.
pub const TEARDOWN_TIMEOUT_MARKER: &str = "shutdown sequence has not returned";

/// What `cordial-run` says when it stops because Roblox's files did not fit on the disk.
/// The crash page looks for it.
pub const UNPACK_DISK_FULL_MARKER: &str = "could not unpack Roblox's files, the disk is full";

/// What `cordial-run` says when it stops because there is no settings document to
/// give the engine. The crash page looks for it.
pub const SETTINGS_UNAVAILABLE_MARKER: &str = "Roblox's settings could not be downloaded";

/// Whether `path` is a file that `execvp` would start.
pub fn is_program(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first program called `name` in `path`, which is what `PATH` holds.
pub fn find_program(name: &str, path: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    std::env::split_paths(path?).map(|dir| dir.join(name)).find(|file| is_program(file))
}

/// The most recently modified `*.log` in `dir` written at or after `since`, which
/// keeps the frozen log of a client just stopped from being read as the new one's.
pub fn newest_log_since(dir: &std::path::Path, since: std::time::SystemTime) -> Option<std::path::PathBuf> {
    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "log") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        if modified < since {
            continue;
        }
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Whether this build was made with `cordial-runtime/vr`.
pub const VR_COMPILED_IN: bool = cfg!(feature = "vr");

/// An empty directory under the temp dir for one test. The same test gets the
/// same one on every run, so that nothing piles up in a `/tmp` that is RAM, and
/// another checkout gets its own, so that two testing at once cannot empty each
/// other's.
#[cfg(test)]
pub(crate) fn scratch(tag: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut checkout = std::collections::hash_map::DefaultHasher::new();
    env!("CARGO_MANIFEST_DIR").hash(&mut checkout);
    let test = std::thread::current().name().unwrap_or("main").replace("::", ".");
    let dir =
        std::env::temp_dir().join(format!("cordial-host-core-tests-{:x}", checkout.finish())).join(test).join(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Held by a test while it starts a process, and by the profile tests for their
/// whole run. A process being started holds a copy of every descriptor until it
/// execs, so a claim one thread has just dropped can still be held by another
/// thread's child, and the profile reads as busy.
#[cfg(test)]
pub(crate) fn spawning() -> std::sync::MutexGuard<'static, ()> {
    static SPAWNING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SPAWNING.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_relaunch_does_not_read_the_log_of_the_client_it_stopped() {
        let dir = scratch("newest-log");
        let old = dir.join("old_last.log");
        std::fs::write(&old, "old").unwrap();
        std::fs::write(dir.join("notes.txt"), "not a log").unwrap();

        // Everything in the directory predates the launch.
        let after = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(newest_log_since(&dir, after), None);
        // And before the launch the old one is found, which is why `since` exists.
        assert_eq!(newest_log_since(&dir, SystemTime::UNIX_EPOCH), Some(old));
    }
}

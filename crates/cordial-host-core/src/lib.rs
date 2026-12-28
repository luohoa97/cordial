//! What the launcher and the runtime both need from the host, with no GTK
//! (ADR-055). `cordial-shell` re-exports each under its old path.
//!
//! [`profile`] holds ADR-012's claim on a profile, taken by the launcher and by
//! `cordial-run` when started by hand.
//!
//! [`network`] is the `vpn-required` gate, here so both entry points refuse the
//! same profile the same way.
//!
//! [`nvidia`] is what Cordial does only when the GPU is NVIDIA's; the runtime
//! and the launcher's diagnostics share its gate and driver decode.

// ADR-036. Syscalls and extern calls with no safe wrapper, not an Android ABI
// edge: `profile.rs` takes the ADR-012 lock with `flock`, `fcntl` and `kill`,
// `network.rs` kills a VPN check that hangs, `vulkan_probe.rs` asks the Vulkan
// loader through `dlopen`, `startup_watch.rs` signals a stuck main thread for
// its backtrace, and `branding.rs` calls `localtime_r`.
#![allow(unsafe_code)]

pub mod branding;
mod build_remote;
// Which display backend a gamescope session gets; the launcher, `--doctor` and
// the loader all ask it, so it is here and not in any one of them.
pub mod gamescope;
pub mod gpu;
pub mod network;
pub mod nvidia;
pub mod play_history;
pub mod profile;
pub mod secrets;
pub mod server_place;
pub mod stacking_gate;
pub mod startup_watch;
pub mod title_bar;
pub mod version;
pub mod vulkan_probe;

/// The status the client's teardown watchdog exits with. 124 is `timeout(1)`'s
/// own "the command timed out", which is what this is, and no other exit path
/// in `cordial-run` uses it.
pub const TEARDOWN_TIMEOUT_EXIT: i32 = 124;
/// What the watchdog's last line says. The launcher wants this and the status
/// before it calls the exit harmless, since `timeout` itself also exits 124.
pub const TEARDOWN_TIMEOUT_MARKER: &str = "shutdown sequence has not returned";

/// Whether `path` is a file that `execvp` would start.
pub fn is_program(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first program called `name` in `path`, which is what `PATH` holds.
pub fn find_program(name: &str, path: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    std::env::split_paths(path?).map(|dir| dir.join(name)).find(|file| is_program(file))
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

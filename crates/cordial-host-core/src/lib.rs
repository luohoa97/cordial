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

// ADR-036. Not the Android ABI edge of `cordial-runtime` and
// `cordial-linker-sys`, but syscalls and extern calls with no safe wrapper:
// `profile.rs` takes the ADR-012 lock with `flock`, `fcntl` and `kill`,
// `vulkan_probe.rs` asks the Vulkan loader through `dlopen`, `startup_watch.rs`
// signals a stuck main thread for its backtrace, and `branding.rs` calls
// `localtime_r`.
#![allow(unsafe_code)]

pub mod branding;
mod build_remote;
// Which display backend a gamescope session gets; the launcher, `--doctor` and
// the loader all ask it, so it is here and not in any one of them.
pub mod gamescope;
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

/// The status the client's teardown watchdog exits with. 124 is `timeout(1)`'s
/// own "the command timed out", which is what this is, and no other exit path
/// in `cordial-run` uses it.
pub const TEARDOWN_TIMEOUT_EXIT: i32 = 124;
/// What the watchdog's last line says. The launcher wants this and the status
/// before it calls the exit harmless, since `timeout` itself also exits 124.
pub const TEARDOWN_TIMEOUT_MARKER: &str = "shutdown sequence has not returned";

/// Whether this build was made with `cordial-runtime/vr`.
pub const VR_COMPILED_IN: bool = cfg!(feature = "vr");

/// An empty directory under the temp dir for one test. New on every call, so
/// that two tests with one tag, or two checkouts running their tests at once,
/// cannot empty each other's.
#[cfg(test)]
pub(crate) fn scratch(tag: &str) -> std::path::PathBuf {
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cordial-host-core-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

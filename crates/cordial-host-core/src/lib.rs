//! What the launcher and the runtime both need from the host, with no GTK.
//!
//! These modules began in `cordial-shell`'s library half, which made
//! `cordial-runtime` depend on the launcher for them (ADR-055). `cordial-shell`
//! re-exports each under its old path.
//!
//! [`profile`] holds ADR-012's claim on a profile. The launcher takes it, and
//! `cordial-run` takes it too when started by hand, which AGENTS.md documents as
//! fully supported.
//!
//! [`network`] is the `vpn-required` gate, here for the same reason: both entry
//! points need to refuse the same profile the same way.
//!
//! [`nvidia`] is what Cordial does only when the GPU is NVIDIA's. The runtime
//! needs the same vendor gate and driver decode as the launcher's diagnostics
//! and crash page.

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
pub mod profile;
pub mod secrets;
pub mod stacking_gate;
pub mod startup_watch;
pub mod title_bar;
pub mod version;
pub mod vulkan_probe;

/// Whether this build was made with `cordial-runtime/vr`.
pub const VR_COMPILED_IN: bool = cfg!(feature = "vr");

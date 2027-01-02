//! Cordial's runtime layer.
//!
//! It registers the Android shared libraries Roblox links against as virtual
//! libraries backed by Cordial's own implementations, then loads `libroblox.so`
//! against them with the AOSP bionic linker, and runs it: the window, input, audio and the Java surface the
//! engine calls into all live here.

// This crate is one of the two places Roblox's ABI actually touches Cordial:
// the bionic linker calls in with raw pointers, and the loader hands them
// back out. Denying `unsafe_code` here would not remove the unsafety, only
// the compiler's ability to see it -- see
// [ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md).
#![allow(unsafe_code)]

/// Window title, naming the graphics API so a screenshot says which was used.
pub fn window_title(backend: &str) -> String {
    format!("Cordial {} ({backend})", env!("CARGO_PKG_VERSION"))
}

pub mod android;
pub mod battery;
pub mod bloxstrap_rpc;
pub mod client_settings;
pub mod cookies;
pub mod crash_handler;
pub mod deeplink;
pub mod devctl;
pub mod device_integrity;
pub mod elf;
pub mod frame_cap;
pub mod game_launch;
pub mod game_log;
pub mod gamemode;
pub mod post_gate;
pub mod worker_nice;
// Not `pub`: its two functions are the raw-pointer half of this crate's
// message-bus entry points, and nothing outside the crate should be reaching
// for them. See ADR-036.
pub mod bionic;
pub mod control;
mod ffi_util;
pub mod flag_reapply;
pub mod flags;
mod flog_shape;
pub mod graphics;
#[cfg(feature = "vr")]
pub mod guest;
pub mod headless;
pub mod identity;
pub mod linking;
pub mod live_settings;
pub mod log_ffi;
pub mod mimalloc_lib;
pub mod old_cpu;
pub mod permissions;
pub mod play_session;
pub mod plugin_host;
pub mod profile;
pub mod refresh;
pub mod roblox_api;
pub mod roblox_theme;
pub mod secrets;
pub mod server_place;
pub mod stop_signal;
pub mod storage;
pub mod stubs;
pub mod symtab;
pub mod unimplemented;
pub mod web_cookies;
pub mod webview;

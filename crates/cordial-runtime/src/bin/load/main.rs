//! `cordial-run`: load `libroblox.so` with the bionic linker, bring the Android activity
//! up around it and run the client until it stops.
//!
//! [`run`] is the list of phases. docs/analysis/startup-order.md has every step, what it
//! needs and what breaks if it moves.

// This binary calls the bionic linker directly, so it needs the same allowance as
// `cordial_runtime`'s crate root (ADR-036).
#![allow(unsafe_code)]

mod activity;
mod app_bridge;
mod args;
mod bootstrap;
mod configure;
mod disk;
mod display;
mod early;
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
mod guest;
mod host;
mod input_natives;
mod late_post;
mod link;
mod local_storage;
mod natives;
mod session;
mod shutdown;
mod web_window;

use std::convert::Infallible;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(never) => match never {},
        Err(code) => code,
    }
}

/// The phases of a launch, in the order they have to run. A phase that ends the
/// launch, for good or ill, returns the exit code as its error.
fn run() -> Result<Infallible, ExitCode> {
    early::enter_process()?;
    let mut opt = early::parse_args()?;
    // What a reader of the log asks first. The library's directory is named for
    // the Roblox build.
    tracing::info!(
        target: "cordial",
        "Cordial {} client, Roblox from {}, log filter {}",
        cordial_host_core::version::full(),
        opt.lib_dir,
        cordial_log::active_filter()
    );
    let _held = host::Held::take(&opt)?;
    host::export_device_profile();
    host::prepare(&mut opt)?;
    host::answer_asset_questions(&opt)?;
    let signed_in_at_start = host::start_services();
    let engine = link::load_engine(&opt)?;
    if link::call_jni_onload(&opt, &engine)? {
        if opt.game_activity {
            activity::bring_up(&opt, engine.lib, signed_in_at_start)?;
        }
        shutdown::dump_classes(&opt);
    }
    shutdown::shut_down()
}

//! `cordial-load` — load `libroblox.so` with the bionic linker.
//!
//! This does not run Roblox. It proves the loader, the relocations and the TLS
//! layout work against the real 116 MB object, and turns
//! docs/framework-api-inventory.md into a prioritised list of what to implement.

// Same boundary as `cordial_runtime`'s own crate root: this binary calls the
// bionic linker directly, and the lint's `[lints] workspace = true` applies
// per compilation unit, so the bin target needs its own allow. See
// ADR-036.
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
    let _held = host::Held::take(&opt)?;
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

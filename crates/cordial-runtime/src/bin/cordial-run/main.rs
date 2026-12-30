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

#[cfg(test)]
mod pump_tests {
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static KEYS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn key(_env: *mut c_void, _class: *mut c_void, _down: u8, _code: i32, _mods: i32, _rep: u8) {
        KEYS.fetch_add(1, Ordering::Relaxed);
    }

    /// In this binary rather than beside `pump`, because a JavaVM only links
    /// where `local_storage`'s symbols are.
    #[test]
    fn a_pump_tick_frees_the_local_references_its_calls_made() {
        let socket = std::env::temp_dir().join(format!("cordial-pump-{}.sock", std::process::id()));
        // SAFETY: test only, see ADR-036.
        unsafe {
            std::env::set_var("CORDIAL_DEV_CONTROL", "1");
            std::env::set_var("CORDIAL_DEV_CONTROL_SOCKET", &socket);
        }
        cordial_runtime::devctl::start();
        // The tick reads the engine's newest log and saves play history, which
        // without these is the developer's own. Nothing is made under it.
        let profiles = std::env::temp_dir().join(format!("cordial-pump-{}", std::process::id()));
        // SAFETY: test only, see ADR-036.
        unsafe {
            std::env::set_var("CORDIAL_PROFILE_ROOT", &profiles);
            std::env::set_var("CORDIAL_FILES_DIR", &profiles);
        }
        let mut control = UnixStream::connect(&socket).expect("control socket");

        cordial_linker_sys::jni::create_vm().expect("JavaVM");
        let none = std::ptr::null_mut();
        cordial_runtime::android::input::set_input_natives(
            none,
            none,
            none,
            key as *const () as *mut c_void,
            none,
            none,
            none,
        );
        let before = cordial_linker_sys::jni::local_refs();
        // Escape, which no focused text box swallows.
        writeln!(control, "tap 1").unwrap();
        let mut reply = String::new();
        BufReader::new(&control).read_line(&mut reply).unwrap();
        cordial_runtime::android::looper::pump(std::time::Duration::from_millis(100), None);
        let _ = std::fs::remove_file(socket);

        assert_eq!(KEYS.load(Ordering::Relaxed), 2, "the tick never reached the native");
        assert_eq!(cordial_linker_sys::jni::local_refs(), before);
    }
}

//! The first steps of a launch: process-wide setup and the modes that end
//! before a profile is touched.

use std::process::ExitCode;

use crate::args::{parse, Options, USAGE};

/// Set the process up while it is still single-threaded, and hand over to the
/// Vulkan probe or the nested compositor if this process is for one of those.
pub(crate) fn enter_process() -> Result<(), ExitCode> {
    // First, so nothing logs before the filter exists (ADR-075). The
    // engine's own `liblog` output goes through it too.
    cordial_log::init(true);
    // Before anything can create the engine's log: the post gate reads only a
    // log that was not modified before this (ADR-065).
    cordial_runtime::post_gate::note_start();
    // Single-threaded here: enable RADV GPU ETC2 decoding before `--vulkan-probe`
    // or any worker threads spawn, unless a user/control env var opted out.
    if cordial_host_core::vulkan_probe::radv_gpu_etc2_wanted() {
        // SAFETY: no other thread exists yet, as above.
        unsafe { std::env::set_var("vk_require_etc2", "true") };
    }
    // What `cordial_window::gtk_renderer` runs in a child of this binary, to ask
    // Vulkan for its devices without loading a driver into the client. Before the
    // profile is claimed: the child must not be refused the one its parent holds.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--vulkan-probe") {
        return Err(ExitCode::from(cordial_host_core::vulkan_probe::run_probe_mode()));
    }
    // After the probe, whose driver crash is its parent's to report.
    cordial_runtime::crash_handler::install();
    cordial_runtime::stop_signal::install();

    // Before the engine has a thread; see the function's own doc.
    cordial_window::host_window::adopt_user_locale_for_gtk();

    // Before the arguments are parsed, because parsing `--profile` latches the
    // profile, and the nested compositor has to be this process's parent before
    // anything touches a display or a profile.
    if !cordial_runtime::headless::is_child()
        && cordial_runtime::headless::nested_argv(&std::env::args_os().collect::<Vec<_>>()).is_some()
    {
        match cordial_runtime::headless::exec_nested() {
            Ok(never) => match never {},
            Err(msg) => {
                tracing::error!(target: "cordial", "{msg}");
                return Err(ExitCode::from(2));
            }
        }
    }
    // Still one thread. After the re-exec above, so that the nested run is not
    // handed our own driver variable and take it for the user's.
    cordial_runtime::android::gpu_choice::apply();
    Ok(())
}

/// Read the command line. A bad one prints why, then the usage.
pub(crate) fn parse_args() -> Result<Options, ExitCode> {
    parse().map_err(|msg| {
        if !msg.is_empty() {
            eprintln!("error: {msg}\n");
        }
        eprint!("{USAGE}");
        // Not part of `USAGE`, which is a `const` and cannot call anything. Compiled in
        // so `strings` can say what a stray `cordial-run` is and its licence.
        eprintln!("{}", cordial_host_core::version::NOTICE);
        ExitCode::from(2)
    })
}

//! The first steps of a launch: process-wide setup and the modes that end
//! before a profile is touched.

use std::process::ExitCode;

use crate::args::{parse, Options, USAGE};

/// Set the process up while it is still single-threaded, and hand over to the
/// Vulkan probe or the nested compositor if this process is for one of those.
pub(crate) fn enter_process() -> Result<(), ExitCode> {
    // First, so nothing logs before the filter exists (ADR-075). The
    // engine's own `liblog` output goes through it too.
    cordial_shell::logging::init(true);
    // Before anything can create the engine's log: the post gate reads only a
    // log that was not modified before this (ADR-065).
    cordial_runtime::post_gate::note_start();
    // Single-threaded here: enable RADV GPU ETC2 decoding before `--vulkan-probe`
    // or any worker threads spawn, unless a user/control env var opted out.
    if cordial_shell::vulkan_probe::radv_gpu_etc2_wanted() {
        std::env::set_var("vk_require_etc2", "true");
    }
    // What `cordial_shell::gtk_renderer` runs in a child of this binary to ask
    // Vulkan for its devices without loading a driver into the client. First,
    // before the profile is claimed or anything else is read: the child must
    // not be refused the profile its parent holds, and it has no business
    // anywhere near one.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--vulkan-probe") {
        return Err(ExitCode::from(cordial_shell::vulkan_probe::run_probe_mode()));
    }
    // After the probe, whose driver crash is its parent's to report.
    cordial_runtime::crash_handler::install();

    // Before the engine has a thread; see the function's own doc.
    cordial_shell::host_window::adopt_user_locale_for_gtk();

    // **Before `parse()`, and that is not stylistic.** `--profile` latches the
    // active profile directory as a side effect of being parsed, and the whole
    // point of `--headless` is that the compositor must already be this
    // process's parent before anything touches a display or a profile. Handing
    // over here means the child does all of it once, properly, inside the
    // nested compositor.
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
    Ok(())
}

/// Read the command line. A bad one prints why, then the usage.
pub(crate) fn parse_args() -> Result<Options, ExitCode> {
    parse().map_err(|msg| {
        if !msg.is_empty() {
            eprintln!("error: {msg}\n");
        }
        eprint!("{USAGE}");
        // Printed here rather than folded into `USAGE`, which is a `const`
        // and cannot call anything. The string itself is compiled into this
        // binary either way -- that is the point of it, so `strings` can
        // answer what a stray `cordial-run` is and what licence it carries.
        eprintln!("{}", cordial_shell::version::NOTICE);
        ExitCode::from(2)
    })
}

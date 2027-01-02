//! `cordial-shell`, the core shell binary: core owns a window, the page that
//! paints at T1 and a settings fallback
//! ([ADR-002](../../../docs/adr/ADR-002-core-shell-and-ui-handoff.md)). It
//! links neither the engine nor the runtime; `window.rs` has the seam for the
//! engine's surface.
//!
//! libadwaita ([ADR-011](../../../docs/adr/ADR-011-wayland-and-libadwaita.md)),
//! so that the colour scheme follows the desktop live and a resize does not
//! flash white behind the canvas.

// This crate root makes `libc` calls too, so `unsafe_code = "deny"` is lifted
// here as well as in `lib.rs`
// ([ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md)).
#![allow(unsafe_code)]

mod app_menu;
mod avatar_3d;
mod browser_account;
mod cli;
mod crash;
mod deep_link;
mod diagnostics;
mod doctor_run;
mod download_progress;
mod flag_import;
mod game_search;
mod install;
mod instructions;
mod landing;
mod launch;
mod launch_wrapper;
mod live_settings;
mod log_report;
mod migration;
mod multi_instance_warning;
mod new_release;
mod played;
mod profile_switcher;
mod quest_wizard;
mod report;
mod roblox_versions;
mod root_warning;
mod runtime_update;
mod runtime_versions;
mod self_update;
mod settings;
mod shell_config;
mod shortcut;
mod sleigh;
mod snow;
mod updater;
mod usage;
mod vr_settings;
mod window;
mod worker;
mod x11_notice;
use cordial_shell::window_state;

/// Guards `CORDIAL_PROFILE_ROOT` in every test of this binary. One lock for all
/// files: a mutex private to one `mod tests` does nothing about another file's
/// tests.
#[cfg(test)]
pub(crate) static PROFILE_ROOT_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The first widget under `from`, itself included, that is `wanted`.
#[cfg(test)]
pub(crate) fn find(
    from: &impl IsA<libadwaita::gtk::Widget>,
    wanted: &dyn Fn(&libadwaita::gtk::Widget) -> bool,
) -> Option<libadwaita::gtk::Widget> {
    let from = from.as_ref();
    if wanted(from) {
        return Some(from.clone());
    }
    std::iter::successors(from.first_child(), |c| c.next_sibling()).find_map(|c| find(&c, wanted))
}

/// Whether a label under `from` reads `text`. One given markup it cannot parse
/// does not.
#[cfg(test)]
pub(crate) fn shows(from: &impl IsA<libadwaita::gtk::Widget>, text: &str) -> bool {
    find(from, &|w| w.downcast_ref::<libadwaita::gtk::Label>().is_some_and(|l| l.text() == text)).is_some()
}

use libadwaita::gtk::gio;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Must match the file name of `packaging/io.github.luohoa97.Cordial.desktop`
/// and its `StartupWMClass`, or the taskbar icon and startup notification
/// silently stop matching.
///
/// A fixed id also makes Cordial single-instance, which the deep-link handler
/// depends on: a second invocation with a URL hands it to the running process
/// and exits.
const APP_ID: &str = "io.github.luohoa97.Cordial";

fn main() -> libadwaita::glib::ExitCode {
    // An empty one means the default, and every path made from it here and in the
    // clients would be relative.
    for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"] {
        if std::env::var_os(name).is_some_and(|value| value.is_empty()) {
            // SAFETY: test only, see ADR-036.
            unsafe { std::env::remove_var(name) };
        }
    }
    // Answered before the `GApplication` exists: a second invocation would be
    // forwarded to the running Cordial and print there or nowhere. It must also
    // work when the shell cannot start (missing WebKitGTK, old GTK, no
    // display), so `argv` is read directly.
    let flags: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = answer_and_exit(&flags) {
        return code;
    }
    let instance = match apply_command_line(&flags) {
        Ok(instance) => instance,
        Err(code) => return code,
    };

    // From here on this process shows a window, and the log export (Report a
    // Problem -> Save logs) wants what it has printed. After every flag that
    // answers and exits, so those keep their plain stdout.
    cordial_shell::session_log::install();
    // After the tee, so colour is decided on the teed stream (ADR-075).
    cordial_shell::logging::init(false);
    tracing::info!(
        target: "cordial",
        "Cordial {} launcher, log filter {}",
        cordial_shell::version::full(),
        cordial_shell::logging::active_filter()
    );
    tracing::info!(target: "cordial", "running on {}", diagnostics::machine());
    if let Some(hardware) = diagnostics::hardware() {
        tracing::info!(target: "cordial", "hardware: {hardware}");
    }
    if let Some(id) = cordial_host_core::version::build_id() {
        tracing::info!(target: "cordial", "cordial-shell build {id}");
    }
    // Off the main thread: finding out asks the package managers.
    std::thread::spawn(diagnostics::log_unknown_install);

    cordial_shell::i18n::init();
    let app = application(instance);
    connect_application(&app);
    quit_on_signal(&app);

    let code = app.run();
    // What a game started from the command line failed at, if it did: a launcher
    // that could not start the client says so on stderr and exits with it, where
    // the interactive one raises a dialog (`window/start_game.rs`, `cli::set_status`).
    match cli::status() {
        0 => code,
        status => libadwaita::glib::ExitCode::from(status),
    }
}

/// The flags that answer on stdout and exit without becoming an application.
/// `None` when there is none, and the launcher is to start.
fn answer_and_exit(flags: &[String]) -> Option<libadwaita::glib::ExitCode> {
    if flags.iter().any(|a| a == "--diagnostics") {
        print!("{}", diagnostics::report());
        return Some(libadwaita::glib::ExitCode::SUCCESS);
    }
    // For a maintainer holding a `.zip` from an issue: does it still match its
    // manifest? Exit 0 only when every file does.
    if let Some(at) = flags.iter().position(|a| a == "--verify-logs") {
        return Some(libadwaita::glib::ExitCode::from(verify_logs(flags.get(at + 1))));
    }
    // `--doctor` for the same reasons, and it must not go through the
    // single-instance forwarding either: it is a question about this machine,
    // asked of this process.
    if flags.iter().any(|a| a == "--doctor") {
        return Some(libadwaita::glib::ExitCode::from(doctor_run::run(flags)));
    }
    // Also before the `GApplication`, and for a scripting reason: importing a
    // flag list should work over ssh and from a dotfiles script, with no window.
    if flags.iter().any(|a| a == "--import-flags") {
        return Some(libadwaita::glib::ExitCode::from(flag_import::run(flags)));
    }
    // The Quest build for "Play in VR", from a file, with no window: the same
    // `quest::import` Settings → VR runs, for a machine where a file picker is
    // the hard part (ADR-053).
    if flags.iter().any(|a| a == "--import-quest-apk") {
        return Some(libadwaita::glib::ExitCode::from(import_quest_apk(flags)));
    }
    // The launcher's own Download Roblox with no window, for a container or a
    // server, where nobody can press it and `--play` exits 4 without a build
    // (ADR-090).
    if flags.iter().any(|a| a == "--update-roblox") {
        return Some(libadwaita::glib::ExitCode::from(update_roblox()));
    }
    // What `--doctor` runs, in a child of this binary, to ask Vulkan for its
    // devices without loading a driver into the launcher. Not in `--help`: it
    // prints a private line format for the doctor to read.
    if flags.iter().any(|a| a == "--vulkan-probe") {
        return Some(libadwaita::glib::ExitCode::from(cordial_shell::vulkan_probe::run_probe_mode()));
    }
    // `GApplication` prints usage only for options it was told about, and none
    // are registered.
    if flags.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Some(libadwaita::glib::ExitCode::SUCCESS);
    }
    None
}

fn verify_logs(path: Option<&String>) -> u8 {
    let Some(path) = path else {
        eprintln!("usage: cordial --verify-logs FILE.zip");
        return 2;
    };
    let read = std::fs::read(path).map_err(|e| e.to_string());
    match read.and_then(|zip| cordial_shell::log_export::verify(&zip)) {
        Ok(Some(files)) => {
            for (name, state) in &files {
                println!("{state:<8} {}", name.escape_debug());
            }
            u8::from(files.iter().any(|(_, state)| *state != "OK"))
        }
        Ok(None) => {
            println!("no manifest (saved by an older Cordial, or the manifest was removed)");
            1
        }
        Err(why) => {
            eprintln!("cordial: could not read {path}: {why}");
            2
        }
    }
}

fn print_help() {
    println!(
        "cordial {version}\n\
             \n\
             Usage: cordial [OPTIONS] [ROBLOX-LINK]\n\
             \n\
             With no arguments it opens the launcher. A `roblox-player:` or\n\
             `roblox:` link joins that experience, which is what your browser\n\
             hands over when you press Play on the website.\n\
             \n\
             To start a game from another program, as PartyDeck does, give it a\n\
             profile and --play: `cordial --profile P2 --play --fullscreen`.\n\
             Each such invocation is a Cordial of its own, so several can run at\n\
             once, one profile each. Inside gamescope see docs/partydeck.md.\n\
             \n\
             Starting a game:\n\
             {game_options}\
             \n\
             Options:\n\
             \x20 --diagnostics  Print which Cordial and Roblox build this is, the\n\
             \x20                distribution, and how Cordial was installed. Paste\n\
             \x20                it into a bug report. The main menu's Report a\n\
             \x20                Problem shows the same block behind a Copy button.\n\
             \x20 --doctor       Check this machine for what stops Roblox running: the\n\
             \x20                display, GPU and Vulkan, sound, keyring and more, each\n\
             \x20                with what to do about it. Exits 1 only if something\n\
             \x20                will stop it starting. --offline skips the update check.\n\
             \x20 --import-flags FILE|-|--sober\n\
             \x20                Merge a Bloxstrap, Fishstrap or Sober FastFlag list into\n\
             \x20                a profile (--profile NAME, --replace). Skips a bad entry\n\
             \x20                and names it; the rest are kept.\n\
             \x20 --import-quest-apk FILE\n\
             \x20                File the Quest build of Roblox, pulled from your own\n\
             \x20                headset, for Play in VR. Checks Roblox's signature.\n\
             \x20 --update-roblox\n\
             \x20                Download the newest Roblox build if it is not here already,\n\
             \x20                with no window. Checks Roblox's signature. Exits 1 if it\n\
             \x20                could not, and leaves the build you have alone.\n\
             \x20 -h, --help     This.\n\
             \n\
             `cordial-run` is the loader this launches and is not meant to be run\n\
             by hand. Issues: https://github.com/luohoa97/cordial/issues\n\
             \n\
             {notice}",
        version = cordial_shell::version::full(),
        game_options = cli::HELP,
        notice = cordial_shell::version::NOTICE,
    );
}

/// Read the command line and set up what follows from it, before any thread
/// exists. `Ok(true)` for an invocation that runs a game of its own.
fn apply_command_line(flags: &[String]) -> Result<bool, libadwaita::glib::ExitCode> {
    // Parsed before the `GApplication`, because an instance told to play is not
    // forwarded to an open launcher (ADR-058).
    let command_line = match cli::parse(flags) {
        Ok(c) => c,
        Err(message) => {
            eprintln!("cordial: {message}");
            return Err(libadwaita::glib::ExitCode::from(2));
        }
    };
    // Checked here, against the defaults, rather than when the first launch
    // reads them: a typo in `--set` should be the first thing a caller hears,
    // not the last thing a game that already started never mentions.
    if let Err(message) = shell_config::with_overrides(&shell_config::ShellConfig::default(), &command_line.settings) {
        eprintln!("cordial: --set: {message}");
        return Err(libadwaita::glib::ExitCode::from(2));
    }
    // For the client, which reads it. Set on this process's own environment
    // because the launcher hands its environment on unchanged (`launch.rs` adds
    // to it and never clears it), and before any thread exists to race it.
    if command_line.fullscreen {
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_FULLSCREEN", "1") };
    }
    // Here for the same reason, and before anything asks which brand it is. The
    // variables in Settings reach the game only, and the joke is mostly here.
    let config = shell_config::load(&shell_config::path());
    let config = shell_config::with_overrides(&config, &command_line.settings).unwrap_or(config);
    if let Some(brand) = launch_wrapper::brand(&config) {
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var(cordial_shell::branding::BRAND_ENV, brand) };
    }
    // Only the 3D logo gains by it. A change of the switch counts from the next start.
    if config.logo_3d {
        cordial_shell::gtk_renderer::choose_for_launcher();
    }
    let instance = command_line.is_instance();
    cli::install(command_line);
    Ok(instance)
}

fn application(instance: bool) -> libadwaita::Application {
    // `HANDLES_OPEN` alone delivers `GFile`s, which reshape a Roblox link
    // (`roblox-player:1+...` becomes `roblox-player:///1+...`, pinned by
    // `deep_link`'s tests). `HANDLES_COMMAND_LINE` hands over the invoking
    // `argv` byte for byte, remote invocations included; `open` stays for D-Bus
    // callers, which have no `argv`.
    //
    // `NON_UNIQUE` for an invocation told to run a game (ADR-058): otherwise a
    // program starting four games gets one, and it must not claim the name from
    // an open launcher.
    let mut app_flags = gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    if instance {
        app_flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    libadwaita::Application::builder().application_id(APP_ID).flags(app_flags).build()
}

/// Open the shell for whichever way the application was started, and hand it
/// any link that came with that.
fn connect_application(app: &libadwaita::Application) {
    // A link that arrives while Cordial is up must reach that window rather
    // than build a second one.
    let shell: Rc<RefCell<Option<window::Shell>>> = Rc::new(RefCell::new(None));

    {
        let shell = shell.clone();
        app.connect_activate(move |app| {
            start(app, &shell);
            // A game started from the command line has no launcher to show.
            if cli::playing() {
                return;
            }
            if let Some(shell) = shell.borrow().as_ref() {
                shell.present();
            }
        });
    }
    {
        // The path every desktop launch takes, local or remote: `Exec=` in the
        // desktop entry passes `%u` as an argument, and this is where it lands
        // unaltered.
        let shell = shell.clone();
        app.connect_command_line(move |app, command_line| {
            start(app, &shell);
            // Lossy is safe here rather than convenient: anything that was not
            // valid UTF-8 comes out with replacement characters, which `accept`
            // refuses along with everything else that is not printable ASCII.
            let arguments: Vec<String> =
                command_line.arguments().into_iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
            // The same grammar `main` read, so a remote invocation's options
            // are not mistaken for links. Its options are not acted on: they
            // belong to another process.
            let links = match cli::parse(&arguments) {
                Ok(parsed) => parsed.links,
                Err(message) => {
                    tracing::warn!(target: "cordial", "ignoring the command line: {message}");
                    Vec::new()
                }
            };
            for link in &links {
                queue(&shell, link);
            }
            let links = links.len();
            // A second invocation with nothing on it is somebody starting
            // Cordial again — from the desktop icon, most likely — and what
            // they want is the window they already have, in front.
            if links == 0
                && !cli::playing()
                && let Some(shell) = shell.borrow().as_ref()
            {
                shell.present();
            }
            // The invoking process's status, which a browser waits on. A
            // refused link is reported here, not to it.
            libadwaita::glib::ExitCode::SUCCESS
        });
    }
    {
        let shell = shell.clone();
        app.connect_open(move |app, files, _hint| {
            start(app, &shell);
            for file in files {
                queue(&shell, &file.uri());
            }
        });
    }
}

fn quit_on_signal(app: &libadwaita::Application) {
    // A signalled shell has no window to come back to, so its games are asked to stop
    // (#270, `launch::stop_clients`). The GTK loop polls the flag, as a handler can do
    // little else safely. The conditional shutdown is registered first, so a second
    // signal ends a shell too wedged to poll.
    {
        let signalled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            let _ = signal_hook::flag::register_conditional_shutdown(signal, 1, signalled.clone());
            let _ = signal_hook::flag::register(signal, signalled.clone());
        }
        let app = app.clone();
        libadwaita::glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            if !signalled.load(std::sync::atomic::Ordering::SeqCst) {
                return libadwaita::glib::ControlFlow::Continue;
            }
            let stopped = launch::stop_clients();
            tracing::info!(target: "cordial", "terminated by a signal; asked {stopped} client(s) to stop, quitting");
            app.quit();
            libadwaita::glib::ControlFlow::Break
        });
    }
}

/// Check a link and hand it to the window, or say why not. It came from a
/// browser and is trusted only as far as [`deep_link::accept`] checks it.
fn queue(shell: &Rc<RefCell<Option<window::Shell>>>, raw: &str) {
    match deep_link::accept(raw) {
        Ok(url) => match shell.borrow().as_ref() {
            Some(shell) => {
                tracing::debug!(target: "deeplink", "received Roblox link");
                // A game started from the command line has no picker to fall
                // back to, so the browser account routing that might need one
                // is skipped: the profile was named.
                if cli::playing() {
                    shell.queue_quietly(url);
                } else {
                    shell.queue_join(url);
                }
            }
            // Unreachable, since `start` built the window just above; said
            // rather than losing a link silently.
            None => tracing::warn!(target: "deeplink", "no window to receive Roblox link"),
        },
        // Reported rather than swallowed: somebody whose browser opens Cordial
        // and appears to do nothing has no other way to find out that the link
        // was refused, or why.
        Err(why) => {
            tracing::warn!(target: "deeplink", "ignoring {why}");
            if let Some(shell) = shell.borrow().as_ref() {
                shell.present();
            }
        }
    }
}

/// Build the window, once: any of three entry points can be first, and every
/// later call, such as a remote invocation, does nothing.
fn start(app: &libadwaita::Application, shell: &Rc<RefCell<Option<window::Shell>>>) {
    if shell.borrow().is_some() {
        return;
    }

    // Before anything can launch: the login is still at the pre-ADR-012 path.
    cordial_shell::startup_watch::stage("moving a pre-profile layout");
    cordial_shell::profile::migrate_legacy_layout();

    cordial_shell::startup_watch::stage("reading settings");
    let config_path = Rc::new(shell_config::path());
    let config = Rc::new(RefCell::new(shell_config::load(&config_path)));

    // ADR-054: before the window, because everything it draws and launches
    // reads the store, and the first launch after the upgrade has things to
    // move into it. Once, by construction -- see `migration`.
    cordial_shell::startup_watch::stage("moving the build store");
    let migrated = migration::run(&mut config.borrow_mut());
    migrated.print();
    if migrated.config_changed()
        && let Err(e) = shell_config::save(&config_path, &config.borrow())
    {
        tracing::warn!(target: "settings", "could not save {}: {e}", config_path.display());
    }

    // The command line, over what was read from disk. After the migration's
    // save, the one write this process may make: from here `shell_config::save`
    // does nothing.
    let playing = cli::playing();
    if let Some(command_line) = cli::active()
        && (command_line.profile.is_some() || command_line.play || !command_line.settings.is_empty())
    {
        shell_config::hold_unsaved(command_line.settings.clone());
        let changed = shell_config::with_overrides(&config.borrow(), &command_line.settings);
        if let Ok(changed) = changed {
            *config.borrow_mut() = changed;
        }
        if let Some(profile) = &command_line.profile {
            config.borrow_mut().profile = profile.clone();
            // Said, not refused: a new profile is a new account, but a typo
            // makes one too, and under gamescope there is no sign-in to
            // recover with (docs/partydeck.md).
            if !cordial_shell::profile::list().iter().any(|p| p == profile) {
                tracing::warn!(
                    target: "profile",
                    "profile {profile:?} does not exist yet, so it starts signed out"
                );
            }
        }
    }

    usage::count(&config.borrow());
    log_report::start(&config.borrow());

    // Applied before the window exists so the very first paint already
    // matches whatever the user last chose in Appearance, rather than
    // flashing the libadwaita default and then correcting itself.
    config.borrow().appearance.apply();

    // Running games follow Settings (ADR-044). Leaked on purpose: the watch has
    // to outlive every window and dropping the guard would stop it.
    cordial_shell::startup_watch::stage("starting the live settings watch");
    let live_watch = live_settings::start(&config_path, &config.borrow());
    std::mem::forget(live_watch);

    // The offer to fetch a newer build is a dialog, and a game that was told to
    // play has nobody to answer it.
    cordial_shell::startup_watch::stage("building the window");
    if !playing {
        // Armed here and not earlier: a game started from the command line
        // shows no launcher, and a watchdog waiting for one would be wrong.
        cordial_shell::startup_watch::arm();
    }
    *shell.borrow_mut() = Some(window::build(app, config, config_path, migrated.offer_newest() && !playing));
    cordial_shell::startup_watch::stage("built the window; waiting for GTK to map it");
    // `--place-id`: waiting as the link the next launch carries, with no banner
    // shown to anybody and no window raised.
    if let Some(link) = cli::active().and_then(|c| c.place_link()) {
        queue(shell, &link);
    }
}

/// `cordial --update-roblox`. Exit 0 when the newest build is kept, 1 when it could not be had.
fn update_roblox() -> u8 {
    use cordial_update::provider::{self, Cancel, Progress};
    let store = cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions);
    // One line per stage, not per chunk: this is read in a log.
    let mut last = String::new();
    let outcome = provider::update_store(&store, &Cancel::new(), &mut |step| {
        let line = match step {
            Progress::Asking { provider } => format!("asking {provider} for the newest Roblox build"),
            Progress::Fetching { file, .. } => format!("downloading {file}"),
            Progress::Verifying { file } => format!("checking {file}"),
        };
        if line != last {
            println!("{line}");
            last = line;
        }
    });
    match outcome {
        Ok(version) => {
            println!("Roblox {version} is ready.");
            0
        }
        Err(e) => {
            eprintln!("cordial: {e}");
            1
        }
    }
}

/// `cordial --import-quest-apk FILE`. Exit 0 when filed (or already held), 1
/// when refused, 2 on a bad command line.
fn import_quest_apk(flags: &[String]) -> u8 {
    // Filing a Quest build in a build that cannot run it would only leave a
    // copy nothing reads.
    if !cordial_shell::vr::HOST_SUPPORTED {
        eprintln!("cordial: this build has no VR support, so there is nowhere to use a Quest build");
        return 1;
    }
    let Some(path) = flags.iter().skip_while(|a| *a != "--import-quest-apk").nth(1) else {
        eprintln!("cordial: --import-quest-apk needs a FILE");
        return 2;
    };
    let root = cordial_update::quest::root();
    match cordial_update::quest::import(
        std::path::Path::new(path),
        &root,
        &cordial_update::apk_signature::pinned_quest(),
    ) {
        Ok(version) => {
            println!("Quest build {version} is ready for Play in VR.");
            0
        }
        Err(e) => {
            eprintln!("cordial: {e}");
            1
        }
    }
}

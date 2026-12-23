//! An OS-level sandbox under the plugin process, when the host has one.
//!
//! ## What this is not
//!
//! **It does not replace the broker, and it cannot.** `bwrap` and `flatpak-spawn --sandbox`
//! only ever narrow what the parent holds, so every effect a plugin causes still has to be
//! performed by Cordial ([ADR-007]).
//!
//! **A sandbox does not narrow a channel.** The Flatpak grants *Cordial* Discord's IPC socket;
//! handing that socket to a confined plugin still hands it a whole Discord IPC connection,
//! which does far more than set presence. Do not let this file become an argument for opening
//! one.
//!
//! ## What it is
//!
//! A third layer. A plugin is a Deno process started with **no permissions at all**
//! ([`crate::host`]) and everything it asks for is checked by the broker. This adds
//! kernel-enforced confinement below Deno, so a Deno escape lands in an empty namespace rather
//! than on the host.
//!
//! ## Why its absence is not a failure
//!
//! **A missing sandbox binary is a downgrade, not a hole.** Without `bwrap` a plugin still has
//! zero Deno permissions and reaches nothing except through the broker, and requiring `bwrap`
//! would make a packaging detail into a permission. What is not acceptable is running without
//! the layer and implying it is there, so [`Sandbox::describe`] is printed at spawn. An
//! installed `bwrap` is not enough either: a host can refuse it the user namespace, which is
//! why [`bubblewrap_works`] probes a real sandbox.
//!
//! ## Flatpak gets no OS layer, deliberately
//!
//! Inside a Flatpak `bwrap` cannot run, and `flatpak-spawn --sandbox` needs
//! `--talk-name=org.freedesktop.Flatpak`, the same D-Bus name that allows `--host`: arbitrary
//! commands outside the sandbox. Taking it would add a sandbox escape in order to sandbox
//! plugins (ADR-002 §2, [ADR-018](../../../docs/adr/ADR-018-plugin-sub-sandboxing.md)). So a
//! Flatpak install gets [`Sandbox::None`]: Deno's zero permissions and the broker.
//!
//! [ADR-007]: ../../../docs/adr/ADR-007-host-resources-are-brokered.md

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Which containment a plugin actually got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    /// `bwrap`, on a host install.
    Bubblewrap,
    /// No OS layer. Deno's zero permissions and the broker only — which is
    /// every Flatpak install, deliberately, and any host without `bwrap`.
    None,
}

impl Sandbox {
    pub fn describe(self) -> &'static str {
        match self {
            Sandbox::Bubblewrap => "bwrap + Deno permissions + broker",
            // Says what is still true rather than only what is missing: a plugin
            // here is not unconfined, it is confined by one layer fewer.
            Sandbox::None => "Deno permissions + broker (no OS sandbox available on this install)",
        }
    }
}

/// Whether this process is itself inside a Flatpak.
///
/// `/.flatpak-info` is present in every Flatpak sandbox and nowhere else, which
/// is the same check `launch.rs` uses for the MangoHud hint. `FLATPAK_ID` is not
/// used: it is inherited by child processes, so a terminal launched from a
/// Flatpak reports itself as one.
///
/// Public because `plugin_host.rs` (a different crate) needs it too, to pick
/// which "Deno is missing" text is true: telling a Flatpak user to install
/// their distribution's package is advice they cannot act on, since the
/// sandbox has no route to the host's package manager.
pub fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// Where `deno` actually lives, and the prefix its own libraries live under.
///
/// **Not a detail that can be skipped.** The first version of this bound only
/// `/usr`, `/lib`, `/lib64` and `/bin`, which is where a distribution package
/// puts an interpreter and is not where anything else does. On the machine this
/// was written on `deno` is a Homebrew install under
/// `/var/home/linuxbrew/.linuxbrew/Cellar/deno/.../bin/deno`, so every sandboxed
/// plugin failed with `execvp deno: No such file or directory` — the plugin did
/// not start at all, which an integration test caught and a unit test would not
/// have.
///
/// Returns the binary's real path plus the directories that have to be visible
/// for it to run. Read-only, all of them: a plugin gets to execute the
/// interpreter, not to modify it.
fn interpreter() -> Option<(PathBuf, Vec<PathBuf>)> {
    // Where the user's own files are, the Roblox login among them.
    let private: Vec<PathBuf> =
        ["HOME", "XDG_DATA_HOME"].iter().filter_map(|v| std::env::var_os(v).map(PathBuf::from)).collect();
    which_deno().map(|found| interpreter_at(found, &private))
}

/// [`interpreter`] for a `deno` already found.
fn interpreter_at(found: PathBuf, private: &[PathBuf]) -> (PathBuf, Vec<PathBuf>) {
    let real = std::fs::canonicalize(&found).unwrap_or_else(|_| found.clone());
    let mut binds = vec![real.clone()];

    // A package manager that versions its installs keeps the shared libraries
    // one level up from the versioned directory, so binding the versioned
    // directory alone is not enough. Homebrew and Linuxbrew both use `Cellar`;
    // strip from there and bind the prefix that contains `lib`.
    let text = real.display().to_string();
    if let Some(cut) = text.find("/Cellar/") {
        binds.push(PathBuf::from(&text[..cut]));
    } else if let Some(bin) = real.parent().filter(|p| p.file_name().is_some_and(|n| n == "bin")) {
        if let Some(prefix) = bin.parent() {
            binds.push(prefix.to_path_buf());
        }
    }
    // The path as it appears on `PATH` too, when that is a symlink into the
    // above: resolving it here does not stop the loader from following it.
    if found != real {
        if let Some(parent) = found.parent().and_then(|p| p.parent()) {
            binds.push(parent.to_path_buf());
        }
    }
    // **Of the user's own directories, only the executable is ever bound.**
    // The prefix of `~/.local/bin/deno` is `~/.local`, which holds
    // `share/cordial/profiles` and the login in it, so a prefix inside `$HOME`
    // or the data directory is dropped, as is one holding either of them, and
    // `/`. A layout that cannot start on the file alone is refused by
    // [`check_interpreter`] rather than given more.
    let whole = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    // An empty or relative variable would be a prefix of everything or nothing.
    let private: Vec<PathBuf> =
        private.iter().filter(|p| p.is_absolute() && p.parent().is_some()).map(|p| whole(p)).collect();
    binds.retain(|b| {
        *b == real || {
            let b = whole(b);
            b.parent().is_some() && !private.iter().any(|p| p.starts_with(&b) || b.starts_with(p))
        }
    });
    (real, binds)
}

/// Whether `deno` can be found at all.
///
/// **Checked before spawning, because otherwise the failure is invisible.**
/// Under `bwrap` the command Cordial builds is `bwrap ... deno ...`, so
/// `Command::spawn` succeeds as soon as *bwrap* starts and the missing
/// interpreter only fails inside the sandbox, asynchronously. Cordial then
/// printed "started" for a plugin that never ran a line and recorded no health
/// error, so Settings showed nothing wrong either -- measured on 2026-09-02 by
/// running with `deno` off `PATH`: three plugins reported started, no
/// `plugin.log` was created, and no health file was written.
///
/// That is the same defect as a stub returning success, and it is why this is
/// a check rather than a comment.
pub fn interpreter_present() -> bool {
    which_deno().is_some()
}

/// The interpreter version Cordial fetches when the host has none.
///
/// Pinned rather than tracking latest, so a plugin that works today does not
/// stop working because somebody else cut a release. Bumping it is a commit.
pub const MANAGED_DENO_VERSION: &str = "2.9.9";

/// Where Cordial keeps an interpreter it fetched itself.
///
/// **The data directory, not the cache**, so clearing caches does not force a re-download, and
/// versioned so a new release does not overwrite a binary a running plugin has open. The
/// Flatpak cannot see a `deno` on the host's `PATH`, so this is the only place one can come
/// from there ([ADR-008](../../../docs/adr/ADR-008-plugins-are-typescript-on-deno.md)).
pub fn managed_deno_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("cordial").join("deno").join(MANAGED_DENO_VERSION))
}

/// The managed interpreter, if it has been fetched.
pub fn managed_deno() -> Option<PathBuf> {
    managed_deno_dir().map(|d| d.join("deno")).filter(|p| p.is_file())
}

/// `deno`: `PATH` first, then well-known install locations, then Cordial's own copy.
///
/// **`PATH` wins deliberately**, as the distribution updates that one and the user chose it.
/// The fixed locations are there because a GUI launcher does not source `.bashrc`/`.zshrc`, so
/// Homebrew's and Deno's installer's `PATH` lines never reach a client started from a desktop
/// icon.
fn which_deno() -> Option<PathBuf> {
    if let Some(found) = std::env::var_os("PATH").and_then(|path| deno_on_path(&path)) {
        return Some(found);
    }
    if let Some(found) = common_deno_locations(std::env::var_os("HOME")).into_iter().find(|c| c.is_file()) {
        return Some(found);
    }
    managed_deno()
}

/// The first `deno` in a `PATH`-shaped list.
fn deno_on_path(path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|d| d.join("deno")).find(|c| c.is_file())
}

/// Well-known places `deno` ends up when it is not on `PATH`, checked in
/// `which_deno` for the GUI-launch case described there.
fn common_deno_locations(home: Option<OsString>) -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from("/home/linuxbrew/.linuxbrew/bin/deno")];
    if let Some(home) = home {
        let home = PathBuf::from(home);
        candidates.push(home.join(".linuxbrew/bin/deno"));
        candidates.push(home.join(".deno/bin/deno"));
    }
    candidates
}

fn have(binary: &str) -> bool {
    Command::new(binary)
        .arg("--help")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Can `bwrap` actually build a sandbox here, as opposed to merely being installed?
///
/// `bwrap --help` succeeds on hosts where the kernel or policy refuses the namespaces (sysctl,
/// AppArmor, SELinux, nesting in a container). There bwrap fails after `Command::spawn` has
/// returned success, and the plugin silently produces nothing
/// ([ADR-018](../../../docs/adr/ADR-018-plugin-sub-sandboxing.md)). So the probe is a real
/// sandbox over the same namespace and mount work as the live argv, and failure falls back to
/// [`Sandbox::None`].
///
/// Cached, because the answer cannot change under a running client.
fn bubblewrap_works() -> bool {
    static WORKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WORKS.get_or_init(|| {
        if !have("bwrap") {
            return false;
        }
        Command::new("bwrap")
            .args(["--unshare-all", "--die-with-parent", "--new-session"])
            .args(["--ro-bind", "/usr", "/usr"])
            .args(["--ro-bind-try", "/lib", "/lib"])
            .args(["--ro-bind-try", "/lib64", "/lib64"])
            .args(["--ro-bind-try", "/bin", "/bin"])
            .args(["--proc", "/proc"])
            .args(["--dev", "/dev"])
            .args(["--tmpfs", "/tmp"])
            .arg("/usr/bin/true")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// Pick the strongest layer this host can actually provide.
pub fn available() -> Sandbox {
    if in_flatpak() {
        // Not `flatpak-spawn --sandbox`: reaching it needs
        // `--talk-name=org.freedesktop.Flatpak`, and that same name grants
        // `--host`, which is arbitrary command execution outside the sandbox.
        // See the header. bwrap is not attempted either — inside a Flatpak it is
        // present and fails, and a failed spawn is a plugin that does not start
        // rather than one that starts unconfined.
        return Sandbox::None;
    }
    if bubblewrap_works() {
        return Sandbox::Bubblewrap;
    }
    Sandbox::None
}

/// The sandbox before anything is run in it: the system, the interpreter's
/// `binds`, and nothing of the user's.
fn confined(binds: &[PathBuf]) -> Command {
    let mut c = Command::new("bwrap");
    c.args(["--unshare-all", "--die-with-parent", "--new-session"])
        // Read-only system, so Deno itself and its libraries resolve.
        .args(["--ro-bind", "/usr", "/usr"])
        .args(["--ro-bind-try", "/lib", "/lib"])
        .args(["--ro-bind-try", "/lib64", "/lib64"])
        .args(["--ro-bind-try", "/bin", "/bin"])
        .args(["--ro-bind-try", "/etc/ssl", "/etc/ssl"])
        .args(["--proc", "/proc"])
        .args(["--dev", "/dev"])
        .args(["--tmpfs", "/tmp"]);
    // Wherever the interpreter actually is — see `interpreter`.
    for b in binds {
        c.arg("--ro-bind-try").arg(b).arg(b);
    }
    // Deno wants somewhere to put its cache. A tmpfs one keeps it off the host
    // and out of the user's real `DENO_DIR`, at the cost of a cold cache per
    // launch, which for a single local module is nothing.
    c.args(["--setenv", "HOME", "/tmp"]).args(["--setenv", "DENO_DIR", "/tmp/deno"]);
    c
}

/// Whether Deno starts with no more than [`command`] will show it.
///
/// **Asked before spawning, for the reason [`interpreter_present`] is:** bwrap
/// starts whatever happens inside it, so an interpreter that cannot run there
/// would be reported as a started plugin. A version manager's shim or a
/// Homebrew inside `$HOME` needs more of the home directory than the one file,
/// and is told so instead of being given it.
pub fn check_interpreter(sandbox: Sandbox) -> std::io::Result<()> {
    match (sandbox, interpreter()) {
        (Sandbox::Bubblewrap, Some((real, binds))) => starts_confined(&real, &binds),
        _ => Ok(()),
    }
}

fn starts_confined(real: &Path, binds: &[PathBuf]) -> std::io::Result<()> {
    let out = confined(binds).args(["--chdir", "/"]).arg(real).arg("--version").output()?;
    // The name too, not only the exit status: a `mise` shim resolves to `mise`,
    // which answers `--version` perfectly well and then runs no plugin.
    if out.status.success() && out.stdout.starts_with(b"deno ") {
        return Ok(());
    }
    Err(std::io::Error::other(format!(
        "the Deno at {} does not run in the plugin sandbox, which shows it nothing of your home directory but \
         the program itself because your Cordial login is kept there. Version manager shims and a Homebrew \
         inside your home directory need more. Use your distribution's `deno` package or the binary from \
         https://deno.com",
        real.display()
    )))
}

/// Build the command that runs `entry`, optionally reloading it as it changes.
///
/// **`reload` is Deno's own `--watch`, not a watcher of Cordial's.** `--watch` rather than
/// `--watch-hmr` because a plugin's whole contract is the handshake it performs on startup, so
/// re-running it is the correct reload. `--no-clear-screen` stops Deno wiping the terminal
/// Cordial is logging to.
///
/// Only set for unpacked plugins in Developer mode (`manifest::unpacked_dirs`); an installed
/// plugin does not change under a running client.
pub fn command(sandbox: Sandbox, entry: &Path, reload: bool) -> Command {
    command_with(sandbox, entry, reload, interpreter())
}

/// [`command`] with the interpreter's location supplied rather than looked
/// up, so a test can say where Deno is without editing the process's `PATH`.
///
/// The confinement is deliberately severe: no network, no writable filesystem,
/// no session bus. The entry is bound read-only and `/tmp` is a private tmpfs.
///
/// Nothing else of the user's home is visible but the `deno` executable, when
/// that is where it lives -- see [`interpreter_at`].
///
/// `--die-with-parent` is needed: without it a sandboxed plugin outlives a
/// Cordial that crashed, holding a pipe nothing reads.
fn command_with(sandbox: Sandbox, entry: &Path, reload: bool, interpreter: Option<(PathBuf, Vec<PathBuf>)>) -> Command {
    let mut deno_args: Vec<&str> = vec!["run", "--no-prompt", "--quiet"];
    if reload {
        deno_args.push("--watch");
        deno_args.push("--no-clear-screen");
    }
    match sandbox {
        Sandbox::Bubblewrap => {
            let (deno, binds) = match interpreter {
                Some((real, binds)) => (real, binds),
                None => (PathBuf::from("deno"), Vec::new()),
            };
            let mut c = confined(&binds);

            // The one thing from the user's world, read-only.
            //
            // **The directory, not the file, when watching.** A bind mount of
            // a single file follows that inode, and every editor worth using
            // writes a temporary and renames over the original -- so the
            // sandbox would go on showing the old contents and `--watch` would
            // see nothing. Binding the plugin's own directory means the rename
            // is visible, and it is also the only arrangement in which a
            // plugin can have more than one module at all.
            //
            // Still read-only, still nothing else from the user's world.
            let inside = if reload {
                let dir = entry.parent().unwrap_or(Path::new("/"));
                let name = entry.file_name().and_then(|n| n.to_str()).unwrap_or("entry.ts").to_string();
                c.args(["--ro-bind", &dir.display().to_string(), "/plugin"]);
                format!("/plugin/{name}")
            } else {
                c.args(["--ro-bind", &entry.display().to_string(), "/plugin/entry.ts"]);
                "/plugin/entry.ts".to_string()
            };
            c.args(["--chdir", "/"]).arg(deno).args(&deno_args).arg(inside);
            c
        }
        Sandbox::None => {
            // **The path `interpreter_present` found, not the bare name.**
            // This was `Command::new("deno")`, resolved against `PATH` at
            // spawn time, while the check before it also accepts Linuxbrew,
            // `~/.deno` and Cordial's own downloaded copy. Inside the
            // Flatpak -- always `Sandbox::None`, and where the downloaded
            // copy is the only Deno there can be -- the check said yes and the
            // spawn said ENOENT, which was then reported as "Deno is not
            // installed" for a Deno sitting in the data directory.
            let mut c = match interpreter {
                Some((real, _)) => Command::new(real),
                None => Command::new("deno"),
            };
            c.args(&deno_args).arg(entry);
            c
        }
    }
}

#[cfg(test)]
mod tests {

    /// **The Linuxbrew fallback names a real path, not a guess.** Regression
    /// test for the 2026-09-23 report: Deno at
    /// `/home/linuxbrew/.linuxbrew/bin/deno`, working from a terminal,
    /// invisible to a client launched without that shell's `PATH`. Runs
    /// against whatever is actually at that path on the machine running the
    /// suite and skips otherwise -- faking a Homebrew Cellar symlink would
    /// prove nothing about whether `interpreter()` resolves the real one.
    #[test]
    fn a_linuxbrew_install_off_path_is_found_and_bound_by_prefix() {
        let linuxbrew = std::path::Path::new("/home/linuxbrew/.linuxbrew/bin/deno");
        if !linuxbrew.is_file() {
            return; // Nothing to check on a host without Linuxbrew.
        }
        // No test here edits `PATH` or `HOME`: the others spawn Deno from
        // parallel threads and were failing with "deno is not on PATH".
        let found = super::common_deno_locations(None).into_iter().find(|c| c.is_file());
        assert_eq!(found.as_deref(), Some(linuxbrew), "the Linuxbrew fallback must not need PATH or HOME");
        let (_real, binds) = super::interpreter_at(linuxbrew.to_path_buf(), &[]);
        assert!(
            binds.iter().any(|b| b == std::path::Path::new("/home/linuxbrew/.linuxbrew")),
            "the Cellar-relative prefix must be bound, not just the binary: {binds:?}"
        );
    }

    #[test]
    fn the_root_and_the_home_directory_are_never_bound() {
        let home = std::env::temp_dir().join(format!("cordial-sandbox-bind-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".deno/bin")).unwrap();
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join(".deno/bin/deno"), "").unwrap();
        std::os::unix::fs::symlink(home.join(".deno/bin/deno"), home.join("bin/deno")).unwrap();
        let private = std::slice::from_ref(&home);
        let (real, linked) = super::interpreter_at(home.join("bin/deno"), private);
        // Any file in `/bin` stands in for `/bin/deno`.
        let (_, system) = super::interpreter_at("/bin/sh".into(), private);
        // A data directory moved outside the home directory holds the login
        // just the same, so a prefix holding it is not bound either.
        std::fs::create_dir_all(home.join("opt/bin")).unwrap();
        std::fs::write(home.join("opt/bin/deno"), "").unwrap();
        let (moved, holding_data) = super::interpreter_at(home.join("opt/bin/deno"), &[home.join("opt/share")]);
        let _ = std::fs::remove_dir_all(&home);
        assert!(!system.contains(&std::path::PathBuf::from("/")), "the whole root was bound: {system:?}");
        assert_eq!(linked, [real], "more of the home directory than the executable was bound");
        assert_eq!(holding_data, [moved], "the prefix holding the data directory was bound");
    }

    /// The `$HOME`-relative candidates must actually be under the caller's
    /// `$HOME`, not a hardcoded one -- otherwise this "fix" only ever works
    /// on the machine it was written on.
    #[test]
    fn common_locations_include_the_home_relative_installs() {
        let candidates = super::common_deno_locations(Some("/tmp/cordial-sandbox-test-home".into()));
        assert!(candidates.contains(&std::path::PathBuf::from("/home/linuxbrew/.linuxbrew/bin/deno")));
        assert!(candidates.contains(&std::path::PathBuf::from("/tmp/cordial-sandbox-test-home/.linuxbrew/bin/deno")));
        assert!(candidates.contains(&std::path::PathBuf::from("/tmp/cordial-sandbox-test-home/.deno/bin/deno")));
    }

    /// **The interpreter check must not be skipped when `bwrap` exists.**
    ///
    /// The bug: under bubblewrap the command is `bwrap ... deno ...`, so
    /// `Command::spawn` succeeds the moment bwrap starts and a missing Deno
    /// fails inside the sandbox, out of sight. Cordial printed "started" for
    /// three plugins that never ran a line and wrote no health record, so
    /// Settings showed nothing wrong either -- measured 2026-09-02 with `deno`
    /// off `PATH`. This pins the predicate the spawn path now checks first.
    #[test]
    fn a_deno_on_path_is_found() {
        let dir = std::env::temp_dir().join(format!("cordial-deno-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(super::deno_on_path(dir.as_os_str()), None, "nothing named deno is in this directory");

        let fake = dir.join("deno");
        std::fs::write(&fake, b"#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(super::deno_on_path(dir.as_os_str()), Some(fake), "a `deno` on PATH must be found");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    /// The unconfined command must run the Deno that was found, wherever it
    /// is, and not whatever `PATH` happens to name. Off-`PATH` installs are
    /// the Flatpak's only kind.
    #[test]
    fn the_unconfined_command_runs_the_interpreter_that_was_found() {
        let found = PathBuf::from("/data/cordial/deno/2.9.9/deno");
        let c = command_with(Sandbox::None, Path::new("/plugins/x/main.ts"), false, Some((found.clone(), vec![])));
        assert_eq!(Path::new(c.get_program()), found.as_path());
        // With nothing found it still names `deno`, so the failure is the
        // ordinary, reportable one.
        let c = command_with(Sandbox::None, Path::new("/plugins/x/main.ts"), false, None);
        assert_eq!(c.get_program().to_string_lossy(), "deno");
    }

    #[test]
    fn every_layer_says_what_is_still_true_not_only_what_is_missing() {
        // The unconfined case is the one that matters: "no OS sandbox" must not
        // read as "no sandbox", because the Deno process still holds no
        // permissions at all and the broker still checks every request.
        let none = Sandbox::None.describe();
        assert!(none.contains("Deno permissions"), "{none}");
        assert!(none.contains("broker"), "{none}");
        assert!(Sandbox::Bubblewrap.describe().contains("broker"));
    }

    #[test]
    fn the_sandboxed_commands_still_run_the_same_deno_with_no_permissions() {
        // The layer must not quietly change what it wraps. Both forms run deno
        // with `--no-prompt` and no `--allow-*`; a sandbox that also handed the
        // plugin a permission would be a downgrade wearing the word "sandbox".
        for s in [Sandbox::Bubblewrap, Sandbox::None] {
            let c = command(s, Path::new("/plugins/x/main.ts"), false);
            let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(args.contains(&"--no-prompt".to_string()), "{s:?}: {args:?}");
            assert!(!args.iter().any(|a| a.starts_with("--allow-")), "{s:?} granted a Deno permission: {args:?}");
        }
    }

    #[test]
    fn the_sandbox_shares_nothing_and_dies_with_cordial() {
        let args: Vec<String> = command(Sandbox::Bubblewrap, Path::new("/p/main.ts"), false)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--unshare-all".to_string()), "{args:?}");
        // Without this a sandboxed plugin outlives a Cordial that crashed.
        assert!(args.contains(&"--die-with-parent".to_string()), "{args:?}");
        // The host's /tmp is not the plugin's /tmp.
        assert!(args.contains(&"--tmpfs".to_string()), "{args:?}");
        // The entry module goes in read-only. A writable bind would let a
        // plugin rewrite its own entry point.
        let ro = args.windows(3).any(|w| w[0] == "--ro-bind" && w[2] == "/plugin/entry.ts");
        assert!(ro, "the entry module is not bound read-only: {args:?}");
    }

    /// **Reload binds the plugin's directory, and only when reloading.**
    ///
    /// A bind mount of a single file follows that inode, so an editor writing
    /// a temporary and renaming over the original leaves the sandbox showing
    /// the old contents -- `--watch` would see nothing and the whole feature
    /// would appear to work and never reload. The directory bind is what makes
    /// it work, and it is confined to the reloading case because it widens
    /// what the plugin can read.
    #[test]
    fn reloading_binds_the_directory_and_watches() {
        let on: Vec<String> = command(Sandbox::Bubblewrap, Path::new("/p/main.ts"), true)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(on.contains(&"--watch".to_string()), "{on:?}");
        // Deno otherwise wipes the terminal Cordial is logging to.
        assert!(on.contains(&"--no-clear-screen".to_string()), "{on:?}");
        assert!(
            on.windows(3).any(|w| w[0] == "--ro-bind" && w[1] == "/p" && w[2] == "/plugin"),
            "the plugin directory is not bound: {on:?}"
        );
        assert!(on.contains(&"/plugin/main.ts".to_string()), "{on:?}");

        // And an installed plugin gets neither: watching one is a thread doing
        // nothing, and the wider bind would be reach it has no use for.
        let off: Vec<String> = command(Sandbox::Bubblewrap, Path::new("/p/main.ts"), false)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!off.contains(&"--watch".to_string()), "{off:?}");
        assert!(
            !off.windows(3).any(|w| w[0] == "--ro-bind" && w[2] == "/plugin"),
            "an installed plugin must not get the directory: {off:?}"
        );
    }

    #[test]
    fn a_flatpak_install_takes_no_os_layer() {
        // Pinning the decision rather than the mechanism: the portal that would
        // provide one also grants host command execution, so `available()` must
        // not reach for it. This asserts the reasoning survives -- if someone
        // adds a Flatpak branch, this is what should stop them without reading
        // ADR-018 first.
        if in_flatpak() {
            assert_eq!(available(), Sandbox::None);
        }
    }

    /// **`available()` must never name a layer that cannot start.** The
    /// distinction is the whole point of `bubblewrap_works`: a host can have
    /// `bwrap` on `PATH` and still be unable to unshare a user namespace, and
    /// the old check could not tell those apart.
    ///
    /// This asserts the two answers agree in both directions on whatever host
    /// runs it, so it is a real assertion on a machine with a working bwrap
    /// (this one, and every CI runner but the Arch container) *and* a real
    /// assertion on one without (that container, which is where the bug was
    /// found). Not conditioned on `have("bwrap")`, because "installed" is
    /// exactly the signal being rejected.
    #[test]
    fn the_layer_offered_is_one_that_can_actually_start() {
        if in_flatpak() {
            return; // Decided by ADR-018 above, not by the probe.
        }
        match available() {
            Sandbox::Bubblewrap => {
                assert!(bubblewrap_works(), "bwrap was offered as the layer and cannot build a sandbox here")
            }
            Sandbox::None => assert!(!bubblewrap_works(), "bwrap can build a sandbox here and was not offered"),
        }
    }

    /// The probe must reject a `bwrap` that is missing outright, without the
    /// caller having to check first. Cheap, and it pins the ordering inside
    /// `bubblewrap_works` -- which cannot be tested through the cache, since
    /// that is a process-wide `OnceLock`.
    #[test]
    fn a_binary_that_does_not_exist_is_not_available() {
        assert!(!have("cordial-no-such-binary-exists"));
    }
}

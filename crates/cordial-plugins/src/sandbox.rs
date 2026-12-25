//! An OS-level sandbox under the plugin process, when the host has one.
//!
//! It is a third layer, below Deno's zero permissions ([`crate::host`]) and the broker, so that a
//! Deno escape lands in an empty namespace rather than on the host. It does not replace the
//! broker: confinement only narrows, so every effect is still Cordial's to perform ([ADR-007]).
//! Nor does a sandbox narrow a channel. Handing a confined plugin the Discord IPC socket still
//! hands it the whole connection, so do not let this file become an argument for opening one.
//!
//! A missing `bwrap` is a downgrade, not a hole, and requiring it would make a packaging detail
//! into a permission. But never imply a layer that is not there: [`Sandbox::describe`] is printed
//! at spawn, and [`bubblewrap_works`] probes, since an installed `bwrap` can still be refused.
//!
//! **A Flatpak gets no OS layer, deliberately.** `bwrap` cannot run there, and
//! `flatpak-spawn --sandbox` needs `--talk-name=org.freedesktop.Flatpak`, the same name that
//! grants `--host`: a sandbox escape taken in order to sandbox plugins
//! (ADR-002 §2, [ADR-018](../../../docs/adr/ADR-018-plugin-sub-sandboxing.md)).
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

/// Whether this process is itself inside a Flatpak, by `/.flatpak-info`. Not `FLATPAK_ID`, which
/// child processes inherit.
///
/// Public so `cordial-plugin-host` can pick the "Deno is missing" text: a Flatpak user cannot install
/// their distribution's package.
pub fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// Where `deno` actually lives, and the directories that must be visible, read-only, for it to
/// run. It is not always under `/usr` (Homebrew, for one), and a binding that misses it stops
/// every plugin with `execvp deno: No such file or directory`.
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

    // Homebrew keeps shared libraries above the versioned `Cellar` directory, so bind the prefix.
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
    // **Of the user's own directories, only the executable is ever bound.** The prefix of
    // `~/.local/bin/deno` is `~/.local`, which holds the profiles and the login in them, so a
    // prefix inside `$HOME` or the data directory is dropped, as is one holding either, and `/`.
    // A layout that cannot start on the file alone is refused by [`check_interpreter`].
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
/// Checked before spawning: under `bwrap`, `Command::spawn` succeeds as soon as bwrap starts, so
/// a missing interpreter fails out of sight and the plugin reads as started, with no health
/// error.
pub fn interpreter_present() -> bool {
    which_deno().is_some()
}

/// The interpreter version Cordial fetches when the host has none. Pinned, so a working plugin
/// does not break because Deno cut a release.
pub const MANAGED_DENO_VERSION: &str = "2.9.9";

/// Where Cordial keeps an interpreter it fetched itself.
///
/// The data directory, not the cache, so clearing caches does not force a re-download, and
/// versioned so a new release does not overwrite a binary a running plugin has open. It is the
/// only source in a Flatpak, which cannot see the host's `PATH`
/// ([ADR-008](../../../docs/adr/ADR-008-plugins-are-typescript-on-deno.md)).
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

/// `deno`: `PATH` first (the distribution updates it and the user chose it), then well-known
/// install locations, then Cordial's own copy. The fixed locations are there because a desktop
/// launcher does not source shell rc files, so their `PATH` lines never reach it.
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
/// `bwrap --help` succeeds where the kernel or policy refuses the namespaces (sysctl, AppArmor,
/// SELinux, a container), and bwrap then fails after `Command::spawn` returned success
/// ([ADR-018](../../../docs/adr/ADR-018-plugin-sub-sandboxing.md)). So the probe is a real
/// sandbox with the live argv's namespace and mount work. Cached: it cannot change under a
/// running client.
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
        // Not `flatpak-spawn --sandbox` (see the header). Nor bwrap: inside a Flatpak it is
        // present and fails, and a failed spawn is a plugin that does not start.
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
/// Asked before spawning, as with [`interpreter_present`]. A version manager's shim or a
/// Homebrew inside `$HOME` needs more of the home directory than one file, and is told so instead
/// of being given it.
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

/// Nothing fetched and no `deno.json`: an import map could point anywhere, and Deno downloads from
/// its default hosts without asking for the network permission. `bwrap` already allowed neither.
const LOCAL_ONLY: [&str; 3] = ["--no-remote", "--no-npm", "--no-config"];

/// Refuse a plugin that imports a file from outside its own folder.
///
/// **"No Deno permissions" does not cover imports.** Deno loads every module it can find by reading
/// the source without a permission check, `--deny-read` included, and a file imported as text is
/// handed to the plugin. Without `bwrap`, which is every Flatpak, one line read the saved login. An
/// address the plugin computes as it runs is checked, so what `deno info` lists is what needs
/// refusing here. See [ADR-018](../../../docs/adr/ADR-018-plugin-sub-sandboxing.md).
pub fn check_imports(entry: &Path) -> std::io::Result<()> {
    let deno = interpreter().map_or_else(|| PathBuf::from("deno"), |(real, _)| real);
    let out = Command::new(deno).args(["info", "--json", "--quiet"]).args(LOCAL_ONLY).arg(entry).output()?;
    let folder = entry.parent().unwrap_or(Path::new("/")).canonicalize()?;
    match outside(&out.stdout, &folder) {
        Some(paths) if paths.is_empty() => Ok(()),
        Some(paths) => Err(std::io::Error::other(format!(
            "it imports a file that is outside its own folder or cannot be loaded: {}",
            paths.join(", ")
        ))),
        // Not started: an unanswered question is not a yes.
        None => Err(std::io::Error::other(format!(
            "its imports could not be checked: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}

/// The files in a `deno info --json` document that are not known to be under `folder`, or `None` if
/// it is not such a document. `folder` is canonical.
///
/// A module that would not load has no `local` path, and is refused unless it is the entry: the
/// syntax error a plugin gets for importing somebody else's file as code quotes the file.
fn outside(info: &[u8], folder: &Path) -> Option<Vec<String>> {
    let info: serde_json::Value = serde_json::from_slice(info).ok()?;
    let entry = info.get("roots")?.get(0)?.as_str()?;
    let mut found = Vec::new();
    for module in info.get("modules")?.as_array()? {
        let specifier = module.get("specifier")?.as_str()?;
        let inside = match module.get("local").and_then(|l| l.as_str()) {
            Some(local) => Path::new(local).canonicalize().is_ok_and(|p| p.starts_with(folder)),
            None => !specifier.starts_with("file:") || specifier == entry,
        };
        if !inside {
            found.push(specifier.to_string());
        }
    }
    Some(found)
}

/// Build the command that runs `entry`, optionally reloading it as it changes.
///
/// `reload` is Deno's `--watch`, not `--watch-hmr`: a plugin's contract is its startup handshake,
/// so re-running it is the correct reload. Set only for unpacked plugins in Developer mode
/// (`manifest::unpacked_dirs`).
pub fn command(sandbox: Sandbox, entry: &Path, reload: bool) -> Command {
    command_with(sandbox, entry, reload, interpreter())
}

/// [`command`] with the interpreter's location supplied, so a test need not edit `PATH`.
///
/// Severe on purpose: no network, no writable filesystem, no session bus, the entry read-only and
/// `/tmp` a private tmpfs. Nothing of the user's home shows but the `deno` executable if it lives
/// there ([`interpreter_at`]). `--die-with-parent` stops a plugin outliving a crashed Cordial.
fn command_with(sandbox: Sandbox, entry: &Path, reload: bool, interpreter: Option<(PathBuf, Vec<PathBuf>)>) -> Command {
    let mut deno_args: Vec<&str> = vec!["run", "--no-prompt", "--quiet"];
    deno_args.extend(LOCAL_ONLY);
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
            // When watching, the directory and not the file: a single-file bind follows the
            // inode, and editors save by renaming over the original, so `--watch` would see
            // nothing. It also lets a plugin have more than one module.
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
            // The path `interpreter_present` found, not the bare name: it also accepts
            // Linuxbrew, `~/.deno` and Cordial's own copy (the only one a Flatpak can have),
            // which a `PATH` lookup at spawn misses.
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

    /// A Linuxbrew Deno off `PATH` is found and bound. Runs only where one is installed, since a
    /// faked Cellar symlink would prove nothing.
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

    /// Pins the predicate the spawn path checks first, because bwrap starting says nothing about
    /// Deno being there.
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

    /// Reload binds the plugin's directory so an editor's rename-over is seen, and only when
    /// reloading, because it widens what the plugin can read.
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
        // A Flatpak portal for this also grants host command execution (ADR-018), so
        // `available()` must not reach for it.
        if in_flatpak() {
            assert_eq!(available(), Sandbox::None);
        }
    }

    /// `available()` must never name a layer that cannot start: `bwrap` on `PATH` is not enough
    /// where the user namespace is refused. Checks both directions on whatever host runs it, so
    /// not conditioned on `have("bwrap")`, which is the signal being rejected.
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

    /// The probe rejects a missing `bwrap` itself. `bubblewrap_works` cannot be tested through its
    /// process-wide cache.
    #[test]
    fn a_binary_that_does_not_exist_is_not_available() {
        assert!(!have("cordial-no-such-binary-exists"));
    }
}

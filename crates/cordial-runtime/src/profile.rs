//! Profiles: which one this instance runs, and where it lives.
//!
//! See [ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md) for the
//! vocabulary. An *instance* is a running Cordial process; a *profile* is the
//! directory this module resolves: one account's Roblox storage, plugin set and
//! flag overrides.
//!
//! **The lock that makes "one instance per profile" true is not here.** It is
//! `cordial_host_core::profile::claim_for_instance`, which `main` in `bin/load/`
//! calls before anything touches the directory. Do not write a second copy: the
//! one this module had was never called, and `cordial-run` ran unlocked. This
//! module only decides *which* directory.
//!
//! Nothing structurally stops two Cordial processes opening one profile, and
//! Roblox's storage is not built for two writers: the failure looks like Cordial
//! corrupting a login.
//!
//! A profile holds configuration as well as storage (`flags.json`,
//! `plugin-grants.json`, `plugins/<id>/settings.json`), per
//! [ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md): a plugin
//! approved in a throwaway profile must not be approved in the one somebody plays
//! on. The session and identity are in the secret service (`secrets.rs`), keyed
//! by this directory's path, and land here only on a machine that has none.
//! `flags.rs` and `cordial_plugins` decide what goes in it, and take the
//! directory rather than looking it up.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Where profiles live. `$XDG_DATA_HOME/cordial/profiles`, falling back the way
/// the rest of the tree does.
///
/// One implementation, in `cordial_host_core::profile`, rather than the same
/// environment walk written twice. The client claims its profile through
/// `cordial_host_core::profile`, so a second copy of this that drifted by a
/// character would lock one directory and write to another.
pub fn root() -> PathBuf {
    cordial_host_core::profile::root()
}

/// The profile an instance runs when it was told nothing else.
///
/// Not arbitrary: `migrate_legacy_layout` lands pre-existing storage here, so
/// picking any other name would present as being logged out.
pub const DEFAULT_NAME: &str = "default";

/// The profile this instance is running, once something has said which.
///
/// One process runs one profile for its whole life — that is ADR-012's
/// definition of an instance, and the `flock`
/// `cordial_host_core::profile::claim_for_instance` takes in `main` is what makes
/// it true rather than a convention — so this is a fact about the process and
/// is recorded once as one.
static ACTIVE: OnceLock<PathBuf> = OnceLock::new();

/// Record which profile this instance runs.
///
/// **The profile arrives as a command-line argument, and everything else lives
/// underneath it.** Flag overrides, plugin grants and each plugin's settings
/// are all resolved from this one directory, so a second argument naming any
/// of them would be a second source of truth for something already decided.
/// Settings in particular must not be passed in on the command line: they are
/// read from the profile while the client runs, and the `DFFlag`/`DFInt`/
/// `DFString` families exist precisely so that a value can change mid-session
/// (ADR-005). An argument is fixed at exec and could never express that.
///
/// Refuses a second, different answer rather than taking it. Changing profile
/// under a running engine would mean two `appData` directories in one session,
/// which is the corruption ADR-012's lock exists to prevent — arriving by a
/// different door.
pub fn set_active(dir: PathBuf) -> Result<(), String> {
    // Create and tighten here as well as in `cordial_host_core`'s `acquire`, because they
    // are not the same door and this one runs first: `parse()` resolves
    // `--profile` before `main` claims anything. A hand-started `cordial-run
    // --profile <name>` used to reach only this, and so ran against a
    // directory `create_dir_all` had left at the umask's `0755`. That was
    // survivable while the profile only held Roblox's own storage. It is not
    // now that Cordial writes a session token into it — see `cookies.rs` and
    // ADR-012 — so the mode is applied wherever a profile is chosen, not only
    // where it is locked.
    let _ = std::fs::create_dir_all(&dir);
    restrict_to_owner(&dir);
    match ACTIVE.set(dir.clone()) {
        Ok(()) => Ok(()),
        Err(_) if ACTIVE.get() == Some(&dir) => Ok(()),
        Err(_) => Err(format!(
            "this instance already runs {}; a profile cannot be changed while the client is up",
            ACTIVE.get().expect("set failed, so it is set").display()
        )),
    }
}

/// The profile directory everything else in this process hangs off.
///
/// Falls back to [`DEFAULT_NAME`] for a `cordial-run` started by hand, which
/// has been told no profile and must not therefore write somewhere new — that
/// would look exactly like being logged out.
pub fn active() -> PathBuf {
    ACTIVE.get().cloned().unwrap_or_else(|| root().join(DEFAULT_NAME))
}

pub use cordial_host_core::profile::Build;

static BUILD: OnceLock<Build> = OnceLock::new();

/// Record which build this instance runs: the Quest build under
/// `--guest-arm64`, the phone build otherwise. Once, before anything opens
/// engine storage, for the same reason as [`set_active`].
pub fn set_build(build: Build) {
    let _ = BUILD.set(build);
}

pub fn build() -> Build {
    BUILD.get().copied().unwrap_or(Build::Phone)
}

/// The directory this instance's engine storage hangs off: `data/` and `run/`
/// live under it. The profile itself for the phone build, and its `quest/`
/// for the Quest build ([ADR-053](../../../docs/adr/ADR-053-vr-is-a-mode-of-the-android-runtime.md)).
/// Everything that is the account -- the lock, the saved sign-in, flags,
/// grants, the control sockets -- stays on [`active`].
pub fn engine_root() -> PathBuf {
    cordial_host_core::profile::engine_root(&active(), build())
}

/// The engine's `files`/`cache` root: `CORDIAL_FILES_DIR` if somebody set it,
/// otherwise `data/` under [`engine_root`]. One function rather than the five
/// hand-written `format!`s it replaces, which is how a Quest run would
/// otherwise have read its logs from one tree and written them to another.
pub fn engine_data() -> PathBuf {
    std::env::var_os("CORDIAL_FILES_DIR").map(PathBuf::from).unwrap_or_else(|| engine_root().join("data"))
}

/// A profile name that cannot escape the profile root.
///
/// Names reach this from a command line and, later, from the launcher's own UI,
/// so `../` and absolute paths are refused rather than sanitised — quietly
/// rewriting a name would mean the profile a user selected is not the one they
/// get. Same reasoning as the zip-slip defence in `android::asset`.
///
/// The rule itself lives with the lock that enforces the directory it protects.
pub fn is_valid_name(name: &str) -> bool {
    cordial_host_core::profile::is_valid_name(name)
}

pub fn dir(name: &str) -> Result<PathBuf, String> {
    cordial_host_core::profile::dir(name)
}

/// Make a profile directory readable only by its owner.
///
/// The profile holds a live session (Cordial is its custodian, see `cookies.rs`
/// and ADR-012), so `create_dir_all` applying the umask, `0755` on a normal
/// desktop, would let any other account on the machine take it. It also holds
/// `flags.json`, `plugin-grants.json`, Roblox's `appData`, and the `0600` store
/// that a machine with no secret service falls back to.
///
/// Best-effort: a filesystem without Unix permissions is not a reason to refuse
/// to launch.
fn restrict_to_owner(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.mode() & 0o077 != 0 {
            perms.set_mode(0o700);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Move a pre-ADR-012 layout into place, once.
///
/// Storage used to live at `cordial/instances/default/run`. Renaming without
/// moving would present as being logged out for no reason.
///
/// Runs only when the old path exists and the new one does not, so it cannot
/// clobber a profile someone has already used.
///
/// **Deliberately not delegated to `cordial_host_core::profile`'s copy.** That
/// one defers the rename while any `cordial-run` is up. Called from `cordial-run`
/// the check finds *itself* and would defer for ever, so a client started other
/// than through the launcher would never migrate.
pub fn migrate_legacy_layout() -> Option<PathBuf> {
    let legacy = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/instances/default");
    let target = root().join("default");
    if !legacy.is_dir() || target.exists() {
        return None;
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    match std::fs::rename(&legacy, &target) {
        Ok(()) => {
            // The legacy directory was created with the old umask, so tighten it
            // on the way in rather than inheriting a world-readable cookie.
            restrict_to_owner(&target);
            tracing::info!(
                target: "profile",
                "moved {} to {} (ADR-012)",
                legacy.display(),
                target.display()
            );
            Some(target)
        }
        // A cross-device rename is the one plausible failure. Leaving the old
        // directory in place and saying so beats a half-copied login.
        Err(e) => {
            tracing::warn!(
                target: "profile",
                "could not move {} to {} ({e}); the old location is untouched",
                legacy.display(),
                target.display()
            );
            None
        }
    }
}

/// Profiles that exist, for the launcher's switcher.
pub fn list() -> Vec<String> {
    cordial_host_core::profile::list()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// `CORDIAL_PROFILE_ROOT` is process-wide and cargo runs tests in parallel
    /// threads of one process, so two tests pointing it at different scratch
    /// directories will interleave and read each other's. They passed anyway on
    /// the first run, which is exactly how a one-in-three flake gets committed —
    /// this project already has one of those in its history. Serialised instead.
    static ENV: Mutex<()> = Mutex::new(());

    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("cordial-profile-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        std::env::set_var("CORDIAL_PROFILE_ROOT", &p);
        (p, guard)
    }

    // The lock's own tests — refusal, inheritance across `exec`, release on
    // exit — live with the lock, in `cordial_host_core::profile`. They used to be
    // duplicated here against a duplicate implementation that no caller
    // reached, which is how this module came to pass its tests while
    // `cordial-run` took no lock at all.

    #[test]
    fn the_active_profile_is_decided_once_and_defaults_to_the_migrated_one() {
        // One test rather than three, because `ACTIVE` is a `OnceLock` and the
        // fallback can only be observed before anything has set it. Written as
        // a sequence for that reason, not for brevity.
        let (_root, _g) = scratch("active");
        assert_eq!(
            active(),
            root().join(DEFAULT_NAME),
            "a client told nothing must use the profile the migration lands storage in, \
             or a hand-started run presents as being logged out"
        );

        let chosen = dir("alt_account").unwrap();
        set_active(chosen.clone()).unwrap();
        assert_eq!(active(), chosen);

        // And the directory it just made is `0700`. Asserted here rather than
        // in a test of its own because `ACTIVE` is a `OnceLock`: a second test
        // calling `set_active` would be refused by whichever ran first, and a
        // test that passes because of test ordering is worse than no test.
        // `create_dir_all` applies the umask, which on a normal desktop gives
        // `0755` — another account could read the flag overrides, the plugin
        // grants, Roblox's own appData, and the fallback session store on a
        // machine with no secret service. This is the door a hand-run
        // `cordial-run --profile <name>` comes through, and it has to hold
        // whether or not the lock is taken afterwards.
        let mode = std::fs::metadata(&chosen).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "profile must not be group- or world-accessible");

        // Saying yes to the same answer twice is not a conflict; the launcher
        // and the client both resolving the same argument is ordinary.
        assert!(set_active(chosen.clone()).is_ok());

        // A different answer is. Two profiles in one session means two appData
        // directories, which is the corruption the lock exists to prevent
        // arriving by another door.
        let refused = set_active(dir("main").unwrap());
        assert!(refused.is_err(), "a second, different profile must be refused");
        assert_eq!(active(), chosen, "and the first answer must still stand");
    }
}

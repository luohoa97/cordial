//! Profiles: which one this instance runs, and where it lives (ADR-012). A
//! *profile* holds one account's Roblox storage, plugin set, grants and flag
//! overrides, so that a plugin approved in a throwaway profile is not approved in
//! the one somebody plays on (ADR-013). The session is in the secret service
//! (`secrets.rs`), keyed by this directory's path.
//!
//! **The one-instance lock is not here**: it is
//! `cordial_host_core::profile::claim_for_instance`, called by `main` in
//! `bin/load/`. Do not write a second copy; the one this module had was never
//! called, and `cordial-run` ran unlocked.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Where profiles live. Delegated to `cordial_host_core::profile`, where the lock
/// is, so the two cannot drift.
pub fn root() -> PathBuf {
    cordial_host_core::profile::root()
}

/// The profile an instance runs when told nothing else. `migrate_legacy_layout`
/// lands old storage here, so another name would present as logged out.
pub const DEFAULT_NAME: &str = "default";

/// The profile this instance is running. One process runs one profile for its
/// whole life (ADR-012).
static ACTIVE: OnceLock<PathBuf> = OnceLock::new();

/// Record which profile this instance runs.
///
/// Everything per profile resolves from this directory, and settings are read
/// from it while running rather than passed as arguments, so they can change
/// mid-session (ADR-005). A second, different answer is refused: two `appData`
/// directories in one session is the corruption the lock prevents.
pub fn set_active(dir: PathBuf) -> Result<(), String> {
    // Create and tighten here too: `--profile` is resolved before `main` claims
    // the lock, and the profile holds a session token.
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

/// The profile directory everything else hangs off, [`DEFAULT_NAME`] if none was
/// given, so a hand-run client does not look logged out.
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

/// The root of this instance's engine storage (`data/`, `run/`): the profile, or
/// its `quest/` for the Quest build (ADR-053). Everything that is the account,
/// the lock included, stays on [`active`].
pub fn engine_root() -> PathBuf {
    cordial_host_core::profile::engine_root(&active(), build())
}

/// The engine's `files`/`cache` root: `CORDIAL_FILES_DIR`, else `data/` under
/// [`engine_root`].
pub fn engine_data() -> PathBuf {
    std::env::var_os("CORDIAL_FILES_DIR").map(PathBuf::from).unwrap_or_else(|| engine_root().join("data"))
}

/// A profile name that cannot escape the profile root: `../` and absolute paths
/// are refused rather than rewritten, or the user would get a profile they did
/// not choose.
pub fn is_valid_name(name: &str) -> bool {
    cordial_host_core::profile::is_valid_name(name)
}

pub fn dir(name: &str) -> Result<PathBuf, String> {
    cordial_host_core::profile::dir(name)
}

/// Make a profile directory readable only by its owner: it holds a live session,
/// and the umask's `0755` would let other accounts take it. Best-effort.
fn restrict_to_owner(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.mode() & 0o077 != 0 {
            perms.set_mode(0o700);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Move a pre-ADR-012 layout (`cordial/instances/default/run`) into place, once,
/// only if the old path exists and the new does not.
///
/// **Deliberately not `cordial_host_core::profile`'s copy**, which defers while
/// any `cordial-run` is up: called from `cordial-run` it would find itself.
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

    /// `CORDIAL_PROFILE_ROOT` is process-wide and tests run in parallel.
    static ENV: Mutex<()> = Mutex::new(());

    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("cordial-profile-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", &p) };
        (p, guard)
    }

    // The lock's own tests live with the lock, in `cordial_host_core::profile`.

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

        // And the directory is `0700`, not the umask's `0755`. Asserted here
        // because `ACTIVE` is a `OnceLock`, so a second test calling
        // `set_active` would depend on test ordering.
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

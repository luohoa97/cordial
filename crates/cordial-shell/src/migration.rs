//! The first launch after ADR-054: moving what the old layout held into the
//! store, once, before the window exists, so the same build keeps launching.
//!
//! First a store left in `~/.cache/cordial/builds` moves to `$XDG_DATA_HOME`
//! (`store::relocate`), since cleaners delete caches. Then, per
//! `store::migration_plan`, a slot or Sober build with nothing in the store is
//! verified and copied in (never linked: a Flatpak sees Sober's directory
//! read-only), and a file chosen in Settings is filed, unpinned profiles pinned
//! to it and the setting cleared. Last, the old slot is re-pointed at the
//! newest entry, for `just client` and `--lib-dir`.
//!
//! Success removes what triggered it; a failure leaves it, is reported and is
//! retried next time. Nothing of Sober's is deleted, moved or written, on any
//! path.

use cordial_update::provider::{self, import};
use cordial_update::store::{self, Legacy, Slot, Source, Step};
use std::path::{Path, PathBuf};

use crate::shell_config::ShellConfig;

/// What a run did, for the log and for the one question it may owe the user.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Entries moved out of the cache store.
    pub moved: Vec<String>,
    /// Builds filed, with how they arrived.
    pub filed: Vec<(String, Source)>,
    /// Profiles pinned to a file the user had chosen.
    pub pinned_profiles: Vec<String>,
    /// `roblox.apk` was cleared, so the config needs saving.
    pub cleared_settings_apk: bool,
    /// Things that did not work, in words.
    pub failures: Vec<String>,
}

impl Report {
    pub fn config_changed(&self) -> bool {
        self.cleared_settings_apk
    }

    /// Whether Sober's build was just copied in. Its updates used to move with
    /// Sober's app; they now move with Cordial's, so this is the one launch
    /// that asks once whether to fetch the newest (ADR-054, decision 4).
    pub fn offer_newest(&self) -> bool {
        self.filed.iter().any(|(_, s)| *s == Source::Sober)
    }

    pub fn print(&self) {
        for v in &self.moved {
            tracing::info!(target: "update", "moved {v} to the data directory");
        }
        for (v, source) in &self.filed {
            tracing::info!(target: "update", "filed Roblox {v} ({})", source.as_str());
        }
        for p in &self.pinned_profiles {
            tracing::info!(target: "update", "pinned profile {p} to the file chosen in Settings");
        }
        if self.cleared_settings_apk {
            tracing::info!(target: "update", "cleared the APK path saved in Settings");
        }
        for f in &self.failures {
            tracing::warn!(target: "update", "{f}");
        }
    }
}

/// Where things are, handed in so a test can run a migration without the
/// machine's real directories.
pub struct Env {
    pub cache_store: PathBuf,
    pub store_root: PathBuf,
    pub slot: PathBuf,
    pub managed_apk: Option<PathBuf>,
    pub sober_apk: Option<PathBuf>,
    /// Every profile directory, for pinning.
    pub profiles: Vec<PathBuf>,
    pub trusted: Vec<String>,
}

impl Env {
    pub fn live() -> Env {
        let sober = crate::install::sober_apk();
        Env {
            cache_store: store::cache_store(),
            store_root: store::root(),
            slot: crate::install::engine_cache(),
            managed_apk: cordial_update::install::managed_base(),
            sober_apk: sober.is_file().then_some(sober),
            profiles: cordial_shell::profile::list()
                .iter()
                .filter_map(|n| cordial_shell::profile::dir(n).ok())
                .collect(),
            trusted: cordial_update::apk_signature::pinned(),
        }
    }
}

pub fn run(config: &mut ShellConfig) -> Report {
    run_with(config, &Env::live())
}

pub fn run_with(config: &mut ShellConfig, env: &Env) -> Report {
    let mut report = Report::default();

    match store::relocate(&env.cache_store, &env.store_root) {
        Ok(moved) => report.moved = moved,
        Err(e) => {
            report.failures.push(format!("could not move the build store out of {}: {e}", env.cache_store.display()))
        }
    }

    let entries = store::list_in(&env.store_root);
    let legacy = Legacy {
        store_has_complete_entry: entries.iter().any(|e| e.complete),
        slot: slot_state(&env.slot, &env.store_root),
        slot_archive: slot_archive(&env.slot),
        orphan_archive: orphan_archive(&entries, env.sober_apk.as_deref()),
        managed_apk: env.managed_apk.clone(),
        sober_apk: env.sober_apk.clone(),
        settings_apk: config.roblox.apk.clone(),
    };
    for step in store::migration_plan(&legacy) {
        match step {
            Step::File { apk, source } => match file(&apk, source, env) {
                Ok(version) => report.filed.push((version, source)),
                Err(why) => report.failures.push(format!("could not file {}: {why}", apk.display())),
            },
            Step::ImportChosen { apk } => match file(&apk, Source::for_path(&apk), env) {
                Ok(version) => {
                    report.filed.push((version.clone(), Source::for_path(&apk)));
                    let failures = report.failures.len();
                    report.pinned_profiles = pin_unpinned(&env.profiles, &version, &mut report.failures);
                    // Or a profile that got no pin would have nothing left to say
                    // which build it was on.
                    if report.failures.len() == failures {
                        config.roblox.apk = None;
                        report.cleared_settings_apk = true;
                    }
                }
                // Left in place: the file may be on a drive that is not mounted
                // right now, and clearing the only record of what the user chose
                // would turn "try again later" into "lost".
                Err(why) => report
                    .failures
                    .push(format!("could not import the APK chosen in Settings ({}): {why}", apk.display())),
            },
        }
    }

    repoint_slot(&env.slot, &env.store_root);
    report
}

/// Verify, copy and file one build.
fn file(apk: &Path, source: Source, env: &Env) -> Result<String, String> {
    let found = import::from_file(apk)?;
    provider::import_into_store_trusting(
        &found,
        source,
        &env.store_root,
        &env.trusted,
        &provider::Cancel::new(),
        &mut |_| {},
    )
    .map_err(|e| e.to_string())
}

/// Pin every profile without a pin to `version` and return them. A user who
/// chose a file meant it, and Latest would move them to the newest entry. One that
/// cannot be pinned goes to `failures`.
pub fn pin_unpinned(profile_dirs: &[PathBuf], version: &str, failures: &mut Vec<String>) -> Vec<String> {
    let mut pinned = Vec::new();
    for dir in profile_dirs {
        if cordial_shell::profile::pinned_version(dir).is_some() {
            continue;
        }
        match cordial_shell::profile::set_pinned_version(dir, Some(version)) {
            Ok(_) => pinned.extend(dir.file_name().and_then(|n| n.to_str()).map(str::to_string)),
            Err(e) => failures.push(format!("could not pin {} to {version}: {e}", dir.display())),
        }
    }
    pinned
}

/// What the old slot is.
pub fn slot_state(slot: &Path, store_root: &Path) -> Slot {
    match std::fs::symlink_metadata(slot) {
        Ok(m) if m.file_type().is_symlink() => {
            if store::current_in(store_root, slot).is_some() && slot.join(crate::install::LIBRARY).is_file() {
                Slot::LinkIntoStore
            } else {
                // Dangling, or a link to somewhere that is not the store.
                Slot::Absent
            }
        }
        Ok(m) if m.is_dir() && slot.join(crate::install::LIBRARY).is_file() => Slot::Directory,
        _ => Slot::Absent,
    }
}

/// The archive the slot's engine was extracted from, if it still exists. The
/// stamp is `size mtime path` (`cordial_update::cache`) and a path may hold
/// spaces.
pub fn slot_archive(slot: &Path) -> Option<PathBuf> {
    let stamp = cordial_update::cache::stamp_of(slot)?;
    let mut fields = stamp.splitn(3, ' ');
    fields.next()?;
    fields.next()?;
    let path = PathBuf::from(fields.next()?.trim_end());
    path.is_file().then_some(path)
}

/// The archive of an entry kept without its own. The 0.24.1 Flatpak could not
/// hard link Sober's archives across the read-only mount and kept such an
/// entry, leaving the slot link dangling after the move. Its `.from` stamp
/// names the archive; Sober's directory is the fallback, only because such an
/// entry exists, so Sober alone still files nothing.
pub fn orphan_archive(entries: &[store::Entry], sober: Option<&Path>) -> Option<PathBuf> {
    let newest = entries.iter().filter(|e| !e.complete).max_by(|a, b| store::compare(&a.version, &b.version))?;
    slot_archive(&newest.dir).or_else(|| sober.map(Path::to_path_buf))
}

/// Point the old slot at the newest entry when it is absent or a link. A real
/// directory is somebody's engine (the override's or `just client`'s) and is
/// left alone.
fn repoint_slot(slot: &Path, store_root: &Path) {
    let free = match std::fs::symlink_metadata(slot) {
        Ok(m) => m.file_type().is_symlink(),
        Err(_) => true,
    };
    if !free {
        return;
    }
    // The newest complete entry, not the newest launchable one: old entries are
    // not yet verified, and the slot's users read only an engine and its
    // archive.
    let newest = store::list_in(store_root)
        .into_iter()
        .filter(|e| e.complete)
        .max_by(|a, b| store::compare(&a.version, &b.version));
    if let Some(entry) = newest
        && let Err(e) = store::point_current_at(slot, &entry.dir)
    {
        tracing::warn!(target: "update", "could not point {} at Roblox {}: {e}", slot.display(), entry.version);
    }
}

#[cfg(test)]
mod tests;

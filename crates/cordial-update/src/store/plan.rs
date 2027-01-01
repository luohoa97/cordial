//! What a launch, a cleanup or the move to the store should do, decided from what
//! is on disk without touching it.

use super::{compare, is_valid_version, Entry, Source};
use std::path::PathBuf;

//
// Pure functions of what is on disk: what they decide is destructive or refuses a launch, so it
// must be testable without building a store (ADR-054).

/// The newest entry a launch may run: complete, with a recorded signer. Ordered by [`compare`],
/// not by the caller's order.
///
/// One known not to work gives way to [`last_good`], and runs if there is none: a list must never
/// leave Latest with nothing (ADR-106).
pub fn latest(entries: &[Entry]) -> Option<&Entry> {
    let newest = newest_launchable(entries)?;
    Some(last_good(entries).filter(|_| newest.known_broken).unwrap_or(newest))
}

/// The newest build, when [`latest`] passes over it for an older one.
pub fn held_back(entries: &[Entry]) -> Option<&Entry> {
    newest_launchable(entries).filter(|newest| latest(entries).is_some_and(|e| e.version != newest.version))
}

fn newest_launchable(entries: &[Entry]) -> Option<&Entry> {
    entries.iter().filter(|e| e.launchable()).max_by(|a, b| compare(&a.version, &b.version))
}

/// The newest launchable build that has loaded here.
fn last_loaded<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> Option<&'a Entry> {
    let loaded = entries.into_iter().filter(|e| e.launchable() && e.loaded_by.is_some());
    loaded.max_by(|a, b| compare(&a.version, &b.version))
}

/// [`last_loaded`] of those not known to be broken.
fn last_good(entries: &[Entry]) -> Option<&Entry> {
    last_loaded(entries.iter().filter(|e| !e.known_broken))
}

/// What a profile asks of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice<'a> {
    /// The newest build in the store, whatever it is when the client starts.
    Latest,
    /// One build, by the engine's version.
    Pinned(&'a str),
}

/// Why a launch cannot take a build from the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing in the store. The first-run screen is the answer, not an error.
    Empty,
    /// Something is there and none of it can be run: kept without its
    /// archives, or never checked for a signature.
    NothingUsable {
        incomplete: Vec<String>,
        unsigned: Vec<String>,
    },
    Missing(String),
    Incomplete(String),
    Unsigned(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Empty => write!(f, "Cordial has no Roblox build yet."),
            Refusal::NothingUsable { incomplete, unsigned } => {
                write!(f, "Cordial's store holds Roblox builds it cannot run.")?;
                if !unsigned.is_empty() {
                    write!(
                        f,
                        " Cordial could not establish who signed {}, so it will not run {}.",
                        unsigned.join(", "),
                        if unsigned.len() == 1 { "it" } else { "them" }
                    )?;
                }
                if !incomplete.is_empty() {
                    write!(f, " {} kept without the APK it came from, so its assets are gone.", incomplete.join(", "))?;
                }
                write!(f, " Download Roblox again from Settings.")
            }
            Refusal::Missing(v) => write!(
                f,
                "This profile is pinned to Roblox {v}, and that build is not in Cordial's store. \
                 Open Settings and choose another version, or choose Latest."
            ),
            Refusal::Incomplete(v) => write!(
                f,
                "This profile is pinned to Roblox {v}, and Cordial kept that build's engine \
                 without the APK it came from, so its assets are gone and it cannot be run on its \
                 own. Choose Latest, or pin a build Cordial has downloaded since."
            ),
            Refusal::Unsigned(v) => write!(
                f,
                "This profile is pinned to Roblox {v}, and Cordial has not established who signed \
                 that build, so it will not run it. Choose Latest, or download the build again."
            ),
        }
    }
}

/// The outcome of [`resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Entry(String),
    Refused(Refusal),
}

/// What a profile's choice comes to. A pin never falls back to Latest, which would silently run
/// the build the user pinned away from (ADR-033).
pub fn resolve(choice: Choice<'_>, entries: &[Entry]) -> Resolved {
    match choice {
        Choice::Latest => match latest(entries) {
            Some(entry) => Resolved::Entry(entry.version.clone()),
            None if entries.is_empty() => Resolved::Refused(Refusal::Empty),
            None => Resolved::Refused(Refusal::NothingUsable {
                incomplete: entries.iter().filter(|e| !e.complete).map(|e| e.version.clone()).collect(),
                unsigned: entries
                    .iter()
                    .filter(|e| e.complete && e.signer.is_none())
                    .map(|e| e.version.clone())
                    .collect(),
            }),
        },
        Choice::Pinned(version) => match entries.iter().find(|e| e.version == version) {
            None => Resolved::Refused(Refusal::Missing(version.to_string())),
            Some(e) if !e.complete => Resolved::Refused(Refusal::Incomplete(version.to_string())),
            Some(e) if e.signer.is_none() => Resolved::Refused(Refusal::Unsigned(version.to_string())),
            Some(e) => Resolved::Entry(e.version.clone()),
        },
    }
}

/// Which builds a garbage collection removes. Kept: the newest, the newest launchable, pinned,
/// in use, and the `spare` newest of the rest; pins do not count against `spare`. Then also
/// [`last_loaded`] and [`last_good`], after the count, so that the list of broken builds can keep
/// a build and never cost one. Returns only valid version names from `entries`, so nothing outside
/// the store.
pub fn gc_plan(entries: &[Entry], pins: &[String], in_use: &[String], spare: usize) -> Vec<String> {
    let mut by_age: Vec<&Entry> = entries.iter().filter(|e| is_valid_version(&e.version)).collect();
    by_age.sort_by(|a, b| compare(&b.version, &a.version));
    let newest = by_age.first().map(|e| e.version.clone());
    let runnable = newest_launchable(entries).map(|e| e.version.clone());
    let loaded = [last_loaded(entries), last_good(entries)].map(|e| e.map(|e| e.version.clone()));
    let mut spared = 0usize;
    let mut doomed = Vec::new();
    for entry in by_age {
        let v = &entry.version;
        if Some(v) == newest.as_ref() || Some(v) == runnable.as_ref() || pins.contains(v) || in_use.contains(v) {
            continue;
        }
        if spared < spare {
            spared += 1;
            continue;
        }
        if !loaded.contains(&Some(v.clone())) {
            doomed.push(v.clone());
        }
    }
    doomed
}

/// What the slot at `lib/<abi>` was before this release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    Absent,
    /// A link into the store: the build it names is an entry already.
    LinkIntoStore,
    /// A real directory holding an engine, which no entry corresponds to.
    Directory,
}

/// What the first launch after the upgrade finds on disk.
#[derive(Debug, Clone)]
pub struct Legacy {
    pub store_has_complete_entry: bool,
    pub slot: Slot,
    /// The archive the slot's `.from` stamp names, if it is still there.
    pub slot_archive: Option<PathBuf>,
    /// The archive named by the `.from` stamp of the newest entry held without its archives, else
    /// Sober's. 0.24.1's Flatpak left such entries (`EXDEV` hard-linking from Sober's mount), and
    /// `relocate` leaves the slot link dangling, so nothing else names the missing archives.
    pub orphan_archive: Option<PathBuf>,
    /// `build/<abi>/base.apk`, which only a build Cordial installed has.
    pub managed_apk: Option<PathBuf>,
    pub sober_apk: Option<PathBuf>,
    /// The APK chosen in Settings, which was a launch source before.
    pub settings_apk: Option<PathBuf>,
}

/// One thing the migration does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Verify these archives, copy them into the store and file them.
    File { apk: PathBuf, source: Source },
    /// The same for a file the user chose, and every profile with no pin is
    /// pinned to the result: somebody who chose a file meant that file, and
    /// Latest would otherwise move them off it.
    ImportChosen { apk: PathBuf },
}

/// What the migration does, in order. `CORDIAL_APK` is a per-run override, never a build.
///
/// Sober's build is filed only when the old launch was running it (a real directory at
/// `lib/<abi>`), and only after the archive the slot's stamp names, so nothing re-imports
/// silently. A Settings APK is imported even over a non-empty store: the user chose it.
pub fn migration_plan(legacy: &Legacy) -> Vec<Step> {
    if let Some(apk) = &legacy.settings_apk {
        return vec![Step::ImportChosen { apk: apk.clone() }];
    }
    if legacy.store_has_complete_entry {
        return Vec::new();
    }
    let candidate = match legacy.slot {
        Slot::Directory => legacy.slot_archive.as_ref().or(legacy.managed_apk.as_ref()).or(legacy.sober_apk.as_ref()),
        // No slot: only Cordial's own install or an orphaned entry shows what the old
        // launch ran.
        _ => legacy.managed_apk.as_ref().or(legacy.orphan_archive.as_ref()),
    };
    match candidate {
        Some(apk) => {
            let source = match Source::for_path(apk) {
                Source::Sober => Source::Sober,
                _ => Source::Legacy,
            };
            vec![Step::File { apk: apk.clone(), source }]
        }
        None => Vec::new(),
    }
}

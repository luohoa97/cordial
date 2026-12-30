//! What a launch, a cleanup or the move to the store should do, decided from what
//! is on disk without touching it.

use super::{compare, is_valid_version, Entry, Source};
use std::path::PathBuf;

//
// Pure functions of what is on disk, handed in: a launch, a garbage collection and the migration
// decide something destructive or refuse to start a client, and must be testable without building
// a store (ADR-054).

/// The newest entry a launch may run: complete, with a recorded signer. Ordered by [`compare`],
/// not by the caller's order.
pub fn latest(entries: &[Entry]) -> Option<&Entry> {
    entries.iter().filter(|e| e.launchable()).max_by(|a, b| compare(&a.version, &b.version))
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

/// What a profile's choice comes to, given the store.
///
/// A pin refuses and never falls back to Latest: that would silently run the build the user
/// pinned away from (ADR-033).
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

/// Which builds a garbage collection removes.
///
/// Kept: the newest entry, the newest launchable one ([`latest`]), every pinned one, every one in
/// use, and the `spare` newest of the rest. A pinned build does not count against `spare`, or two
/// pins would evict the build before the newest. Returns only names that are versions and are in
/// `entries`, so nothing it returns can be a path outside the store.
pub fn gc_plan(entries: &[Entry], pins: &[String], in_use: &[String], spare: usize) -> Vec<String> {
    let mut by_age: Vec<&Entry> = entries.iter().filter(|e| is_valid_version(&e.version)).collect();
    by_age.sort_by(|a, b| compare(&b.version, &a.version));
    let newest = by_age.first().map(|e| e.version.clone());
    let runnable = latest(entries).map(|e| e.version.clone());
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
        doomed.push(v.clone());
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
    /// The archive named by the `.from` stamp of the newest entry the store holds without its
    /// archives, if it is still there, else Sober's when such an entry exists.
    ///
    /// 0.24.1's Flatpak could not hard link from Sober's read-only mount (`EXDEV`), so it kept an
    /// entry with the engine and no `base.apk`. `relocate` moves that entry and leaves the slot
    /// link dangling, so nothing else in the plan names the missing archives.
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

/// What the migration does, in order. `CORDIAL_APK` is a per-run override and is never read as a
/// build.
///
/// Sober's directory alone is no reason to file anything, so nothing re-imports silently: a
/// machine with Sober and no slot gets the first-run screen. Sober's build is filed only when the
/// old launch was running it, which always left a real directory at `lib/<abi>`, and then only
/// after the archive the slot's stamp names. A Settings APK is imported even over a non-empty
/// store, because it outranked every other legacy source and the user chose it.
pub fn migration_plan(legacy: &Legacy) -> Vec<Step> {
    if let Some(apk) = &legacy.settings_apk {
        return vec![Step::ImportChosen { apk: apk.clone() }];
    }
    if legacy.store_has_complete_entry {
        return Vec::new();
    }
    let candidate = match legacy.slot {
        Slot::Directory => legacy.slot_archive.as_ref().or(legacy.managed_apk.as_ref()).or(legacy.sober_apk.as_ref()),
        // No slot: only a build Cordial installed itself, or an entry the old Flatpak kept without
        // its archives, shows what the old launch ran. Sober's directory alone does not.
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

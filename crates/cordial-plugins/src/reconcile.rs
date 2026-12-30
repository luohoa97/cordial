//! Deciding what changed in a profile's plugin set, so a running client can start, stop or
//! restart exactly the plugins that moved
//! ([ADR-038](../../../docs/adr/ADR-038-plugin-hot-swap.md)).
//!
//! Everything here is pure (read the disk, compare snapshots); the plugin host acts on the
//! answer, so [`diff`] is testable without Deno, `bwrap` or a client.
//!
//! [`desired_state`] repeats the discovery of `plugin_host::start_all`, silently, because it runs
//! once a second. **The rule must stay the same in both:** system root first, then the user root
//! skipping ids a built-in claims, unpacked plugins excluded.
//!
//! Unpacked plugins (`CORDIAL_UNPACKED_PLUGINS`) reload through Deno's `--watch`, and two
//! supervisors restarting one plugin would race, so neither side of the diff includes one.
//!
//! A plugin with no granted capability is never spawned, so revoking the last one reports like an
//! uninstall. While one remains, `plugin_host::refresh_grant` carries the new set to the running
//! plugin, and [`Change::Regrant`] only logs that.

use crate::capability::Capability;
use crate::manifest::{self, Plugin};
use crate::{enablement, grants};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// "Are these the same bytes", for one plugin's own files. Not a security boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    fn of(manifest_text: &[u8], entry: Option<&[u8]>) -> Fingerprint {
        let mut h = Sha256::new();
        h.update(manifest_text);
        // Tells no entry module from an empty one, and marks where the entry begins, so bytes
        // moving between the two fields change the hash.
        h.update([entry.is_some() as u8]);
        if let Some(bytes) = entry {
            h.update(bytes);
        }
        Fingerprint(h.finalize().into())
    }
}

/// The fingerprint [`desired_state`] would compute for `plugin`. An ordinary launch must record a
/// [`Snapshot`] with it, or the first tick would read a running plugin as a fresh install.
pub fn fingerprint_of(plugin: &Plugin) -> Fingerprint {
    let manifest_text = std::fs::read(plugin.dir.join("plugin.json")).unwrap_or_default();
    let entry_bytes = plugin.entry_path().ok().and_then(|p| std::fs::read(p).ok());
    Fingerprint::of(&manifest_text, entry_bytes.as_deref())
}

/// What a running plugin's supervisor remembers about it: only what [`diff`] compares, not the
/// whole parsed [`Plugin`].
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub fingerprint: Fingerprint,
    pub granted: BTreeSet<Capability>,
    /// The manifest's `version`, only so a restart can be logged as an update. [`diff`] does not
    /// compare it; a version bump changes the fingerprint.
    pub version: Option<String>,
}

/// One plugin this profile wants running right now: enough to spawn it, and
/// the fingerprint the next tick will compare against.
#[derive(Debug, Clone)]
pub struct Desired {
    pub plugin: Plugin,
    /// The raw grants-file entry, **not** intersected with `plugin.requested`, as at launch
    /// (`docs/plugin-api/capabilities.md`). A restart uses [`intersect_for_restart`] instead.
    pub granted: BTreeSet<Capability>,
    pub fingerprint: Fingerprint,
}

impl Desired {
    /// What to keep for the next tick after starting this plugin: always the raw `granted`, even
    /// when the process got the narrower [`intersect_for_restart`] set. Recording that set would
    /// read as a `Regrant` on every tick for ever.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            fingerprint: self.fingerprint,
            granted: self.granted.clone(),
            version: self.plugin.manifest.version.clone(),
        }
    }
}

/// Every plugin this profile would run if Cordial launched now, keyed by id: discovered, has
/// code, enabled, and granted at least one capability (see the module doc).
///
/// Reads a few small files per plugin, fine once a second but not on every request, which is why
/// the reconciler polls on its own timer.
pub fn desired_state(system_root: &Path, user_root: &Path, profile_dir: &Path) -> BTreeMap<String, Desired> {
    let mut found: Vec<Plugin> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for p in manifest::discover(system_root) {
        seen.insert(p.manifest.id.clone());
        found.push(p);
    }
    for p in manifest::discover(user_root) {
        if seen.insert(p.manifest.id.clone()) {
            found.push(p);
        }
    }

    let approved = grants::load(&grants::path_in(profile_dir));
    let mut out = BTreeMap::new();
    for plugin in found {
        let id = plugin.manifest.id.clone();
        // Data-only plugins have no process to manage. Their flags and overlay are read at each
        // launch with no capability check (ADR-021); hot-reloading those is outside ADR-038.
        if !plugin.has_code() {
            continue;
        }
        if !enablement::is_enabled(profile_dir, &id) {
            continue;
        }
        let granted = approved.get(&id).cloned().unwrap_or_default();
        if granted.is_empty() {
            continue;
        }
        let fingerprint = fingerprint_of(&plugin);
        out.insert(id, Desired { plugin, granted, fingerprint });
    }
    out
}

/// What ought to happen to one plugin, between one reconcile tick and the
/// next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Not running and now wanted: a fresh install, switched on, or granted its first capability.
    Start,
    /// Running and no longer wanted: uninstalled, switched off, or its last capability revoked.
    Stop,
    /// Running and still wanted, but `plugin.json` or the entry module changed. The versions are
    /// only for the log line.
    Restart { from_version: Option<String>, to_version: Option<String> },
    /// Only the profile's grant differs. Nothing to do: `plugin_host::refresh_grant` already
    /// applies it, and this lets a caller log that it was seen.
    Regrant,
}

/// Compare what is running (`previous`) with what ought to be (`desired`), keyed by plugin id. An
/// id with no difference is absent from the result.
pub fn diff(previous: &BTreeMap<String, Snapshot>, desired: &BTreeMap<String, Desired>) -> BTreeMap<String, Change> {
    let mut out = BTreeMap::new();
    for (id, want) in desired {
        match previous.get(id) {
            None => {
                out.insert(id.clone(), Change::Start);
            }
            Some(had) if had.fingerprint != want.fingerprint => {
                out.insert(
                    id.clone(),
                    Change::Restart {
                        from_version: had.version.clone(),
                        to_version: want.plugin.manifest.version.clone(),
                    },
                );
            }
            Some(had) if had.granted != want.granted => {
                out.insert(id.clone(), Change::Regrant);
            }
            Some(_) => {}
        }
    }
    for id in previous.keys() {
        if !desired.contains_key(id) {
            out.insert(id.clone(), Change::Stop);
        }
    }
    out
}

/// What a hot-swapped plugin may use once its replacement starts: the profile's grant, narrowed
/// to what the **new** manifest requests.
///
/// Elsewhere the grants file is not intersected with the manifest, which is safe while the files
/// are the ones the user approved. Once they change, an update that drops a capability must not
/// keep what the old version earned
/// ([ADR-038](../../../docs/adr/ADR-038-plugin-hot-swap.md)).
pub fn intersect_for_restart(
    profile_granted: &BTreeSet<Capability>,
    new_manifest_requested: &BTreeSet<Capability>,
) -> BTreeSet<Capability> {
    profile_granted.intersection(new_manifest_requested).cloned().collect()
}

/// Why a plugin this profile wants running could not be started, and so must not be started again
/// until something changes. A failed spawn is still "wanted and not running", so without this
/// [`diff`] would retry it on every tick for ever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    /// No interpreter on this machine. Lifts when one appears, and not
    /// before -- which the caller checks by looking for it, not by retrying
    /// the spawn to find out.
    RuntimeMissing,
    /// A failure the same files cannot get past: an `entry` that is not a
    /// usable path. Lifts only when the plugin's own files or grant change.
    Permanent,
    /// A spawn error that may pass by itself (out of descriptors, out of
    /// processes), or a plugin that crashed. Retried with a growing wait rather
    /// than every tick.
    Transient,
    /// Not a failure: it ran and ended without an error, so it has done what it was for. Lifts
    /// only when the plugin's own files or grant change.
    Finished,
    /// Not a failure: an update asks for nothing this profile has granted. Lifts only when the
    /// grant or the files change.
    ///
    /// Without this record the next tick would read it as a plain `Start` and hand over the raw
    /// grants-file entry, exactly what ADR-038 says an update must not inherit.
    NeedsApproval,
}

/// The health line (a tooltip in Settings) for an update awaiting approval: it names the
/// permissions `requested` by the new manifest and not `granted`.
pub fn approval_message(requested: &BTreeSet<Capability>, granted: &BTreeSet<Capability>) -> String {
    let missing: Vec<&str> = requested.difference(granted).map(|c| c.name()).collect();
    if missing.is_empty() {
        format!("{}: it now declares no permissions", crate::health::NEEDS_APPROVAL)
    } else {
        format!("{}: {}", crate::health::NEEDS_APPROVAL, missing.join(", "))
    }
}

/// A failed start, remembered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    kind: BlockKind,
    fingerprint: Fingerprint,
    granted: BTreeSet<Capability>,
    failures: u32,
    retry_at: std::time::Instant,
}

impl Blocked {
    /// Record a failure of `kind` against `want`. Consecutive transient failures on unchanged
    /// files and grant count up and lengthen the wait; anything else starts again, so an edit or
    /// re-grant gets a prompt retry.
    pub fn record(kind: BlockKind, previous: Option<&Blocked>, want: &Desired, now: std::time::Instant) -> Blocked {
        Self::record_running(kind, previous, &want.snapshot(), now)
    }

    /// [`Blocked::record`] for a plugin that did start and has ended by itself.
    pub fn record_running(
        kind: BlockKind,
        previous: Option<&Blocked>,
        want: &Snapshot,
        now: std::time::Instant,
    ) -> Blocked {
        let same_state = previous.is_some_and(|p| p.fingerprint == want.fingerprint && p.granted == want.granted);
        let failures = match previous {
            Some(p) if same_state && kind == BlockKind::Transient && p.kind == BlockKind::Transient => p.failures + 1,
            _ => 1,
        };
        Blocked {
            kind,
            fingerprint: want.fingerprint,
            granted: want.granted.clone(),
            failures,
            retry_at: now + Self::backoff(failures),
        }
    }

    /// Two seconds, then four, doubling to about a minute.
    pub fn backoff(failures: u32) -> std::time::Duration {
        std::time::Duration::from_secs(1u64 << failures.clamp(1, 6))
    }

    pub fn kind(&self) -> &BlockKind {
        &self.kind
    }

    /// How long a [`BlockKind::Transient`] failure will wait before the next
    /// attempt, for the log line.
    pub fn wait(&self) -> std::time::Duration {
        Self::backoff(self.failures)
    }

    /// Whether the plugin's files are no longer the ones this was recorded against.
    pub fn files_changed(&self, want: &Desired) -> bool {
        self.fingerprint != want.fingerprint
    }

    /// Whether `want` deserves another attempt now. A changed fingerprint or grant always does.
    /// `runtime_present` is a closure, asked only for [`BlockKind::RuntimeMissing`].
    pub fn allows_retry(
        &self,
        want: &Desired,
        runtime_present: impl FnOnce() -> bool,
        now: std::time::Instant,
    ) -> bool {
        if self.files_changed(want) || self.granted != want.granted {
            return true;
        }
        match self.kind {
            BlockKind::RuntimeMissing => runtime_present(),
            BlockKind::Permanent | BlockKind::NeedsApproval | BlockKind::Finished => false,
            BlockKind::Transient => now >= self.retry_at,
        }
    }
}

#[cfg(test)]
mod tests;

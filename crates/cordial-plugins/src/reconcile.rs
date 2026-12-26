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
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write_plugin(root: &Path, id: &str, extra: &str, entry_body: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            format!(r#"{{"id":"{id}","entry":"main.ts","capabilities":["log"]{extra}}}"#),
        )
        .unwrap();
        std::fs::write(dir.join("main.ts"), entry_body).unwrap();
    }

    fn scratch(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = crate::scratch(name);
        let system = root.join("system");
        let user = root.join("user");
        let profile = root.join("profile");
        std::fs::create_dir_all(&system).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&profile).unwrap();
        (system, user, profile)
    }

    #[test]
    fn a_plugin_with_no_grant_is_absent_from_the_desired_set() {
        let (system, user, profile) = scratch("no-grant");
        write_plugin(&user, "quiet", "", "");
        let desired = desired_state(&system, &user, &profile);
        assert!(!desired.contains_key("quiet"));
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn a_plugin_disabled_in_settings_is_absent_even_when_granted() {
        let (system, user, profile) = scratch("disabled");
        write_plugin(&user, "off-switch", "", "");
        std::fs::write(enablement::path_in(&profile), r#"{"off-switch": false}"#).unwrap();
        std::fs::write(grants::path_in(&profile), r#"{"off-switch":["log"]}"#).unwrap();
        let desired = desired_state(&system, &user, &profile);
        assert!(!desired.contains_key("off-switch"));
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn a_data_only_plugin_never_appears_in_the_desired_set() {
        let (system, user, profile) = scratch("data-only");
        let dir = user.join("texture-pack");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.json"), r#"{"id":"texture-pack"}"#).unwrap();
        std::fs::write(grants::path_in(&profile), r#"{"texture-pack":["log"]}"#).unwrap();
        let desired = desired_state(&system, &user, &profile);
        assert!(!desired.contains_key("texture-pack"));
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn a_granted_enabled_plugin_with_code_is_desired() {
        let (system, user, profile) = scratch("desired");
        write_plugin(&user, "hello", "", "console.error('x')");
        std::fs::write(grants::path_in(&profile), r#"{"hello":["log"]}"#).unwrap();
        let desired = desired_state(&system, &user, &profile);
        assert!(desired.contains_key("hello"));
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn a_user_plugin_shadowed_by_a_built_in_id_is_not_desired_twice() {
        let (system, user, profile) = scratch("shadow");
        write_plugin(&system, "dup", "", "// built-in");
        write_plugin(&user, "dup", r#","name":"impostor""#, "// user copy");
        std::fs::write(grants::path_in(&profile), r#"{"dup":["log"]}"#).unwrap();
        let desired = desired_state(&system, &user, &profile);
        assert_eq!(desired.len(), 1);
        // The built-in copy wins; its manifest has no `name` field.
        assert_eq!(desired["dup"].plugin.manifest.name, "");
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn editing_the_entry_module_changes_the_fingerprint_even_with_the_same_manifest() {
        let (system, user, profile) = scratch("entry-edit");
        write_plugin(&user, "p", "", "console.error(1)");
        std::fs::write(grants::path_in(&profile), r#"{"p":["log"]}"#).unwrap();
        let before = desired_state(&system, &user, &profile)["p"].fingerprint;
        write_plugin(&user, "p", "", "console.error(2)");
        let after = desired_state(&system, &user, &profile)["p"].fingerprint;
        assert_ne!(before, after);
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    #[test]
    fn an_untouched_plugin_has_a_stable_fingerprint_across_two_reads() {
        let (system, user, profile) = scratch("stable");
        write_plugin(&user, "p", "", "console.error(1)");
        std::fs::write(grants::path_in(&profile), r#"{"p":["log"]}"#).unwrap();
        let a = desired_state(&system, &user, &profile)["p"].fingerprint;
        let b = desired_state(&system, &user, &profile)["p"].fingerprint;
        assert_eq!(a, b);
        let _ = std::fs::remove_dir_all(system.parent().unwrap());
    }

    /// `diff` only compares fingerprints for equality, so these need not be real digests.
    fn fp(seed: u8) -> Fingerprint {
        Fingerprint([seed; 32])
    }

    fn snap(seed: u8, granted: &[Capability], version: Option<&str>) -> Snapshot {
        Snapshot {
            fingerprint: fp(seed),
            granted: granted.iter().copied().collect(),
            version: version.map(str::to_string),
        }
    }

    fn desired(dir: &Path, seed: u8, granted: &[Capability], version: Option<&str>) -> Desired {
        let mut manifest_json = r#"{"id":"p","entry":"main.ts","capabilities":["log"]"#.to_string();
        if let Some(v) = version {
            manifest_json.push_str(&format!(r#","version":"{v}""#));
        }
        manifest_json.push('}');
        let plugin = manifest::parse(&manifest_json, dir).unwrap();
        Desired { plugin, granted: granted.iter().copied().collect(), fingerprint: fp(seed) }
    }

    #[test]
    fn a_plugin_absent_from_previous_starts() {
        let dir = PathBuf::from("/plugins/p");
        let previous = BTreeMap::new();
        let mut want = BTreeMap::new();
        want.insert("p".to_string(), desired(&dir, 1, &[Capability::Log], None));
        let changes = diff(&previous, &want);
        assert_eq!(changes.get("p"), Some(&Change::Start));
    }

    #[test]
    fn a_plugin_absent_from_desired_stops() {
        let mut previous = BTreeMap::new();
        previous.insert("p".to_string(), snap(1, &[Capability::Log], None));
        let desired = BTreeMap::new();
        let changes = diff(&previous, &desired);
        assert_eq!(changes.get("p"), Some(&Change::Stop));
    }

    #[test]
    fn a_changed_fingerprint_with_a_version_bump_restarts_and_names_both_versions() {
        let dir = PathBuf::from("/plugins/p");
        let mut previous = BTreeMap::new();
        previous.insert("p".to_string(), snap(1, &[Capability::Log], Some("1.0.0")));
        let mut want = BTreeMap::new();
        want.insert("p".to_string(), desired(&dir, 2, &[Capability::Log], Some("1.1.0")));
        let changes = diff(&previous, &want);
        assert_eq!(
            changes.get("p"),
            Some(&Change::Restart { from_version: Some("1.0.0".to_string()), to_version: Some("1.1.0".to_string()) })
        );
    }

    #[test]
    fn a_changed_fingerprint_with_no_version_restarts_and_names_neither() {
        let dir = PathBuf::from("/plugins/p");
        let mut previous = BTreeMap::new();
        previous.insert("p".to_string(), snap(1, &[Capability::Log], None));
        let mut want = BTreeMap::new();
        want.insert("p".to_string(), desired(&dir, 2, &[Capability::Log], None));
        let changes = diff(&previous, &want);
        assert_eq!(changes.get("p"), Some(&Change::Restart { from_version: None, to_version: None }));
    }

    #[test]
    fn an_unchanged_fingerprint_with_a_changed_grant_set_regrants_without_restarting() {
        let dir = PathBuf::from("/plugins/p");
        let mut previous = BTreeMap::new();
        previous.insert("p".to_string(), snap(1, &[Capability::Log], None));
        let mut want = BTreeMap::new();
        want.insert("p".to_string(), desired(&dir, 1, &[Capability::Log, Capability::FlagsRead], None));
        let changes = diff(&previous, &want);
        assert_eq!(changes.get("p"), Some(&Change::Regrant));
    }

    #[test]
    fn nothing_changed_produces_no_entry_at_all() {
        let dir = PathBuf::from("/plugins/p");
        let mut previous = BTreeMap::new();
        previous.insert("p".to_string(), snap(1, &[Capability::Log], Some("1.0.0")));
        let mut want = BTreeMap::new();
        want.insert("p".to_string(), desired(&dir, 1, &[Capability::Log], Some("1.0.0")));
        let changes = diff(&previous, &want);
        assert!(changes.is_empty());
    }

    #[test]
    fn restart_intersects_the_profiles_grant_with_the_new_manifests_request() {
        // ADR-038's case: version 1 was granted flags.write, version 2 only requests log, and the
        // restarted process must not get it.
        let profile_granted: BTreeSet<Capability> = [Capability::Log, Capability::FlagsWrite].into_iter().collect();
        let new_requested: BTreeSet<Capability> = [Capability::Log].into_iter().collect();
        let effective = intersect_for_restart(&profile_granted, &new_requested);
        assert_eq!(effective, [Capability::Log].into_iter().collect());
    }

    #[test]
    fn restart_never_grants_what_the_profile_never_approved() {
        // The other half: version 2 asks for a capability nobody approved at
        // all. Requesting it is not the same as holding it.
        let profile_granted: BTreeSet<Capability> = [Capability::Log].into_iter().collect();
        let new_requested: BTreeSet<Capability> = [Capability::Log, Capability::UrlOpen].into_iter().collect();
        let effective = intersect_for_restart(&profile_granted, &new_requested);
        assert_eq!(effective, [Capability::Log].into_iter().collect());
    }

    fn desired_for(user: &Path, profile: &Path) -> Desired {
        desired_state(&user.join("nowhere"), user, profile).remove("quiet").expect("granted and enabled")
    }

    fn blocked_fixture(name: &str) -> (Desired, PathBuf, PathBuf) {
        let (system, user, profile) = scratch(name);
        write_plugin(&user, "quiet", "", "// v1\n");
        std::fs::write(grants::path_in(&profile), r#"{"quiet":["log"]}"#).unwrap();
        let want = desired_for(&user, &profile);
        drop(system);
        (want, user, profile)
    }

    #[test]
    fn a_missing_runtime_blocks_until_it_appears_and_not_before() {
        let (want, user, _p) = blocked_fixture("blocked-runtime");
        let now = std::time::Instant::now();
        let b = Blocked::record(BlockKind::RuntimeMissing, None, &want, now);
        let later = now + std::time::Duration::from_secs(3600);
        assert!(!b.allows_retry(&want, || false, later), "an hour later, still no Deno, still blocked");
        assert!(b.allows_retry(&want, || true, now), "Deno appeared");
        let _ = std::fs::remove_dir_all(user.parent().unwrap());
    }

    #[test]
    fn the_runtime_is_only_looked_for_when_that_is_what_the_plugin_waits_on() {
        let (want, user, _p) = blocked_fixture("blocked-lookup");
        let now = std::time::Instant::now();
        for kind in [BlockKind::Permanent, BlockKind::Transient, BlockKind::NeedsApproval] {
            let b = Blocked::record(kind, None, &want, now);
            let _ = b.allows_retry(&want, || panic!("a filesystem lookup nothing asked for"), now);
        }
        let _ = std::fs::remove_dir_all(user.parent().unwrap());
    }

    #[test]
    fn a_permanent_failure_lifts_only_when_the_plugin_or_its_grant_changes() {
        let (want, user, profile) = blocked_fixture("blocked-permanent");
        let now = std::time::Instant::now();
        let b = Blocked::record(BlockKind::Permanent, None, &want, now);
        let much_later = now + std::time::Duration::from_secs(86_400);
        assert!(!b.allows_retry(&want, || true, much_later));

        std::fs::write(user.join("quiet").join("main.ts"), "// v2\n").unwrap();
        let edited = desired_for(&user, &profile);
        assert!(b.allows_retry(&edited, || true, now), "edited files are a different plugin");

        std::fs::write(grants::path_in(&profile), r#"{"quiet":["log","notify.send"]}"#).unwrap();
        let regranted = desired_for(&user, &profile);
        assert!(b.allows_retry(&regranted, || true, now), "a new grant is a different plugin");
        let _ = std::fs::remove_dir_all(user.parent().unwrap());
    }

    #[test]
    fn an_update_waiting_for_approval_lifts_only_on_new_files_or_a_new_grant() {
        let (want, user, profile) = blocked_fixture("blocked-approval");
        let now = std::time::Instant::now();
        let b = Blocked::record(BlockKind::NeedsApproval, None, &want, now);
        let much_later = now + std::time::Duration::from_secs(86_400);
        assert!(!b.allows_retry(&want, || true, much_later), "time does not approve anything");

        std::fs::write(user.join("quiet").join("main.ts"), "// v2\n").unwrap();
        assert!(b.allows_retry(&desired_for(&user, &profile), || true, now));

        std::fs::write(grants::path_in(&profile), r#"{"quiet":["log","notify.send"]}"#).unwrap();
        assert!(b.allows_retry(&desired_for(&user, &profile), || true, now));
        let _ = std::fs::remove_dir_all(user.parent().unwrap());
    }

    #[test]
    fn the_approval_message_names_what_the_profile_has_not_granted() {
        let requested = BTreeSet::from([Capability::Log, Capability::UrlOpen, Capability::NotifySend]);
        let granted = BTreeSet::from([Capability::Log]);
        assert_eq!(approval_message(&requested, &granted), "Update needs approval: notify.send, url.open");
        assert_eq!(
            approval_message(&BTreeSet::new(), &granted),
            "Update needs approval: it now declares no permissions"
        );
    }

    #[test]
    fn a_transient_failure_waits_longer_each_time_and_starts_over_when_the_plugin_changes() {
        let (want, user, profile) = blocked_fixture("blocked-transient");
        let t0 = std::time::Instant::now();
        let first = Blocked::record(BlockKind::Transient, None, &want, t0);
        assert!(!first.allows_retry(&want, || true, t0 + std::time::Duration::from_secs(1)));
        assert!(first.allows_retry(&want, || true, t0 + std::time::Duration::from_secs(2)));

        let second = Blocked::record(BlockKind::Transient, Some(&first), &want, t0);
        assert!(!second.allows_retry(&want, || true, t0 + std::time::Duration::from_secs(3)));
        assert!(second.allows_retry(&want, || true, t0 + std::time::Duration::from_secs(4)));

        // Capped, so a plugin does not go a whole session without trying.
        let mut b = first;
        for _ in 0..20 {
            b = Blocked::record(BlockKind::Transient, Some(&b), &want, t0);
        }
        assert_eq!(b.wait(), std::time::Duration::from_secs(64));

        std::fs::write(user.join("quiet").join("main.ts"), "// v2\n").unwrap();
        let edited = desired_for(&user, &profile);
        let reset = Blocked::record(BlockKind::Transient, Some(&b), &edited, t0);
        assert_eq!(reset.wait(), std::time::Duration::from_secs(2));
        let _ = std::fs::remove_dir_all(user.parent().unwrap());
    }
}

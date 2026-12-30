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

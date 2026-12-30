use super::*;
use crate::registry::Index;

/// id, version, requested capabilities, dependencies. The url and hash are derived, and
/// nothing here looks at them.
type Published<'a> = (&'a str, &'a str, &'a [&'a str], &'a [(&'a str, &'a str)]);

fn index(entries: &[Published<'_>]) -> Index {
    let mut plugins = Vec::new();
    for (n, (id, version, caps, deps)) in entries.iter().enumerate() {
        let caps = caps.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(",");
        let deps = deps.iter().map(|(d, r)| format!("\"{d}\":\"{r}\"")).collect::<Vec<_>>().join(",");
        plugins.push(format!(
            r#"{{"id":"{id}","version":"{version}","capabilities":[{caps}],
                    "dependencies":{{{deps}}},
                    "url":"https://x.invalid/{id}-{version}.tar.zst",
                    "hash":"sha256:{:064x}"}}"#,
            n + 1
        ));
    }
    Index::parse_unverified(&format!(r#"{{"format":1,"plugins":[{}]}}"#, plugins.join(","))).unwrap()
}

fn want(id: &str, req: &str) -> Vec<Dependency> {
    vec![Dependency::new(id, req).unwrap()]
}

fn ids(plan: &Plan<'_>) -> Vec<String> {
    plan.steps.iter().map(|e| e.id.clone()).collect()
}

fn granting(pairs: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<Capability>> {
    pairs
        .iter()
        .map(|(id, caps)| (id.to_string(), caps.iter().map(|c| Capability::parse(c).unwrap()).collect()))
        .collect()
}

#[test]
fn a_dependency_is_installed_before_the_plugin_that_needs_it() {
    // Which is also the order they have to start in: a subscriber whose
    // declarer has not started yet is refused at subscribe time (ADR-006).
    let i = index(&[("app", "1.0.0", &[], &[("lib", "^1.0.0")]), ("lib", "1.2.0", &[], &[])]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    assert_eq!(ids(&p), ["lib", "app"]);
}

#[test]
fn a_missing_dependency_is_named_rather_than_skipped() {
    let i = index(&[("app", "1.0.0", &[], &[("lib", "^1.0.0")])]);
    let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
    assert_eq!(e, Refusal::Missing { id: "lib".into(), needed_by: Some("app".into()) }, "{e}");
}

#[test]
fn an_unsatisfiable_constraint_is_refused_with_what_was_on_offer() {
    let i = index(&[("app", "1.0.0", &[], &[("lib", "^2.0.0")]), ("lib", "1.2.0", &[], &[])]);
    let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
    match e {
        Refusal::Unsatisfiable { id, available, .. } => {
            assert_eq!(id, "lib");
            assert_eq!(available, [Version::new(1, 2, 0)]);
        }
        other => panic!("expected an unsatisfiable constraint, got {other}"),
    }
}

#[test]
fn two_dependents_wanting_incompatible_versions_are_refused_not_installed_twice() {
    // A plugin lives at `plugins/<id>/`, so there is one copy of it and
    // exactly one version can win. Choosing one silently would leave the
    // other dependent running against a version it said it could not use.
    let i = index(&[
        ("app", "1.0.0", &[], &[("one", "^1.0.0"), ("two", "^1.0.0")]),
        ("one", "1.0.0", &[], &[("lib", "^1.0.0")]),
        ("two", "1.0.0", &[], &[("lib", "^2.0.0")]),
        ("lib", "1.0.0", &[], &[]),
        ("lib", "2.0.0", &[], &[]),
    ]);
    let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
    assert!(matches!(e, Refusal::Unsatisfiable { ref id, .. } if id == "lib"), "{e}");
}

#[test]
fn a_cycle_is_refused_and_the_loop_is_named() {
    let i = index(&[("a", "1.0.0", &[], &[("b", "^1.0.0")]), ("b", "1.0.0", &[], &[("a", "^1.0.0")])]);
    let e = resolve(&i, &want("a", "^1.0.0")).unwrap_err();
    match e {
        Refusal::Cycle { path } => {
            assert!(path.contains(&"a".to_string()) && path.contains(&"b".to_string()));
        }
        other => panic!("expected a cycle, got {other}"),
    }
}

#[test]
fn a_plugin_depending_on_itself_is_a_cycle_rather_than_a_hang() {
    let i = index(&[("a", "1.0.0", &[], &[("a", "^1.0.0")])]);
    assert!(matches!(resolve(&i, &want("a", "^1.0.0")), Err(Refusal::Cycle { .. })));
}

#[test]
fn a_dependency_cannot_smuggle_in_a_capability_the_user_did_not_grant() {
    // Approving a plugin that wants `log` must not end with one holding `assets.override`.
    let i = index(&[
        ("app", "1.0.0", &["log"], &[("sneaky", "^1.0.0")]),
        ("sneaky", "1.0.0", &["assets.override"], &[]),
    ]);
    let granted = granting(&[("app", &["log"])]);
    let e = plan(&i, &want("app", "^1.0.0"), &granted).unwrap_err();
    assert_eq!(
        e,
        Refusal::Ungranted {
            id: "sneaky".into(),
            missing: vec![Capability::AssetsOverride],
            pulled_in_by: Some("app".into()),
        },
        "{e}"
    );
    // And it installs once that capability is granted to it by name.
    let granted = granting(&[("app", &["log"]), ("sneaky", &["assets.override"])]);
    assert_eq!(ids(&plan(&i, &want("app", "^1.0.0"), &granted).unwrap()), ["sneaky", "app"]);
}

#[test]
fn resolution_without_grants_still_reports_the_whole_plan() {
    // Because a user cannot approve a plan they have not been shown, and
    // the plan is what resolution produces.
    let i = index(&[
        ("app", "1.0.0", &["log"], &[("sneaky", "^1.0.0")]),
        ("sneaky", "1.0.0", &["assets.override"], &[]),
    ]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    assert_eq!(ids(&p), ["sneaky", "app"]);
    assert!(p.capabilities()["sneaky"].contains(&Capability::AssetsOverride));
    assert!(p.refuse_ungranted(&granting(&[("app", &["log"])])).is_err());
}

#[test]
fn what_is_already_installed_is_not_downloaded_again_but_still_starts_first() {
    let i = index(&[("app", "1.0.0", &[], &[("lib", "^1.0.0")]), ("lib", "1.2.0", &[], &[])]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    let installed: BTreeMap<String, Version> = [("lib".to_string(), Version::new(1, 2, 0))].into_iter().collect();
    assert_eq!(p.pending(&installed).iter().map(|e| e.id.clone()).collect::<Vec<_>>(), ["app"]);
    assert_eq!(ids(&p), ["lib", "app"], "the start order still contains it");
}

#[test]
fn an_installed_version_the_plan_did_not_choose_is_still_pending() {
    // Keeping a newer copy quietly would mean the plan that ran is not the
    // plan the user approved.
    let i = index(&[("lib", "1.0.0", &[], &[])]);
    let p = resolve(&i, &want("lib", "=1.0.0")).unwrap();
    let installed: BTreeMap<String, Version> = [("lib".to_string(), Version::new(2, 0, 0))].into_iter().collect();
    assert_eq!(p.pending(&installed).len(), 1);
}

#[test]
fn a_dependency_of_a_rejected_version_is_not_installed() {
    // `a` 1.1.0 is chosen first and needs `b`; `c` then holds `a` at 1.0.0,
    // which does not.
    let i = index(&[
        ("app", "1.0.0", &[], &[("a", "^1.0.0"), ("c", "^1.0.0")]),
        ("a", "1.0.0", &[], &[]),
        ("a", "1.1.0", &[], &[("b", "^1.0.0")]),
        ("b", "1.0.0", &[], &[]),
        ("c", "1.0.0", &[], &[("a", "=1.0.0")]),
    ]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    assert_eq!(ids(&p), ["a", "c", "app"]);
}

#[test]
fn a_requirement_of_a_rejected_version_does_not_refuse_the_install() {
    // As above, but nothing published satisfies what `a` 1.1.0 asks of `b`.
    let i = index(&[
        ("app", "1.0.0", &[], &[("a", "^1.0.0"), ("c", "^1.0.0")]),
        ("a", "1.0.0", &[], &[]),
        ("a", "1.1.0", &[], &[("b", "^2.0.0")]),
        ("b", "1.0.0", &[], &[]),
        ("c", "1.0.0", &[], &[("a", "=1.0.0")]),
    ]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    assert_eq!(ids(&p), ["a", "c", "app"]);
    assert_eq!(p.steps[0].version, Version::new(1, 0, 0));
}

#[test]
fn a_later_conflict_goes_back_to_an_older_version_of_an_earlier_choice() {
    // `lib` 2.0.0 is out because of `two`, so `one` has to be the version
    // that can use 1.0.0.
    let i = index(&[
        ("app", "1.0.0", &[], &[("one", "^1.0.0"), ("two", "^1.0.0")]),
        ("one", "1.0.0", &[], &[("lib", "^1.0.0")]),
        ("one", "1.1.0", &[], &[("lib", "^2.0.0")]),
        ("two", "1.0.0", &[], &[("lib", "^1.0.0")]),
        ("lib", "1.0.0", &[], &[]),
        ("lib", "2.0.0", &[], &[]),
    ]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    let steps: Vec<String> = p.steps.iter().map(|e| format!("{} {}", e.id, e.version)).collect();
    assert_eq!(steps, ["lib 1.0.0", "one 1.0.0", "two 1.0.0", "app 1.0.0"]);
}

#[test]
fn an_index_built_to_be_slow_is_refused_rather_than_searched_for_ever() {
    // Twenty plugins of ten versions each, and then one that cannot be had:
    // every combination would be 10^20 tries.
    let names: Vec<String> = (0..20).map(|n| format!("p{n:02}")).collect();
    let versions: Vec<String> = (0..10).map(|n| format!("1.{n}.0")).collect();
    let mut deps: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "^1.0.0")).collect();
    deps.push(("zz", "^2.0.0"));
    let mut entries: Vec<Published<'_>> = vec![("app", "1.0.0", &[], &deps), ("zz", "1.0.0", &[], &[])];
    for name in &names {
        entries.extend(versions.iter().map(|v| (name.as_str(), v.as_str(), &[][..], &[][..])));
    }
    let i = index(&entries);
    let e = resolve(&i, &want("app", "^1.0.0")).unwrap_err();
    assert!(matches!(e, Refusal::Unsatisfiable { ref id, .. } if id == "zz"), "{e}");
}

#[test]
fn a_diamond_resolves_to_one_shared_copy() {
    // ADR-006 is explicit that a dependency is "resolved once, shared, not
    // restarted per dependent"; the plan has to say the same.
    let i = index(&[
        ("app", "1.0.0", &[], &[("one", "^1.0.0"), ("two", "^1.0.0")]),
        ("one", "1.0.0", &[], &[("lib", "^1.0.0")]),
        ("two", "1.0.0", &[], &[("lib", "^1.2.0")]),
        ("lib", "1.0.0", &[], &[]),
        ("lib", "1.4.0", &[], &[]),
    ]);
    let p = resolve(&i, &want("app", "^1.0.0")).unwrap();
    assert_eq!(ids(&p), ["lib", "one", "two", "app"]);
    assert_eq!(p.steps[0].version, Version::new(1, 4, 0));
}

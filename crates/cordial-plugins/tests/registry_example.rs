//! Holds `plugins/index.example.json`, the description of the format people will copy, to what it
//! documents: it must parse, resolve and agree with the shipped manifests.

use cordial_plugins::manifest::{self, Dependency};
use cordial_plugins::registry::Index;
use cordial_plugins::resolve;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

fn plugins_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

fn example() -> Index {
    let text = std::fs::read_to_string(plugins_dir().join("index.example.json"))
        .expect("the example index should be in plugins/");
    Index::parse_unverified(&text).expect("the example index should parse")
}

#[test]
fn the_example_index_agrees_with_the_plugins_that_ship_here() {
    // A manifest that drifts from its index entry would otherwise surface at install time, as a
    // `ManifestMismatch`.
    let index = example();
    for plugin in manifest::discover(&plugins_dir()) {
        let Some(published) = index.entries.iter().find(|e| e.id == plugin.manifest.id) else {
            continue;
        };
        assert_eq!(
            plugin.version.as_ref(),
            Some(&published.version),
            "{} declares a different version than the example index publishes",
            plugin.manifest.id
        );
        assert_eq!(
            plugin.requested, published.capabilities,
            "{} requests different capabilities than the example index publishes",
            plugin.manifest.id
        );
        assert_eq!(
            plugin.dependencies, published.dependencies,
            "{} declares different dependencies than the example index publishes",
            plugin.manifest.id
        );
    }
}

#[test]
fn the_example_index_resolves_a_dependency_into_an_install_order() {
    let index = example();
    let wanted = vec![Dependency::new("flag-profiles", "^0.3.0").unwrap()];
    let plan = resolve::resolve(&index, &wanted).unwrap();
    let order: Vec<&str> = plan.steps.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        order,
        ["flag-inspector", "flag-profiles"],
        "a dependency installs, and starts, before the plugin that needs it"
    );
}

#[test]
fn resolving_the_example_refuses_an_install_the_user_has_not_approved() {
    // `flag-profiles` depends on `flag-inspector`, which asks for `flags.read`
    // and `log`. Approving the first must not silently approve the second.
    let index = example();
    let wanted = vec![Dependency::new("flag-profiles", "^0.3.0").unwrap()];
    let mut granted: BTreeMap<String, BTreeSet<_>> = BTreeMap::new();
    granted.insert(
        "flag-profiles".into(),
        index.entries.iter().find(|e| e.id == "flag-profiles").unwrap().capabilities.clone(),
    );

    let e = resolve::plan(&index, &wanted, &granted).unwrap_err();
    let message = e.to_string();
    assert!(
        message.contains("flag-inspector") && message.contains("flag-profiles"),
        "the refusal should say which plugin pulled the other in: {message}"
    );
}

use super::*;

fn dir() -> PathBuf {
    PathBuf::from("/plugins/example")
}

#[test]
fn a_manifest_parses_and_requests_capabilities() {
    let p = parse(r#"{"id":"fps","name":"FPS","entry":"main.ts","capabilities":["flags.read","log"]}"#, &dir())
        .unwrap();
    assert_eq!(p.manifest.id, "fps");
    assert!(p.requested.contains(&Capability::FlagsRead));
    assert!(p.requested.contains(&Capability::Log));
}

#[test]
fn a_preview_is_a_file_of_the_plugins_own_on_a_page_that_exists() {
    let with = |file: &str, description: &str, preferences: &str| {
        parse(
            &format!(
                r#"{{"id":"p","entry":"m.ts","preferences":[{preferences}],
                        "preview":{{"file":"{file}","description":"{description}"}}}}"#
            ),
            &dir(),
        )
    };
    let field = r#"{"key":"k","type":"bool","title":"K"}"#;
    let fine = with("art/card.svg", "A card", field).unwrap();
    assert_eq!(fine.preview_path(), Some(Ok(dir().join("art/card.svg"))));
    for file in ["../card.svg", "/etc/passwd", "art/../../card.svg"] {
        assert!(with(file, "A card", field).unwrap_err().contains("inside the plugin directory"));
    }
    assert!(with("card.svg", "A card", "").unwrap_err().contains("no preferences"));
    assert!(with("card.svg", " ", field).unwrap_err().contains("description"));
}

#[test]
fn an_unknown_capability_is_refused_rather_than_skipped() {
    // Skipping would let a plugin built for a newer Cordial appear to
    // install and then misbehave.
    let e =
        parse(r#"{"id":"x","entry":"m.ts","capabilities":["flags.read","process.spawn"]}"#, &dir()).unwrap_err();
    assert!(e.contains("process.spawn"), "{e}");
}

#[test]
fn an_entry_cannot_escape_the_plugin_directory() {
    for bad in ["../../../etc/shadow", "/etc/shadow", "sub/../../out.ts"] {
        let p = parse(
            &format!(r#"{{"id":"x","entry":{},"capabilities":[]}}"#, serde_json::to_string(bad).unwrap()),
            &dir(),
        )
        .unwrap();
        assert!(p.entry_path().is_err(), "{bad} should have been refused");
    }
}

/// The folder holding the entry is bound into the sandbox, so neither a linked folder nor `.`,
/// whose parent is the folder of every plugin, may move it.
#[test]
fn an_entry_cannot_move_the_folder_the_sandbox_shows() {
    let root = std::env::temp_dir().join(format!("cordial-entry-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("p");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(root.join("main.ts"), "").unwrap();
    std::os::unix::fs::symlink(&root, dir.join("out")).unwrap();
    std::os::unix::fs::symlink("src", dir.join("in")).unwrap();
    // The plugin's own folder may be a link, which is how one is tested unpackaged.
    std::os::unix::fs::symlink(&dir, root.join("linked")).unwrap();
    for dir in [dir, root.join("linked")] {
        let entry = |e: &str| parse(&format!(r#"{{"id":"x","entry":"{e}"}}"#), &dir).unwrap().entry_path();
        for bad in ["out/main.ts", "."] {
            assert!(entry(bad).is_err(), "{bad} should have been refused");
        }
        for good in ["main.ts", "src/main.ts", "in/main.ts"] {
            assert_eq!(entry(good).unwrap(), dir.join(good));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_normal_entry_resolves_inside_the_directory() {
    let p = parse(r#"{"id":"x","entry":"src/main.ts","capabilities":[]}"#, &dir()).unwrap();
    assert_eq!(p.entry_path().unwrap(), dir().join("src/main.ts"));
}

#[test]
fn ids_are_restricted_to_boring_characters() {
    assert!(parse(r#"{"id":"../evil","entry":"m.ts"}"#, &dir()).is_err());
    assert!(parse(r#"{"id":"","entry":"m.ts"}"#, &dir()).is_err());
    assert!(parse(r#"{"id":"ok-name_1","entry":"m.ts"}"#, &dir()).is_ok());
}

#[test]
fn an_id_can_never_be_a_path() {
    // `settings.rs` joins an id onto a profile directory, so this check is
    // load-bearing beyond tidiness: every one of these would escape the
    // plugin's own namespace if it were ever accepted as an id.
    for bad in ["..", ".", "../other", "a/b", "/etc", "a.b", ""] {
        assert!(!is_valid_id(bad), "{bad:?} must not be a usable plugin id");
    }
    assert!(is_valid_id("flag-inspector"));
    assert!(is_valid_id("ok-name_1"));
}

#[test]
fn capabilities_may_be_omitted_entirely() {
    let p = parse(r#"{"id":"quiet","entry":"m.ts"}"#, &dir()).unwrap();
    assert!(p.requested.is_empty());
}

#[test]
fn a_duplicate_plugin_id_across_directories_is_refused_not_merged() {
    // A second directory claiming an id would inherit the first's event types and grants.
    let root = std::env::temp_dir().join("cordial-manifest-duplicate-id-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("aaa-first")).unwrap();
    std::fs::create_dir_all(root.join("zzz-second")).unwrap();
    std::fs::write(
        root.join("aaa-first/plugin.json"),
        r#"{"id":"flag-manager","entry":"main.ts","capabilities":["log"]}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("zzz-second/plugin.json"),
        r#"{"id":"flag-manager","entry":"main.ts","capabilities":["flags.write"]}"#,
    )
    .unwrap();

    let found = discover(&root);
    assert_eq!(found.len(), 1, "the duplicate must be skipped, not merged or duplicated");
    // Sorted directory order means "aaa-first" is discovered before
    // "zzz-second", so its request set (log only) is the one that wins.
    assert!(found[0].requested.contains(&Capability::Log));
    assert!(!found[0].requested.contains(&Capability::FlagsWrite));

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_version_and_dependencies_parse() {
    let p = parse(
        r#"{"id":"a","entry":"m.ts","version":"1.2.3",
                "dependencies":{"b":"^1.0.0","c":"=2.0.0"}}"#,
        &dir(),
    )
    .unwrap();
    assert_eq!(p.version.unwrap(), Version::new(1, 2, 3));
    assert_eq!(p.dependencies.len(), 2);
    assert_eq!(p.dependencies[0].id, "b");
    assert!(p.dependencies[0].req.matches(&Version::new(1, 4, 0)));
    assert!(!p.dependencies[0].req.matches(&Version::new(2, 0, 0)));
    assert!(p.dependencies[1].req.matches(&Version::new(2, 0, 0)));
    assert!(!p.dependencies[1].req.matches(&Version::new(2, 0, 1)));
}

#[test]
fn a_bare_version_requirement_is_refused_rather_than_guessed() {
    // npm and Cargo read a bare version differently, so an author must be told.
    let e = parse(r#"{"id":"a","entry":"m.ts","dependencies":{"b":"1.2.0"}}"#, &dir()).unwrap_err();
    assert!(e.contains("=1.2.0") && e.contains("^1.2.0"), "{e}");
}

#[test]
fn a_requirement_language_larger_than_two_operators_is_refused() {
    for bad in [">=1.0.0", "~1.2.0", "*", "^1.2", "^1.0.0, <2.0.0", "latest"] {
        let text = format!(
            r#"{{"id":"a","entry":"m.ts","dependencies":{{"b":{}}}}}"#,
            serde_json::to_string(bad).unwrap()
        );
        assert!(parse(&text, &dir()).is_err(), "{bad:?} should not be a requirement");
    }
}

#[test]
fn a_dependency_id_is_held_to_the_same_rules_as_a_plugin_id() {
    // A dependency id becomes a directory name at install time, by way of
    // the index. Checking it here means the resolver never carries a
    // string that `plugin_root().join(id)` could not safely take.
    assert!(parse(r#"{"id":"a","entry":"m.ts","dependencies":{"../evil":"^1.0.0"}}"#, &dir()).is_err());
}

#[test]
fn a_plugin_without_a_version_still_loads() {
    // Refusing these would make every plugin installed before versions vanish.
    let p = parse(r#"{"id":"old","entry":"m.ts"}"#, &dir()).unwrap();
    assert!(p.version.is_none());
    assert!(p.dependencies.is_empty());
}

#[test]
fn a_staging_directory_is_not_discovered_as_a_plugin() {
    // Without the dot filter an interrupted install is a loadable plugin with a truncated
    // entry module.
    let root = std::env::temp_dir().join("cordial-manifest-staging-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".half-written-1234")).unwrap();
    std::fs::create_dir_all(root.join("real")).unwrap();
    std::fs::write(
        root.join(".half-written-1234/plugin.json"),
        r#"{"id":"half-written","entry":"main.ts","capabilities":["log"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("real/plugin.json"), r#"{"id":"real","entry":"main.ts","capabilities":["log"]}"#)
        .unwrap();

    let found = discover(&root);
    assert_eq!(found.len(), 1, "only the finished plugin should be found");
    assert_eq!(found[0].manifest.id, "real");

    std::fs::remove_dir_all(&root).unwrap();
}

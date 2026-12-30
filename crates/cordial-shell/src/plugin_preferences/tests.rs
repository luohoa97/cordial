use super::*;

/// Belongs to no real plugin, on purpose, so the renderer is not fitted to
/// one.
fn fabricated() -> Vec<Declaration> {
    serde_json::from_value(serde_json::json!([
        {"key": "loud", "type": "bool", "title": "Be loud", "default": true},
        {"key": "level", "type": "int", "title": "Level", "default": 3,
         "minimum": 1, "maximum": 10, "step": 2, "group": "Tuning"},
        {"key": "mode", "type": "choice", "title": "Mode", "default": "slow",
         "group": "Tuning",
         "options": [{"value": "slow", "label": "Slow"}, {"value": "fast", "label": "Fast"}]},
        {"key": "note", "type": "text", "title": "Note", "description": "Free text."}
    ]))
    .expect("the fabricated schema should parse")
}

fn plugin_with(preferences: serde_json::Value) -> Plugin {
    let manifest = serde_json::json!({
        "id": "fabricated",
        "name": "Fabricated",
        "entry": "main.ts",
        "capabilities": ["log"],
        "preferences": preferences,
    });
    cordial_plugins::manifest::parse(&manifest.to_string(), Path::new("/plugins/fabricated"))
        .expect("the fabricated manifest should parse")
}

fn live(fields: &[Declaration]) -> Rc<Live> {
    Rc::new(Live {
        fields: fields.to_vec(),
        values: RefCell::default(),
        groups: RefCell::default(),
        preview: None,
        samples: BTreeMap::new(),
        due: Cell::new(false),
    })
}

#[test]
fn the_line_over_a_page_is_cordials_and_names_the_ways_out() {
    let quiet = whose_page("tidy", &BTreeSet::from([Capability::SettingsRead]));
    assert_eq!(quiet, "These settings belong to the plugin “tidy”, not to Cordial. Never enter a password here.");
    let loud = whose_page("tidy", &BTreeSet::from([Capability::PresenceSet]));
    assert!(loud.starts_with(&quiet) && loud.ends_with("out through your Discord status."), "{loud}");
}

/// The first widget of type `T` under `from` that `wanted` accepts.
fn find<T: IsA<gtk::Widget>>(from: &impl IsA<gtk::Widget>, wanted: &dyn Fn(&T) -> bool) -> Option<T> {
    let from = from.as_ref();
    if let Some(found) = from.downcast_ref::<T>().filter(|w| wanted(w)) {
        return Some(found.clone());
    }
    std::iter::successors(from.first_child(), |c| c.next_sibling()).find_map(|c| find(&c, wanted))
}

/// The page of `tests/fixtures/page`, used as a person would. With
/// `CORDIAL_PAGE_SHOT` set it is also written there as a PNG.
#[test]
#[ignore = "needs a display; run alone with --ignored"]
fn a_whole_page_follows_its_answers_and_keeps_them() {
    adw::init().unwrap();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/page");
    let text = std::fs::read_to_string(folder.join("plugin.json")).unwrap();
    let plugin = cordial_plugins::manifest::parse(&text, &folder).unwrap();
    let dir = std::env::temp_dir().join(format!("cordial-page-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    grants::set(&grants::path_in(&dir), "page-demo", Capability::PresenceSet, true).unwrap();
    let saved = || preferences::Store::new(&dir).effective_for("page-demo", &plugin.manifest.preferences).unwrap();

    let window = adw::Window::builder().default_width(700).default_height(900).build();
    let dialog = adw::PreferencesDialog::new();
    dialog.set_content_width(640);
    dialog.set_content_height(860);
    window.set_content(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
    window.present();
    dialog.present(Some(&window));
    push(&dialog, &plugin, Some(&dir));
    let wait = |ms: u64| {
        let done = Rc::new(Cell::new(false));
        let flag = done.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || flag.set(true));
        while !done.get() {
            glib::MainContext::default().iteration(true);
        }
    };
    wait(600);

    let banner = find::<adw::Banner>(&dialog, &|_| true).expect("the line saying whose page this is");
    assert!(banner.is_revealed() && banner.title().contains("page-demo"), "{}", banner.title());
    assert!(banner.title().contains("Discord status"), "{}", banner.title());

    let picture = find::<gtk::Picture>(&dialog, &|p| p.alternative_text().is_some()).expect("the preview");
    let before = picture.paintable().expect("a drawn preview");
    let scale = find::<gtk::Scale>(&dialog, &|_| true).expect("the slider");
    scale.set_value(44.0);
    assert_eq!(saved()["size"], 44);
    wait(300);
    assert_ne!(picture.paintable(), Some(before), "the preview was not redrawn");

    let note = find::<adw::EntryRow>(&dialog, &|r| r.title() == "Note").unwrap();
    let switch = find::<adw::SwitchRow>(&dialog, &|_| true).unwrap();
    assert!(note.is_visible());
    switch.set_active(false);
    assert!(!note.is_visible() && switch.is_visible());
    switch.set_active(true);
    assert!(note.is_visible());

    let list = find::<adw::ExpanderRow>(&dialog, &|_| true).unwrap();
    list.set_expanded(true);
    let add = find::<adw::EntryRow>(&list, &|_| true).unwrap();
    for (typed, now) in [("Resting", 3), ("Resting", 3), ("  ", 3)] {
        add.set_text(typed);
        add.emit_by_name::<()>("apply", &[]);
        assert_eq!(saved()["words"].as_array().unwrap().len(), now, "after {typed:?}");
        assert_eq!(add.has_css_class("error"), typed != "Resting" || add.text() == "Resting");
    }
    let gone = |b: &gtk::Button| b.tooltip_text().is_some_and(|t| t == "Remove Playing");
    find::<gtk::Button>(&list, &gone).unwrap().emit_clicked();
    assert_eq!(saved()["words"], serde_json::json!(["Building", "Resting"]));
    assert!(find::<gtk::Button>(&list, &gone).is_none());

    wait(300);
    if let Some(to) = std::env::var_os("CORDIAL_PAGE_SHOT") {
        let shot = gtk::Snapshot::new();
        let (w, h) = (window.width(), window.height());
        gtk::WidgetPaintable::new(Some(&window)).snapshot(&shot, w as f64, h as f64);
        let texture = window.renderer().unwrap().render_texture(shot.to_node().unwrap(), None);
        texture.save_to_png(to).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The drawing comes from memory and is drawn into a box Cordial chose.
#[test]
#[ignore = "needs a display; run alone with --ignored"]
fn a_preview_reaches_no_file_and_has_a_fixed_size() {
    adw::init().unwrap();
    let middle = |body: &str| {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
                     width="90000" height="90000" viewBox="0 0 10 10">
                     <rect width="10" height="10" fill="#00ff00"/>{body}</svg>"##
        );
        let drawn = render(&svg).expect("drawn");
        assert!(drawn.width() <= PREVIEW_BOX.0 && drawn.height() <= PREVIEW_BOX.1);
        let (w, h) = (drawn.width() as usize, drawn.height() as usize);
        let mut pixels = vec![0; w * h * 4];
        drawn.download(&mut pixels, w * 4);
        let at = (h / 2 * w + w / 2) * 4;
        [pixels[at], pixels[at + 1], pixels[at + 2]]
    };
    let red = std::env::temp_dir().join(format!("cordial-page-red-{}.svg", std::process::id()));
    std::fs::write(
        &red,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##,
    )
    .unwrap();
    // The same picture inside the file is drawn, so this would see it.
    assert_eq!(middle(r##"<rect width="10" height="10" fill="#ff0000"/>"##), [0, 0, 255]);
    for address in [format!("file://{}", red.display()), red.display().to_string()] {
        let image = format!(r#"<image width="10" height="10" href="{address}" xlink:href="{address}"/>"#);
        assert_eq!(middle(&image), [0, 255, 0], "{address} was read");
    }
    std::fs::remove_file(&red).unwrap();
    assert!(render("not a picture").is_none());
}

/// A save that fails puts the switch back and stops. The directory is made
/// writable after ten flips, or a regression hangs here instead of failing.
#[test]
#[ignore = "needs a display; run alone with --ignored"]
fn a_switch_that_cannot_be_saved_goes_back_and_stops_there() {
    use std::os::unix::fs::PermissionsExt;

    adw::init().unwrap();
    let fields = plugin_with(serde_json::to_value(fabricated()).unwrap()).manifest.preferences;
    let dir = std::env::temp_dir().join(format!("cordial-prefs-readonly-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let chmod = |dir: &Path, mode| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    chmod(&dir, 0o500);

    let loud = fields.iter().find(|f| f.key == "loud").unwrap();
    let store = preferences::Store::new(&dir);
    let row = build_row(loud, &serde_json::json!(true), &store, "fabricated", &live(&fields));
    let row = row.downcast::<adw::SwitchRow>().unwrap();
    let flips = std::rc::Rc::new(std::cell::Cell::new(0));
    row.connect_active_notify({
        let (flips, dir) = (flips.clone(), dir.clone());
        move |_| {
            flips.set(flips.get() + 1);
            if flips.get() == 10 {
                chmod(&dir, 0o700);
            }
        }
    });

    row.set_active(false);
    assert_eq!(flips.get(), 2, "the press and the revert, and nothing after them");
    assert!(row.is_active(), "the switch must rest where the file says");

    chmod(&dir, 0o700);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Builds the real widgets for every field shape, so each arm of
/// `build_row` runs once. Ignored because it needs a display: `cargo test
/// -p cordial-shell -- --ignored`.
#[test]
#[ignore = "needs a display; run with --ignored"]
fn every_field_shape_actually_builds_a_widget() {
    if adw::init().is_err() {
        eprintln!("no display; nothing was verified");
        return;
    }
    let window = adw::PreferencesDialog::new();
    let plugin = plugin_with(serde_json::to_value(fabricated()).unwrap());
    let dir = std::env::temp_dir().join(format!("cordial-prefs-render-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Once with nothing saved, so every row takes its declared default.
    let page = build_page(&window, &plugin, Some(&dir));
    assert!(page.is::<adw::PreferencesPage>());

    // Again with answers saved, which reads values back from the store into
    // widgets, including the combo's index mapping.
    let store = preferences::Store::new(&dir);
    let fields = &plugin.manifest.preferences;
    store.set("fabricated", fields, "mode", serde_json::json!("fast")).unwrap();
    store.set("fabricated", fields, "level", serde_json::json!(9)).unwrap();
    store.set("fabricated", fields, "note", serde_json::json!("typed")).unwrap();
    let page = build_page(&window, &plugin, Some(&dir));
    assert!(page.is::<adw::PreferencesPage>());

    // And the no-profile arm, which must produce an explanation rather
    // than controls that could not keep anything.
    let page = build_page(&window, &plugin, None);
    assert!(page.is::<adw::PreferencesPage>());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plugin_declaring_nothing_gets_no_gear() {
    // The signal the whole affordance rests on. No declaration, no page,
    // no button — rather than a button that opens an empty page.
    assert!(!has_page(&plugin_with(serde_json::json!([]))));
}

#[test]
fn a_plugin_declaring_a_field_gets_one() {
    assert!(has_page(&plugin_with(serde_json::json!([
        {"key": "loud", "type": "bool", "title": "Be loud"}
    ]))));
}

#[test]
fn the_manifest_carries_the_declaration_through_parsing_intact() {
    // A field the manifest dropped would be a silently missing row.
    let plugin = plugin_with(serde_json::to_value(fabricated()).unwrap());
    let declared = &plugin.manifest.preferences;
    assert_eq!(declared.len(), 4);
    assert_eq!(declared[1].group.as_deref(), Some("Tuning"));
    assert_eq!(declared[1].field.bounds(), Some((1, 10)));
}

#[test]
fn a_manifest_declaring_something_unrenderable_does_not_load_at_all() {
    // The property that keeps the schema and this file in step: the page
    // can draw every shape the manifest can express, because a manifest
    // that expresses anything else is refused before it reaches here.
    let refused = cordial_plugins::manifest::parse(
        &serde_json::json!({
            "id": "fabricated", "entry": "main.ts",
            "preferences": [{"key": "k", "type": "colour", "title": "Colour"}]
        })
        .to_string(),
        Path::new("/plugins/fabricated"),
    );
    assert!(refused.is_err(), "an undrawable field type should refuse the plugin");
}

#[test]
fn groups_come_out_in_declaration_order_with_the_ungrouped_first() {
    // What `build_page` iterates. Kept as a test of the ordering rule
    // rather than of the widgets, because the widgets need a GTK main
    // thread and the rule is the part that could silently change.
    let fields = fabricated();
    let mut order: Vec<Option<&str>> = Vec::new();
    for field in &fields {
        let key = field.group.as_deref();
        if !order.contains(&key) {
            order.push(key);
        }
    }
    assert_eq!(order, vec![None, Some("Tuning")]);
}

/// Whether a label under `from` reads `text`. One given markup it cannot
/// parse does not.
fn shows(from: &impl IsA<gtk::Widget>, text: &str) -> bool {
    let from = from.as_ref();
    from.downcast_ref::<gtk::Label>().is_some_and(|l| l.text() == text)
        || std::iter::successors(from.first_child(), |c| c.next_sibling()).any(|c| shows(&c, text))
}

#[test]
#[ignore = "needs a display; run alone with --ignored"]
fn a_plugins_own_text_is_shown_as_written() {
    adw::init().unwrap();
    let written = ["Loud & clear", "R&D", "The monitor's \"Join\" <server>"];
    let plugin = plugin_with(serde_json::json!([
        {"key": "loud", "type": "bool", "title": written[0], "default": true,
         "group": written[1], "description": written[2]}
    ]));
    let dir = std::env::temp_dir().join(format!("cordial-prefs-text-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let page = build_page(&adw::PreferencesDialog::new(), &plugin, Some(&dir));
    for text in written {
        assert!(shows(&page, text), "{text:?} is not on the page");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

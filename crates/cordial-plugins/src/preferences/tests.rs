use super::*;

/// A schema belonging to no real plugin, so the code cannot grow to fit one.
fn fabricated() -> Vec<Declaration> {
    serde_json::from_value(serde_json::json!([
        {"key": "loud", "type": "bool", "title": "Be loud", "default": true},
        {"key": "level", "type": "int", "title": "Level", "default": 3,
         "minimum": 1, "maximum": 10, "group": "Tuning"},
        {"key": "mode", "type": "choice", "title": "Mode", "default": "slow",
         "options": [{"value": "slow", "label": "Slow"}, {"value": "fast", "label": "Fast"}]},
        {"key": "note", "type": "text", "title": "Note", "default": ""}
    ]))
    .expect("the fabricated schema should parse")
}

fn scratch(tag: &str) -> Store {
    Store::new(crate::scratch(tag))
}

fn quietly(fields: &[Declaration], saved: &serde_json::Value) -> BTreeMap<String, serde_json::Value> {
    effective(fields, saved, &mut |_| {})
}

#[test]
fn the_four_field_shapes_parse_from_a_manifests_json() {
    let fields = fabricated();
    assert_eq!(fields.len(), 4);
    assert!(check_all(&fields).is_ok());
    assert_eq!(fields[0].field.type_name(), "bool");
    assert_eq!(fields[1].field.type_name(), "int");
    assert_eq!(fields[2].field.type_name(), "choice");
    assert_eq!(fields[3].field.type_name(), "text");
    assert_eq!(fields[1].group.as_deref(), Some("Tuning"));
}

#[test]
fn a_plugin_that_declares_nothing_has_no_page() {
    // The whole signal the gear is drawn from. An empty list must be a
    // valid manifest and must mean "no page", not "an empty page".
    assert!(check_all(&[]).is_ok());
    assert!(quietly(&[], &serde_json::json!({"stale": 1})).is_empty());
}

#[test]
fn every_declared_key_comes_back_even_when_nothing_is_saved() {
    // What the declaration buys a plugin author: no `?? default` anywhere
    // in their code, because the document is always complete.
    let fields = fabricated();
    let values = quietly(&fields, &serde_json::json!({}));
    assert_eq!(values["loud"], serde_json::json!(true));
    assert_eq!(values["level"], serde_json::json!(3));
    assert_eq!(values["mode"], serde_json::json!("slow"));
    assert_eq!(values["note"], serde_json::json!(""));
}

#[test]
fn a_saved_answer_wins_over_the_declared_default() {
    let fields = fabricated();
    let values = quietly(&fields, &serde_json::json!({"level": 9, "mode": "fast"}));
    assert_eq!(values["level"], serde_json::json!(9));
    assert_eq!(values["mode"], serde_json::json!("fast"));
    assert_eq!(values["loud"], serde_json::json!(true), "untouched keys keep their default");
}

#[test]
fn a_saved_answer_that_no_longer_fits_falls_back_and_says_so() {
    // A narrowed range or renamed option: the value is not handed over and the fallback is
    // not silent.
    let fields = fabricated();
    let mut said = Vec::new();
    let values = effective(&fields, &serde_json::json!({"level": 99, "mode": "instant"}), &mut |line| {
        said.push(line.to_string())
    });
    assert_eq!(values["level"], serde_json::json!(3));
    assert_eq!(values["mode"], serde_json::json!("slow"));
    assert_eq!(said.len(), 2, "both fallbacks should be reported: {said:?}");
    assert!(said.iter().any(|l| l.contains("level")), "{said:?}");
}

#[test]
fn a_value_of_the_wrong_type_is_not_coerced() {
    // `true` is not 1 and "3" is not 3. The plugin is entitled to the type
    // it declared, and a coercion here is a surprise on the other side of
    // the pipe.
    let fields = fabricated();
    let values = quietly(&fields, &serde_json::json!({"level": "9", "loud": 1}));
    assert_eq!(values["level"], serde_json::json!(3));
    assert_eq!(values["loud"], serde_json::json!(true));
}

#[test]
fn a_preview_falls_back_and_fills_samples_without_letting_an_answer_add_markup() {
    let samples = BTreeMap::from([("who".to_string(), "Ann".to_string())]);
    let shown = |answer: &str| {
        let values = BTreeMap::from([("a".to_string(), serde_json::json!(answer))]);
        fill("<t>{{a|none}}</t>", &values, &samples)
    };
    assert_eq!(shown(""), "<t>none</t>");
    assert_eq!(shown("by {who}"), "<t>by Ann</t>");
    assert_eq!(shown("by {whom}"), "<t>none</t>");
    assert_eq!(shown("<{who}> { x"), "<t>&lt;Ann&gt; { x</t>");
    // Without samples, braces are the answer's own.
    let values = BTreeMap::from([("a".to_string(), serde_json::json!("{who}"))]);
    assert_eq!(fill("{{a}} {{b|x}}", &values, &BTreeMap::new()), "{who} {{b|x}}");
}

#[test]
fn keys_nothing_declares_are_dropped() {
    let fields = fabricated();
    let values = quietly(&fields, &serde_json::json!({"removed": "yesterday"}));
    assert!(!values.contains_key("removed"), "{values:?}");
}

#[test]
fn a_default_outside_its_own_range_is_refused() {
    let bad: Vec<Declaration> = serde_json::from_value(serde_json::json!([
        {"key": "level", "type": "int", "title": "Level", "default": 50,
         "minimum": 1, "maximum": 10}
    ]))
    .unwrap();
    let why = check_all(&bad).unwrap_err();
    assert!(why.contains("outside its own range"), "{why}");
}

#[test]
fn a_choice_defaulting_to_something_it_does_not_offer_is_refused() {
    let bad: Vec<Declaration> = serde_json::from_value(serde_json::json!([
        {"key": "mode", "type": "choice", "title": "Mode", "default": "warp",
         "options": [{"value": "slow", "label": "Slow"}]}
    ]))
    .unwrap();
    assert!(check_all(&bad).is_err());
}

#[test]
fn a_choice_with_no_options_is_refused() {
    let bad: Vec<Declaration> = serde_json::from_value(serde_json::json!([
        {"key": "mode", "type": "choice", "title": "Mode", "default": "", "options": []}
    ]))
    .unwrap();
    assert!(check_all(&bad).is_err());
}

#[test]
fn a_duplicate_key_is_refused_rather_than_letting_one_row_shadow_another() {
    let bad: Vec<Declaration> = serde_json::from_value(serde_json::json!([
        {"key": "loud", "type": "bool", "title": "One"},
        {"key": "loud", "type": "bool", "title": "Two"}
    ]))
    .unwrap();
    let why = check_all(&bad).unwrap_err();
    assert!(why.contains("declared twice"), "{why}");
}

#[test]
fn a_title_that_could_draw_outside_its_own_row_is_refused() {
    // The plugin author's words are shown in Cordial's window. A newline
    // in a title overlaps the row beneath it, and a row that can draw
    // outside itself is the start of the thing ADR-020 is about.
    for title in ["", "two\nlines", "bell\u{7}"] {
        let bad: Vec<Declaration> = serde_json::from_value(serde_json::json!([
            {"key": "k", "type": "bool", "title": title}
        ]))
        .unwrap();
        assert!(check_all(&bad).is_err(), "{title:?} should not be a usable title");
    }
}

#[test]
fn markup_in_a_title_is_accepted_and_must_therefore_be_drawn_literally() {
    // Markup is ordinary text an author may write, so `plugin_preferences.rs` is what must
    // stop libadwaita parsing it as Pango. If this is ever "fixed" by refusing markup here,
    // check that guard first.
    let fields: Vec<Declaration> = serde_json::from_value(serde_json::json!([
        {"key": "k", "type": "bool",
         "title": "<b>Bold</b> & <span size='xx-large'>huge</span>",
         "description": "<i>also not italic</i>"}
    ]))
    .unwrap();
    assert!(check_all(&fields).is_ok());
}

#[test]
fn a_key_that_is_not_boring_is_refused() {
    for key in ["", "has space", "a/b", "..", "e\u{301}"] {
        assert!(!is_valid_key(key), "{key:?} should not be a usable preference key");
    }
    assert!(is_valid_key("frame_cap-2"));
}

#[test]
fn more_fields_than_a_page_can_be_read_as_is_refused() {
    let many: Vec<Declaration> = (0..=MAX_FIELDS)
        .map(|i| Declaration {
            key: format!("k{i}"),
            title: format!("Field {i}"),
            description: String::new(),
            group: None,
            show_when: None,
            field: Field::Bool { default: false },
        })
        .collect();
    assert!(check_all(&many).is_err());
    assert!(check_all(&many[..MAX_FIELDS]).is_ok());
}

#[test]
fn an_unbounded_integer_still_has_a_range_the_renderer_can_use() {
    // The renderer must never have to invent a bound of its own, or two
    // call sites will invent different ones.
    let f = Field::Int { default: 0, minimum: None, maximum: None, step: None, slider: false };
    let (lo, hi) = f.bounds().unwrap();
    assert!(lo < 0 && hi > 0);
    let narrow = Field::Int { default: 5, minimum: Some(1), maximum: Some(10), step: None, slider: false };
    assert_eq!(narrow.bounds(), Some((1, 10)));
    assert!(Field::Bool { default: false }.bounds().is_none());
}

#[test]
fn one_answer_saves_without_disturbing_the_others() {
    // The read-modify-write property. A whole-document replace here would
    // discard every other answer the moment a switch was flipped.
    let store = scratch("set-one");
    let fields = fabricated();
    store.set("example", &fields, "level", serde_json::json!(7)).unwrap();
    store.set("example", &fields, "mode", serde_json::json!("fast")).unwrap();
    let values = store.effective_for("example", &fields).unwrap();
    assert_eq!(values["level"], serde_json::json!(7));
    assert_eq!(values["mode"], serde_json::json!("fast"));
}

#[test]
fn a_value_the_declaration_refuses_never_reaches_the_file() {
    let store = scratch("refuse");
    let fields = fabricated();
    store.set("example", &fields, "level", serde_json::json!(4)).unwrap();
    assert!(store.set("example", &fields, "level", serde_json::json!(99)).is_err());
    assert!(store.set("example", &fields, "level", serde_json::json!("nine")).is_err());
    assert!(store.set("example", &fields, "nonesuch", serde_json::json!(1)).is_err());
    assert_eq!(store.effective_for("example", &fields).unwrap()["level"], serde_json::json!(4));
}

#[test]
fn preferences_land_beside_settings_and_not_in_it() {
    // The two-writers problem this file exists to avoid. `settings.json`
    // is replaced wholesale by the plugin; if the user's answers lived
    // there they would be gone the first time the plugin saved anything.
    let store = scratch("layout");
    let path = store.path_for("example").unwrap();
    assert_eq!(path, store.profile_dir().join("plugins/example/preferences.json"));

    let settings = crate::settings::Store::new(store.profile_dir());
    store.set("example", &fabricated(), "level", serde_json::json!(7)).unwrap();
    settings.write("example", &serde_json::json!({"scratch": "state"})).unwrap();
    assert_ne!(path, settings.path_for("example").unwrap());
    assert_eq!(
        store.effective_for("example", &fabricated()).unwrap()["level"],
        serde_json::json!(7),
        "a plugin replacing its own settings must not touch the user's answers"
    );
}

#[test]
fn an_id_that_is_a_path_is_refused_rather_than_sanitised() {
    let store = scratch("escape");
    for bad in ["..", "../../etc", "a/b", "/etc/passwd", ".", ""] {
        assert!(store.path_for(bad).is_err(), "{bad:?} should not resolve to a path");
    }
}

#[test]
fn resetting_returns_the_page_to_its_declared_defaults() {
    let store = scratch("reset");
    let fields = fabricated();
    store.set("example", &fields, "level", serde_json::json!(9)).unwrap();
    store.reset("example").unwrap();
    assert_eq!(store.effective_for("example", &fields).unwrap()["level"], serde_json::json!(3));
    // Twice, because a reset with nothing saved is the ordinary state of a
    // page a user opens and closes.
    assert!(store.reset("example").is_ok());
}

#[test]
fn a_plugin_reading_its_preferences_gets_a_complete_document() {
    let store = scratch("serve");
    let fields = fabricated();
    store.set("example", &fields, "mode", serde_json::json!("fast")).unwrap();
    let req = crate::protocol::Request { id: 1, method: "preferences.get".into(), params: serde_json::json!({}) };
    match serve(Some(&store), &fields, "example", &req) {
        crate::protocol::Response::Ok { result, .. } => {
            assert_eq!(result["mode"], "fast");
            assert_eq!(result["level"], 3, "an unset field still arrives: {result}");
        }
        other => panic!("expected the answers, got {other:?}"),
    }
}

#[test]
fn there_is_no_way_for_a_plugin_to_write_a_preference() {
    // The claim ADR-020 rests on, expressed as a test rather than as a
    // sentence in a doc comment: no method here writes, so a plugin
    // cannot set an answer and have the page show it back as the user's.
    let store = scratch("read-only");
    let fields = fabricated();
    for method in ["preferences.set", "preferences.write", "preferences.put"] {
        let req = crate::protocol::Request {
            id: 1,
            method: method.into(),
            params: serde_json::json!({"key": "level", "value": 9}),
        };
        let res = serve(Some(&store), &fields, "example", &req);
        assert!(matches!(res, crate::protocol::Response::Error { .. }), "{method} should not exist, got {res:?}");
    }
    assert_eq!(store.effective_for("example", &fields).unwrap()["level"], serde_json::json!(3));
    assert_eq!(crate::protocol::required_capability("preferences.set"), None);
}

#[test]
fn reading_preferences_without_a_profile_fails_loudly() {
    let req = crate::protocol::Request { id: 1, method: "preferences.get".into(), params: serde_json::json!({}) };
    match serve(None, &fabricated(), "example", &req) {
        crate::protocol::Response::Error { message, .. } => {
            assert!(message.contains("profile"), "{message}")
        }
        other => panic!("expected an explicit failure, got {other:?}"),
    }
}

fn refused(preferences: serde_json::Value) -> String {
    check_all(&serde_json::from_value::<Vec<Declaration>>(preferences).unwrap()).unwrap_err()
}

#[test]
fn a_slider_without_both_ends_is_refused() {
    let slider = |extra: serde_json::Value| {
        let mut field = serde_json::json!({"key": "k", "type": "int", "title": "K", "slider": true, "default": 5});
        field.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::json!([field])
    };
    assert!(refused(slider(serde_json::json!({"minimum": 1}))).contains("slider"));
    let fine: Vec<Declaration> =
        serde_json::from_value(slider(serde_json::json!({"minimum": 1, "maximum": 9}))).unwrap();
    assert!(check_all(&fine).is_ok());
}

#[test]
fn a_list_takes_a_few_short_lines_and_no_two_alike() {
    let list = Field::List { default: vec![] };
    assert!(list.accepts(&serde_json::json!([])));
    assert!(list.accepts(&serde_json::json!(["one", "two"])));
    for bad in [
        serde_json::json!("one"),
        serde_json::json!([1]),
        serde_json::json!([""]),
        serde_json::json!(["one", "one"]),
        serde_json::json!(["two\nlines"]),
        serde_json::json!((0..=MAX_ITEMS).map(|i| i.to_string()).collect::<Vec<_>>()),
    ] {
        assert!(!list.accepts(&bad), "{bad}");
    }
    assert!(refused(serde_json::json!([{"key": "k", "type": "list", "title": "K", "default": ["a", "a"]}]))
        .contains("no two the same"));
}

fn conditional() -> Vec<Declaration> {
    serde_json::from_value(serde_json::json!([
        {"key": "on", "type": "bool", "title": "On", "default": true},
        {"key": "mode", "type": "choice", "title": "Mode", "default": "a",
         "show-when": {"key": "on", "is": true},
         "options": [{"value": "a", "label": "A"}, {"value": "b", "label": "B"}]},
        {"key": "note", "type": "text", "title": "Note", "show-when": {"key": "mode", "is": "b"}}
    ]))
    .unwrap()
}

#[test]
fn a_row_is_shown_only_while_the_row_it_waits_for_is_shown_and_has_the_answer() {
    let fields = conditional();
    assert!(check_all(&fields).is_ok());
    let page = |saved: serde_json::Value| -> Vec<String> {
        shown(&fields, &quietly(&fields, &saved)).into_iter().map(String::from).collect()
    };
    assert_eq!(page(serde_json::json!({})), ["mode", "on"]);
    assert_eq!(page(serde_json::json!({"mode": "b"})), ["mode", "note", "on"]);
    // `mode` still holds "b", and is hidden itself.
    assert_eq!(page(serde_json::json!({"mode": "b", "on": false})), ["on"]);
    // The plugin is handed the answer whether or not its row shows.
    assert_eq!(quietly(&fields, &serde_json::json!({"mode": "b", "on": false}))["mode"], "b");
}

#[test]
fn a_condition_that_could_never_be_met_is_refused() {
    let with = |when: serde_json::Value| {
        serde_json::json!([
            {"key": "on", "type": "bool", "title": "On"},
            {"key": "a", "type": "text", "title": "A", "show-when": when},
            {"key": "later", "type": "bool", "title": "Later"}
        ])
    };
    for (when, why) in [
        (serde_json::json!({"key": "nonesuch", "is": true}), "no earlier"),
        (serde_json::json!({"key": "a", "is": "x"}), "no earlier"),
        (serde_json::json!({"key": "later", "is": true}), "no earlier"),
        (serde_json::json!({"key": "on", "is": "yes"}), "never be"),
    ] {
        let said = refused(with(when));
        assert!(said.contains(why), "{said}");
    }
}

#[test]
fn a_preview_is_filled_with_answers_that_cannot_add_to_the_drawing() {
    let values: BTreeMap<String, serde_json::Value> = serde_json::from_value(serde_json::json!({
        "on": true, "size": 7, "names": ["a", "b"], "note": "\"/><script/>{{size}}\u{7}"
    }))
    .unwrap();
    assert_eq!(
        fill("<g opacity=\"{{on}}\" r=\"{{ size }}\">{{names}}</g>", &values, &BTreeMap::new()),
        "<g opacity=\"1\" r=\"7\">a, b</g>"
    );
    assert_eq!(
        fill("<t a=\"{{note}}\"/>", &values, &BTreeMap::new()),
        "<t a=\"&quot;/&gt;&lt;script/&gt;{{size}}\"/>"
    );
    for as_written in ["{{typo}} {{", "}} {{ {{"] {
        assert_eq!(fill(as_written, &values, &BTreeMap::new()), as_written);
    }
}

#[test]
fn a_key_the_plugin_has_stopped_declaring_is_dropped_on_the_next_write() {
    let store = scratch("prune");
    let fields = fabricated();
    store.set("example", &fields, "level", serde_json::json!(7)).unwrap();

    let narrowed = &fields[..2];
    store.set("example", narrowed, "level", serde_json::json!(8)).unwrap();
    let saved = store.read("example").unwrap();
    assert!(saved.get("mode").is_none(), "{saved}");
    assert_eq!(saved["level"], serde_json::json!(8));
}

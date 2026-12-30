use super::*;

/// A directory with `flags.json` and `flags-off.json` holding what is given.
fn pair(used: &str, off: &str) -> (PathBuf, PathBuf) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nth = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cordial-flagsoff-{}-{nth}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let flags = dir.join("flags.json");
    std::fs::write(&flags, used).unwrap();
    std::fs::write(off_path(&flags), off).unwrap();
    (dir, flags)
}

#[test]
fn switching_moves_one_flag_between_the_two_files() {
    let (dir, flags) = pair(r#"{"FFlagA": "True", "FIntB": "1"}"#, "{}");
    switch(&flags, "FFlagA", false).unwrap();
    assert_eq!(read(&flags).unwrap(), parse(r#"{"FIntB": "1"}"#).unwrap());
    assert_eq!(read(&off_path(&flags)).unwrap(), parse(r#"{"FFlagA": "True"}"#).unwrap());

    switch(&flags, "FFlagA", true).unwrap();
    assert_eq!(read(&flags).unwrap(), parse(r#"{"FFlagA": "True", "FIntB": "1"}"#).unwrap());
    assert!(read(&off_path(&flags)).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

/// The second of the two writes fails, because a directory is where its temporary goes.
#[test]
fn a_failure_between_the_two_writes_loses_nothing() {
    let (dir, flags) = pair(r#"{"FFlagA": "True"}"#, "{}");
    std::fs::create_dir(dir.join("flags.json.new")).unwrap();
    assert!(switch(&flags, "FFlagA", false).is_err());
    assert_eq!(read(&flags).unwrap()["FFlagA"], "True", "still in use");
    assert_eq!(read(&off_path(&flags)).unwrap()["FFlagA"], "True");
    let _ = std::fs::remove_dir_all(dir);

    let (dir, flags) = pair("{}", r#"{"FFlagA": "True"}"#);
    std::fs::create_dir(dir.join("flags-off.json.new")).unwrap();
    assert!(switch(&flags, "FFlagA", true).is_err());
    assert_eq!(read(&flags).unwrap()["FFlagA"], "True");
    assert_eq!(read(&off_path(&flags)).unwrap()["FFlagA"], "True");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_flag_put_back_in_use_leaves_the_switched_off_list() {
    let (dir, flags) = pair("{}", r#"{"FFlagA": "True", "FIntB": "1"}"#);
    save(&flags, &parse(r#"{"FFlagA": "False"}"#).unwrap()).unwrap();
    assert_eq!(read(&flags).unwrap()["FFlagA"], "False");
    assert_eq!(read(&off_path(&flags)).unwrap(), parse(r#"{"FIntB": "1"}"#).unwrap());
    // Clearing what is in use keeps what is switched off.
    save(&flags, &BTreeMap::new()).unwrap();
    assert_eq!(read(&off_path(&flags)).unwrap(), parse(r#"{"FIntB": "1"}"#).unwrap());
    let _ = std::fs::remove_dir_all(dir);
}

/// In both files means in use, so switching off takes the value in use.
#[test]
fn the_value_in_use_wins_over_a_switched_off_one() {
    let (dir, flags) = pair(r#"{"FIntB": "2"}"#, r#"{"FIntB": "1"}"#);
    switch(&flags, "FIntB", true).unwrap();
    assert_eq!(read(&flags).unwrap()["FIntB"], "2");
    std::fs::write(off_path(&flags), r#"{"FIntB": "1"}"#).unwrap();
    switch(&flags, "FIntB", false).unwrap();
    assert_eq!(read(&off_path(&flags)).unwrap()["FIntB"], "2");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_switched_off_list_is_never_written_over() {
    let broken = r#"{"FFlagKeep": "True",}"#;
    let (dir, flags) = pair(r#"{"FFlagA": "True"}"#, broken);
    let e = switch(&flags, "FFlagA", false).unwrap_err();
    assert!(e.contains("flags-off.json"), "{e}");
    save(&flags, &parse(r#"{"FFlagKeep": "False"}"#).unwrap()).unwrap();
    assert_eq!(std::fs::read_to_string(off_path(&flags)).unwrap(), broken);
    assert_eq!(read(&flags).unwrap()["FFlagKeep"], "False", "saving what is in use still works");
    let _ = std::fs::remove_dir_all(dir);
}

/// Whole names only, every prefix and list ending removed first, and Cordial's own left alone.
#[test]
fn only_names_neither_the_engine_nor_roblox_knows_are_not_found() {
    let engine = b"\0DebugDisplayFPS\0TargetFpsLimit\0Channel\0Label\0Synced\0";
    let settings = r#"{"applicationSettings": {"FFlagLuaOnly": "True", "FFlagState2": "True"}}"#;
    let known = [
        "FFlagDebugDisplayFPS",
        "DFFlagDebugDisplayFPS",
        "SFFlagSynced",
        "FIntTargetFpsLimit",
        "DFIntTargetFpsLimit",
        "FLogChannel",
        "DFLogChannel",
        "FStringLabel",
        "DFStringLabel",
        "FFlagDebugDisplayFPS_PlaceFilter",
        "DFIntTargetFpsLimit_UniverseFilter",
        "FStringLabel_DataCenterFilter",
        "FFlagDebugDisplayFPS_IXP",
        "FFlagLuaOnly",
        "FFlagState2",
        "CordialPresentMode",
        "FFlagUserLaunchedWithBloxstrap",
    ];
    assert_eq!(not_found(known, engine, settings), Vec::<String>::new());

    // Part of a stored name, a longer one, and a misspelt prefix.
    let unknown = ["FFlagDebugDisplay", "FFlagDisplayFPS", "FIntTargetFpsLimit2", "FFLagSynced"];
    assert_eq!(not_found(unknown, engine, settings), unknown);

    // Without Roblox's document nothing is said.
    assert!(not_found(unknown, engine, "{}").is_empty());
    assert!(not_found(unknown, engine, "<Error>").is_empty());
}

/// **A Bloxstrap export pastes in unchanged.** That is the whole point of
/// the editor, and it is a claim about someone else's format, so it gets a
/// test rather than a comment.
#[test]
fn a_bloxstrap_style_document_parses() {
    let text = r#"{
            "DFIntTaskSchedulerTargetFps": "180",
            "FFlagDebugDisplayFPS": "False",
            "DFIntTextureQualityOverride": "3"
        }"#;
    let values = parse(text).expect("a Bloxstrap export must parse");
    assert_eq!(values.get("DFIntTaskSchedulerTargetFps").map(String::as_str), Some("180"));
    assert_eq!(values.get("FFlagDebugDisplayFPS").map(String::as_str), Some("False"));
    assert_eq!(values.len(), 3);
}

/// JSON types are converted, matching what the loader has always done.
#[test]
fn the_editor_accepts_everything_the_loader_does() {
    let values = parse(r#"{"A": true, "B": 7, "C": "x"}"#).unwrap();
    assert_eq!(values.get("A").map(String::as_str), Some("true"));
    assert_eq!(values.get("B").map(String::as_str), Some("7"));
    assert_eq!(values.get("C").map(String::as_str), Some("x"));
}

/// A refusal names the flag it choked on.
#[test]
fn a_value_with_no_string_form_is_refused_by_name() {
    let e = parse(r#"{"Good": "1", "Bad": {"nested": 1}}"#).unwrap_err();
    assert!(e.contains("Bad"), "{e}");
    let e = parse(r#"{"Nulled": null}"#).unwrap_err();
    assert!(e.contains("Nulled"), "{e}");
    let e = parse(r#"{"Listy": [1,2]}"#).unwrap_err();
    assert!(e.contains("Listy"), "{e}");
}

/// The name alone still leaves a long paste to be searched.
#[test]
fn every_refusal_says_which_line() {
    for (text, line) in [
        ("{\n  \"Good\": \"1\",\n  \"Bad\": {\n    \"nested\": 1\n  },\n  \"Last\": \"2\"\n}", "line 3"),
        ("{\n  \"Good\": \"1\",\n\n  \"Bad\": null\n}", "line 4"),
        ("{\"Bad\": [\n1, 2]}", "line 1"),
        ("{\n  \" \": \"1\"\n}", "line 2"),
        ("{\n  \"Good\": \"1\",\n  \"Bad\": True\n}", "line 3"),
        ("{\n  \"Twice\": \"1\",\n  \"Twice\": null\n}", "line 3"),
    ] {
        let e = parse(text).unwrap_err();
        assert!(e.contains(line), "{text}\n{e}");
    }
}

/// Clearing is not a parse failure.
#[test]
fn an_empty_document_clears_rather_than_failing() {
    assert!(parse("").unwrap().is_empty());
    assert!(parse("   \n  ").unwrap().is_empty());
    assert!(parse("{}").unwrap().is_empty());
}

/// Not an object is refused before anything else looks at it.
#[test]
fn a_document_that_is_not_an_object_is_refused() {
    for text in ["[1,2,3]", "\"a string\"", "42", "true", "{oops"] {
        assert!(parse(text).is_err(), "{text} must be refused");
    }
}

/// **The bug in the fork's version of this check**: `FLog`/`DFLog` were
/// treated as integers, and Roblox's own settings document has
/// `FLogAudio = "Info"` and `DFLogWebSocketTraceError = "Warning,6"`.
#[test]
fn log_channels_take_severity_names_as_well_as_numbers() {
    assert_eq!(kind_of("FLogAudio"), Kind::Log);
    assert_eq!(kind_of("DFLogWebSocketTraceError"), Kind::Log);
    assert_eq!(check("FLogAudio", "Info").unwrap(), "Info");
    assert_eq!(check("DFLogWebSocketTraceError", "Warning,6").unwrap(), "Warning,6");
    assert_eq!(check("FLogNetwork", "7").unwrap(), "7");
    assert_eq!(check("FLogNativeDM", "Verbose").unwrap(), "Verbose");
}

#[test]
fn the_prefix_decides_the_type_with_or_without_d_and_s() {
    assert_eq!(kind_of("FFlagDebugDisplayFPS"), Kind::Bool);
    assert_eq!(kind_of("DFFlagX"), Kind::Bool);
    assert_eq!(kind_of("SFFlagX"), Kind::Bool);
    assert_eq!(kind_of("DFIntTaskSchedulerTargetFps"), Kind::Int);
    assert_eq!(kind_of("FStringGraphicsTextureManager2DenyPattern2"), Kind::Text);
    assert_eq!(kind_of("CordialSomething"), Kind::Unknown);
    assert_eq!(kind_of("Dx"), Kind::Unknown);
}

#[test]
fn booleans_are_normalised_to_the_spelling_roblox_uses() {
    assert_eq!(check("FFlagA", "true").unwrap(), "True");
    assert_eq!(check("FFlagA", "FALSE").unwrap(), "False");
    assert_eq!(check("DFFlagA", " True ").unwrap(), "True");
    assert!(check("FFlagA", "yes").is_err());
    assert!(check("FFlagA", "1").is_err());
}

#[test]
fn numbers_must_be_whole_numbers() {
    assert_eq!(check("DFIntX", "144").unwrap(), "144");
    assert_eq!(check("FIntX", "-1").unwrap(), "-1");
    assert_eq!(check("FIntX", "144.0").unwrap(), "144", "a whole float is a whole number");
    for bad in ["", "-", "1.5", "fast", "1e3", "99999999999999999999", "144.", ".5", "true"] {
        assert!(check("FIntX", bad).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn text_and_unknown_flags_take_anything_and_a_bad_name_is_refused() {
    assert_eq!(check("FStringX", ".*").unwrap(), ".*");
    assert_eq!(check("CordialX", "anything at all").unwrap(), "anything at all");
    assert!(check("", "1").is_err());
    assert!(check("FFlag A", "True").is_err());
}

/// Bloxstrap's and Fishstrap's `ClientAppSettings.json`.
#[test]
fn a_bloxstrap_client_app_settings_file_imports() {
    let text = r#"{
            "DFIntTaskSchedulerTargetFps": "144",
            "FFlagDebugDisplayFPS": "true",
            "FIntRenderShadowIntensity": 0,
            "FLogAudio": "Info",
            "DFLogWebSocketTraceError": "Warning,6"
        }"#;
    let got = import(text).unwrap();
    assert_eq!(got.format, Format::Flat);
    assert!(got.skipped.is_empty(), "{:?}", got.skipped);
    assert_eq!(got.flags.len(), 5);
    assert_eq!(got.flags["FFlagDebugDisplayFPS"], "True");
    assert_eq!(got.flags["FIntRenderShadowIntensity"], "0");
    assert_eq!(got.flags["FLogAudio"], "Info");
    assert_eq!(got.flags["DFLogWebSocketTraceError"], "Warning,6");
}

/// Roblox's own settings have several hundred of these, and the value is a list
/// whatever the prefix says.
#[test]
fn a_filtered_flag_keeps_its_list() {
    let text = r#"{
            "FFlagA_PlaceFilter": "True;1818;606849621",
            "DFIntB_DataCenterFilter": "5;101",
            "DFFlagC_UniverseFilter": "False;13058",
            "FFlagD_IXP": "1;Layer.Name;flagbank"
        }"#;
    let got = import(text).unwrap();
    assert!(got.skipped.is_empty(), "{:?}", got.skipped);
    assert_eq!(got.flags, parse(text).unwrap());
    assert_eq!(kind_of("FFalgA_PlaceFilter"), Kind::Unknown);
    // Only as a suffix.
    assert!(check("FFlagPlaceFilter", "True;1818").is_err());
}

/// Sober's config: only `fflags`, JSON bools and numbers allowed, and the
/// placeholder a stock install carries is not a flag anybody set.
#[test]
fn a_sober_config_contributes_only_its_fflags() {
    let text = r#"{
            "use_opengl": false,
            "discord_rpc_enabled": true,
            "fflags": {
                "FFlagExample": true,
                "DFIntTaskSchedulerTargetFps": 144,
                "FFlagDebugDisplayFPS": true,
                "FLogAudio": "Info"
            }
        }"#;
    let got = import(text).unwrap();
    assert_eq!(got.format, Format::Sober);
    assert_eq!(got.flags.len(), 3, "{:?}", got.flags);
    assert_eq!(got.flags["DFIntTaskSchedulerTargetFps"], "144");
    assert_eq!(got.flags["FFlagDebugDisplayFPS"], "True");
    assert!(!got.flags.contains_key("FFlagExample"));
    assert!(got.skipped.is_empty());

    assert!(import(r#"{"fflags": {"FFlagExample": true}}"#).unwrap().flags.is_empty());
    assert!(import(r#"{"fflags": []}"#).is_err(), "an fflags that is not an object is named");
    // No `fflags` at all is a flat document, not a Sober config.
    assert_eq!(import(r#"{"use_opengl": true}"#).unwrap().format, Format::Flat);
}

/// **Per entry.** One bad value skips itself and is named; the rest land.
#[test]
fn a_bad_entry_is_skipped_by_name_and_the_rest_are_kept() {
    let text = r#"{
            "FFlagGood": "True",
            "FFlagBad": "maybe",
            "DFIntBad": "fast",
            "DFIntGood": "5",
            "FStringNested": {"a": 1},
            "FStringNull": null,
            "FLogAudio": "Info"
        }"#;
    let got = import(text).unwrap();
    let kept: Vec<&str> = got.flags.keys().map(String::as_str).collect();
    assert_eq!(kept, ["DFIntGood", "FFlagGood", "FLogAudio"]);
    let skipped: Vec<&str> = got.skipped.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(skipped, ["DFIntBad", "FFlagBad", "FStringNested", "FStringNull"]);
    for s in &got.skipped {
        assert!(!s.why.is_empty() && !s.why.starts_with(&s.name), "{s:?}");
    }
}

#[test]
fn a_document_that_is_not_an_object_is_an_error_and_a_prefixless_name_is_kept_and_noted() {
    assert!(import("[1]").is_err());
    assert!(import("{oops").is_err());
    let got = import(r#"{"CordialX": "1", "FFlagA": "True"}"#).unwrap();
    assert_eq!(got.unrecognised, ["CordialX"]);
    assert_eq!(got.flags.len(), 2);
}

#[test]
fn merging_says_what_was_new_and_what_changed() {
    let mut have = parse(r#"{"FFlagA": "True", "FIntB": "1", "FIntSame": "3"}"#).unwrap();
    let incoming = parse(r#"{"FFlagA": "False", "FIntC": "2", "FIntSame": "3"}"#).unwrap();
    assert_eq!(merge(&mut have, &incoming), (1, 1));
    assert_eq!(have.len(), 4);
    assert_eq!(have["FFlagA"], "False");
    assert_eq!(have["FIntB"], "1", "what the import did not mention stays");
}

/// The imported document round-trips through the same writer and parser the
/// client's loader uses.
#[test]
fn an_import_written_out_reads_back_identically() {
    let got = import(r#"{"FFlagA": true, "FLogAudio": "Info", "DFIntX": 7.0}"#).unwrap();
    let dir = std::env::temp_dir().join(format!("cordial-flagimport-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("flags.json");
    write(&path, &got.flags).unwrap();
    assert_eq!(parse(&std::fs::read_to_string(&path).unwrap()).unwrap(), got.flags);
    assert_eq!(got.flags["DFIntX"], "7");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The write is atomic in the sense that matters: no reader ever sees the
/// destination half-written, because it is renamed into place.
#[test]
fn writing_replaces_rather_than_appends() {
    let dir = std::env::temp_dir().join(format!("cordial-flagdoc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("flags.json");

    write(&path, &parse(r#"{"A": "1", "B": "2"}"#).unwrap()).unwrap();
    write(&path, &parse(r#"{"C": "3"}"#).unwrap()).unwrap();

    let back = parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back.len(), 1, "the second write must replace the first");
    assert_eq!(back.get("C").map(String::as_str), Some("3"));
    assert!(!dir.join("flags.json.new").exists(), "the temporary must not be left behind");

    let _ = std::fs::remove_dir_all(&dir);
}

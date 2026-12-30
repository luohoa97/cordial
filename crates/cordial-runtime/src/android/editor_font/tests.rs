use super::*;
use cordial_linker_sys::game_activity::RawTextBoxInfo;

/// The shipped manifest's shape, written by hand: a fixture lifted from the
/// APK would be vendored Roblox material.
const SAMPLE: &str = r#"[
        { "enum": 1, "font": "One-Regular.ttf", "fromRbxFontRatio": 0.895 },
        { "enum": 46, "font": "Two-Regular.otf", "fromRbxFontRatio": 0.5 },
        { "enum": 50, "font": "One-Regular.ttf", "fromRbxFontRatio": 0.895 }
    ]"#;

#[test]
fn mappings_parse_to_id_filename_and_ratio() {
    let rows = parse_mappings(SAMPLE.as_bytes()).expect("sample parses");
    assert_eq!(
        rows,
        vec![
            (1, "One-Regular.ttf".to_owned(), 0.895),
            (46, "Two-Regular.otf".to_owned(), 0.5),
            (50, "One-Regular.ttf".to_owned(), 0.895),
        ]
    );
}

/// A row with no `fromRbxFontRatio` still names a usable font, at 1.0.
#[test]
fn a_missing_ratio_defaults_to_one() {
    let json = r#"[{ "enum": 1, "font": "NoRatio-Regular.ttf" }]"#;
    assert_eq!(parse_mappings(json.as_bytes()).unwrap(), vec![(1, "NoRatio-Regular.ttf".to_owned(), 1.0)]);
}

/// Two ids sharing one file is not a defect: this build maps 1 and 50 both
/// to `Arimo-Regular.ttf`, and the builder must register it once and give
/// both ids a row.
#[test]
fn one_file_may_serve_two_ids() {
    let rows = parse_mappings(SAMPLE.as_bytes()).unwrap();
    let distinct: std::collections::BTreeSet<_> = rows.iter().map(|(_, f, _)| f).collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(distinct.len(), 2);
}

/// A row that could walk out of `assets/content/fonts/` is dropped, not
/// sanitised. Both the asset name and the cache path are built by joining
/// this string.
#[test]
fn rows_that_escape_the_font_directory_are_dropped() {
    let json = r#"[
            { "enum": 1, "font": "../../../etc/passwd" },
            { "enum": 2, "font": "sub/dir/Font.ttf" },
            { "enum": 3, "font": "" },
            { "enum": 4, "font": "Good-Regular.ttf" }
        ]"#;
    let rows = parse_mappings(json.as_bytes()).unwrap();
    assert_eq!(rows, vec![(4, "Good-Regular.ttf".to_owned(), 1.0)]);
}

/// A row missing either key is skipped rather than failing the file: one
/// bad row in a future build must not cost every other font.
#[test]
fn incomplete_rows_are_skipped_and_the_rest_survive() {
    let json = r#"[
            { "enum": 1 },
            { "font": "Orphan.ttf" },
            { "enum": "seven", "font": "Stringy.ttf" },
            { "enum": 9, "font": "Kept.ttf" }
        ]"#;
    assert_eq!(parse_mappings(json.as_bytes()).unwrap(), vec![(9, "Kept.ttf".to_owned(), 1.0)]);
}

/// Malformed or empty input is an error, so the caller logs it and draws
/// the default rather than proceeding on an empty table it mistook for a
/// build that ships no fonts.
#[test]
fn unusable_manifests_are_errors_not_empty_tables() {
    assert!(parse_mappings(b"not json at all").is_err());
    assert!(parse_mappings(b"{}").is_err());
    assert!(parse_mappings(b"[]").is_err());
    assert!(parse_mappings(br#"[{"enum":1}]"#).is_err());
}

#[test]
fn the_default_slot_is_the_one_the_native_side_guesses() {
    assert_eq!(parse_font_slot(None), Ok(Some(DEFAULT_FONT_SLOT)));
    assert_eq!(DEFAULT_FONT_SLOT, 9);
}

#[test]
fn every_candidate_slot_is_selectable() {
    for slot in CANDIDATE_SLOTS {
        assert_eq!(parse_font_slot(Some(&slot.to_string())), Ok(Some(slot)));
    }
    assert_eq!(parse_font_slot(Some(" 11 ")), Ok(Some(11)));
}

/// "none" is the control the experiment needs: the same session with
/// per-box fonts off, without a rebuild.
#[test]
fn the_feature_can_be_switched_off() {
    assert_eq!(parse_font_slot(Some("none")), Ok(None));
    assert_eq!(parse_font_slot(Some("NONE")), Ok(None));
    assert_eq!(parse_font_slot(Some("off")), Ok(None));
}

/// Slot 8 is `textColor` and slots 0-4 are floats. Naming one of them is a
/// mistake worth a message, not a silent reinterpretation of a colour as a
/// font id.
#[test]
fn slots_that_cannot_hold_a_font_id_are_rejected() {
    for bad in ["8", "0", "4", "5", "12", "14", "99", "-1", "", "nine"] {
        assert_eq!(parse_font_slot(Some(bad)), Err(bad.to_owned()), "input {bad:?}");
    }
}

/// The one thing that must not drift: the slot number the switch names has
/// to select the field of that number in the mirror.
#[test]
fn slot_numbers_select_the_field_of_that_number() {
    let info = RawTextBoxInfo {
        x_alignment: 606,
        y_alignment: 707,
        text_color: 808,
        font: 909,
        text_input_type: 1010,
        return_key_type: 1111,
        ..Default::default()
    };
    assert_eq!(slot_value(&info, 6), Some(606));
    assert_eq!(slot_value(&info, 7), Some(707));
    assert_eq!(slot_value(&info, 9), Some(909));
    assert_eq!(slot_value(&info, 10), Some(1010));
    assert_eq!(slot_value(&info, 11), Some(1111));
    // Not 808: reading textColor as a font id is the mistake this guards.
    assert_eq!(slot_value(&info, 8), None);
    for other in [0u8, 1, 2, 3, 4, 5, 12, 13, 14, 200] {
        assert_eq!(slot_value(&info, other), None, "slot {other}");
    }
}

/// Drives the FFI: `register` and `query_face` are hand-written signatures
/// reached by `dlsym`, so a wrong argument is a segfault or a wrong family,
/// never a compile error. Any host font will do, since the call shape is
/// under test. The failure path is always asserted; the success path only
/// where there is a fontconfig and a font to feed it.
#[test]
fn the_fontconfig_calls_are_the_shapes_fontconfig_declares() {
    let missing = std::path::Path::new("/nonexistent/definitely-not-a-font.ttf");
    assert!(!register(missing), "a path that is not there cannot register");
    assert_eq!(query_face(missing), None, "and cannot be queried");

    // RTLD_GLOBAL so the later `dlsym(RTLD_DEFAULT, ...)` in `fc_sym` can
    // see the symbols; a unit-test process has no GTK in it to have loaded
    // fontconfig already, which is the whole difference from the client.
    unsafe extern "C" {
        fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    const RTLD_GLOBAL: c_int = 0x100;
    let name = CString::new("libfontconfig.so.1").unwrap();
    // SAFETY: a NUL-terminated literal and glibc's own flag values.
    let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW | RTLD_GLOBAL) };
    if handle.is_null() {
        println!("no libfontconfig on this host; the success path went untested");
        return;
    }
    let Some(font) = any_host_font() else {
        println!("no font found under /usr/share/fonts; the success path went untested");
        return;
    };
    assert!(register(&font), "fontconfig would not take {}", font.display());
    let face = query_face(&font).unwrap_or_else(|| panic!("no face from {}", font.display()));
    assert!(!face.family.is_empty(), "a face with no family is not a face");
    // OpenType weights, not fontconfig's 0-215 scale. Catching the two
    // being confused is most of why this test exists: 80 is Regular there
    // and Thin here.
    assert!(
        (1..=1000).contains(&face.weight),
        "{} reported weight {}, which is not an OpenType weight",
        font.display(),
        face.weight
    );
    println!("{} -> family {:?} weight {} italic {}", font.display(), face.family, face.weight, face.italic);
}

/// The first font file under the host's font directory, at any depth.
fn any_host_font() -> Option<PathBuf> {
    fn walk(dir: &std::path::Path, depth: u32) -> Option<PathBuf> {
        if depth == 0 {
            return None;
        }
        let mut dirs = Vec::new();
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if matches!(path.extension().and_then(|e| e.to_str()), Some("ttf") | Some("otf")) {
                return Some(path);
            }
        }
        dirs.sort();
        dirs.iter().find_map(|d| walk(d, depth - 1))
    }
    walk(std::path::Path::new("/usr/share/fonts"), 6)
}

// ------------------------------------------- which id draws which face
//
// Faces are written by hand, in the shape fontconfig reads the shipped
// Source Sans Pro files.

fn face(family: &str, weight: i32, italic: bool) -> Face {
    Face { family: family.to_owned(), weight, italic, from_rbx_font_ratio: 1.0 }
}

/// Source Sans Pro as fontconfig reads the five shipped files.
fn source_sans(file: &str) -> Option<Face> {
    let (weight, italic) = match file {
        "SourceSansPro-Regular.ttf" => (400, false),
        "SourceSansPro-Bold.ttf" => (700, false),
        "SourceSansPro-Light.ttf" => (300, false),
        "SourceSansPro-It.ttf" => (400, true),
        "SourceSansPro-Semibold.ttf" => (600, false),
        _ => return None,
    };
    Some(face("Source Sans Pro", weight, italic))
}

/// The table as the shipped manifest shapes it: 6 and 16 present, 3-5 not,
/// Builder Sans at 46.
fn shipped_shape() -> BTreeMap<i32, Face> {
    let entries: Vec<(i32, String, f32)> = vec![
        (6, "SourceSansPro-It.ttf".into(), 0.895),
        (16, "SourceSansPro-Semibold.ttf".into(), 0.7955),
        (46, "BuilderSans-Regular.otf".into(), 0.7937),
    ];
    let mut faces = BTreeMap::new();
    for (_, file, _) in &entries {
        faces.insert(file.clone(), source_sans(file).or_else(|| Some(face(FAMILY, 400, false))));
    }
    rows_to_faces(&entries, &faces)
}

#[test]
fn sourcesans_3_is_upright_regular_source_sans() {
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, source_sans);
    let f = &t[&3];
    assert_eq!((f.family.as_str(), f.weight, f.italic), ("Source Sans Pro", 400, false));
}

#[test]
fn sourcesans_4_is_upright_bold_source_sans() {
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, source_sans);
    let f = &t[&4];
    assert_eq!((f.family.as_str(), f.weight, f.italic), ("Source Sans Pro", 700, false));
}

#[test]
fn sourcesans_5_is_upright_light_source_sans() {
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, source_sans);
    let f = &t[&5];
    assert_eq!((f.family.as_str(), f.weight, f.italic), ("Source Sans Pro", 300, false));
}

#[test]
fn sourcesans_6_is_the_one_italic_and_keeps_its_slant() {
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, source_sans);
    let f = &t[&6];
    assert_eq!((f.family.as_str(), f.weight, f.italic), ("Source Sans Pro", 400, true));
    // And it is the only slanted face in the table.
    let slanted: Vec<_> = t.iter().filter(|(_, f)| f.italic).map(|(id, _)| *id).collect();
    assert_eq!(slanted, vec![6]);
}

#[test]
fn the_filled_in_ids_borrow_the_source_sans_size_ratio() {
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, source_sans);
    assert_eq!(t[&3].from_rbx_font_ratio, 0.895);
    assert_eq!(t[&16].from_rbx_font_ratio, 0.7955);
}

#[test]
fn an_unknown_id_draws_upright_regular_builder_sans_never_a_neighbour() {
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, source_sans);
    for id in [0, 52, 100, 999, -1] {
        assert!(!t.contains_key(&id), "id {id} must have no face of its own");
    }
    let default = pick_default(&t).expect("a Builder Sans row is present");
    assert_eq!((default.family.as_str(), default.weight, default.italic), (FAMILY, 400, false));
}

#[test]
fn a_fallback_file_that_reads_as_the_wrong_weight_or_slant_is_not_used() {
    for wrong in [face("Source Sans Pro", 400, true), face("Source Sans Pro", 600, false)] {
        let mut t = shipped_shape();
        add_missing_source_sans(&mut t, |_| Some(wrong.clone()));
        for id in [3, 4, 5] {
            // 3 matches weight 400 only when upright; the italic 400 and
            // the 600 both fail every id, and the id then has no face.
            assert!(!t.contains_key(&id), "id {id} took {wrong:?}");
        }
    }
    let mut t = shipped_shape();
    add_missing_source_sans(&mut t, |_| None);
    assert!(!t.contains_key(&3) && !t.contains_key(&4) && !t.contains_key(&5));
}

#[test]
fn a_row_from_the_archive_is_never_overridden_by_the_fallback() {
    let entries = vec![(3, "Other.ttf".to_owned(), 0.5)];
    let mut faces = BTreeMap::new();
    faces.insert("Other.ttf".to_owned(), Some(face("Other", 400, false)));
    let mut t = rows_to_faces(&entries, &faces);
    add_missing_source_sans(&mut t, source_sans);
    assert_eq!(t[&3].family, "Other");
}

#[test]
fn a_slanted_file_is_refused_for_an_id_that_is_not_italic() {
    // A mispaired row: id 3 pointing at the italic file.
    let entries =
        vec![(3, "SourceSansPro-It.ttf".to_owned(), 0.895), (6, "SourceSansPro-It.ttf".to_owned(), 0.895)];
    let mut faces = BTreeMap::new();
    faces.insert("SourceSansPro-It.ttf".to_owned(), source_sans("SourceSansPro-It.ttf"));
    let t = rows_to_faces(&entries, &faces);
    assert!(!t.contains_key(&3), "id 3 must not be drawn slanted");
    assert!(t[&6].italic);
}

/// The line a bug report quotes has to say the one thing the report is
/// about: whether the face is slanted, and how heavy.
#[test]
fn the_resolved_line_names_the_id_the_family_the_weight_and_the_slant() {
    let t = shipped_shape();
    assert_eq!(describe_resolved(6, &t[&6]), "id 6 is drawn in Source Sans Pro weight 400 italic");
    assert_eq!(describe_resolved(46, &t[&46]), "id 46 is drawn in Builder Sans weight 400");
}

/// The line has to be in the log Report a Problem saves (#94), and the
/// default filter drops Cordial's own `debug` lines.
#[test]
fn the_resolved_line_is_logged_at_info() {
    use std::sync::{Arc, Mutex};
    use tracing::span;

    struct Levels(Arc<Mutex<Vec<tracing::Level>>>);
    impl tracing::Subscriber for Levels {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            self.0.lock().unwrap().push(*event.metadata().level());
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }

    let said = Arc::new(Mutex::new(Vec::new()));
    // An id of its own: each is logged once per process.
    tracing::subscriber::with_default(Levels(said.clone()), || log_resolved(i32::MIN, &Face::default_face()));
    assert_eq!(*said.lock().unwrap(), [tracing::Level::INFO]);
}

/// The Login-screen capture the default rests on, kept as a regression: if
/// slot 9 stops reading 46 there, the reasoning in the module comment has
/// changed and the comment is now wrong.
#[test]
fn the_login_capture_reads_46_at_the_default_slot() {
    let username = RawTextBoxInfo {
        x: 470.0,
        y: 297.0,
        width: 340.0,
        height: 22.0,
        font_size: 16.0,
        x_alignment: 0,
        y_alignment: 1,
        text_color: 0xffd5_d5ddu32 as i32,
        font: 46,
        text_input_type: 7,
        return_key_type: 3,
        manual_focus_release: 1,
        ..Default::default()
    };
    assert_eq!(slot_value(&username, DEFAULT_FONT_SLOT), Some(46));
    assert_eq!(slot_value(&username, 6), Some(0));
}

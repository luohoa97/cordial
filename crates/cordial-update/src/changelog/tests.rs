use super::*;

/// Trimmed from the real listing fetched on 2026-08-02, keeping the pinned
/// category post because dropping it is one of the things being tested.
const LISTING: &str = r#"{"topic_list":{"topics":[
        {"id":60921,"slug":"about-the-release-notes-category",
         "title":"About the Release Notes category","created_at":"2019-01-01T00:00:00.000Z"},
        {"id":4754888,"slug":"release-notes-for-731",
         "title":"Release Notes for 731","created_at":"2026-07-22T18:00:00.000Z"},
        {"id":4763851,"slug":"release-notes-for-732",
         "title":"Release Notes for 732","created_at":"2026-07-29T18:44:52.923Z"}
    ]}}"#;

/// Trimmed from the real `updates/2026-07-27.json` response: four entries kept whole, with the
/// wrapper levels, because walking by shape in [`collect_entries`] is what is tested.
const DOCS_PAGE: &str = r#"{"pageProps":{"data":{"releaseNoteContents":{"title":"Week of July 27, 2026","lastUpdated":"2026-08-25T21:10:17.410Z","content":[
        {"ReleaseNotesText":"Adds the `Class.Decal.Rotation|Rotation` property to `Class.Texture` and `Class.Decal` instances to support UV map rotations.","ReleaseNotesType":"Improvements","Status":"Live"},
        {"ReleaseNotesText":"Adds `Class.InputBinding.DisplayName` and `Class.InputBinding.DisplayImage` in service of `Class.InputActionLabel`. Also adds the read-only `Class.InputAction.PreferredBinding` property for creators who want full control over how bindings are displayed in custom UI.","ReleaseNotesType":"Improvements","Status":"Live"},
        {"ReleaseNotesText":"Fixes `Class.ImageHandleAdornment` edge sampling.","ReleaseNotesType":"Fixes","Status":"Live"},
        {"ReleaseNotesText":"Fixes night sky star twinkle rate at high FPS.","ReleaseNotesType":"Fixes","Status":"Live"}
    ],"prev":"/updates/2026-07-20"}}}}"#;

fn docs_page() -> serde_json::Value {
    serde_json::from_str(DOCS_PAGE).unwrap()
}

#[test]
fn the_entries_come_out_of_the_per_page_json_directly() {
    // The endpoint answers with exactly this shape, with no rendered table to fall back to.
    let entries = parse_docs_notes(&docs_page()).unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].kind, "Improvements");
    assert_eq!(entries[0].status, "Live");
    assert_eq!(entries[3].kind, "Fixes");
}

#[test]
fn the_rendering_groups_improvements_first() {
    let out = render_entries(&parse_docs_notes(&docs_page()).unwrap());
    let improvements = out.find("Improvements").expect("no Improvements heading");
    let fixes = out.find("Fixes").expect("no Fixes heading");
    assert!(improvements < fixes, "{out}");
    assert!(out.starts_with("<b>Improvements</b>"), "{out}");
}

#[test]
fn the_rendering_marks_whatever_is_not_live_yet() {
    // Dated pages answer only `Live`, so `DOCS_PAGE` cannot cover the `Pending` marking and
    // these are built directly, against the day one carries it again.
    let entries = vec![
        Entry { text: "Shipped already.".into(), kind: "Improvements".into(), status: "Live".into() },
        Entry { text: "Not out yet.".into(), kind: "Improvements".into(), status: "Pending".into() },
    ];
    let out = render_entries(&entries);
    // Pending is the useful distinction: a Live note describes the build
    // you can be running now and a Pending one does not. Live is unmarked
    // because marking the ordinary case is noise on every line.
    assert!(out.contains("Not out yet. <i>(Pending)</i>"), "{out}");
    assert!(!out.contains("(Live)"), "{out}");
}

#[test]
fn markdown_becomes_pango_markup_and_a_code_span_keeps_its_stars() {
    // Real 732 notes, shortened. `**error-type**` must come back as code, not emphasis.
    assert_eq!(
        markdown_to_pango("Adds a **Use Bounding Boxes** setting for the draggers."),
        "Adds a <b>Use Bounding Boxes</b> setting for the draggers."
    );
    assert_eq!(
        markdown_to_pango("Fixes a bug where types were replaced with `**error-type**`."),
        "Fixes a bug where types were replaced with <tt>**error-type**</tt>."
    );
    // The case the old pairing rule got wrong: it searched for the next
    // `**`, matched the stars in an exponent against an unrelated marker
    // later in the line, and deleted everything between them.
    assert_eq!(markdown_to_pango("A 2 ** 8 shift"), "A 2 ** 8 shift");
}

#[test]
fn a_note_off_the_network_cannot_break_the_label_it_is_drawn_into() {
    // These strings come off the network and land in a widget that parses
    // markup. One stray `<` in a note would otherwise make Pango reject the
    // whole block, which blanks the changelog rather than mangling one line.
    assert_eq!(
        markdown_to_pango("Fixes `a < b` when a & b are <script> tags"),
        "Fixes <tt>a &lt; b</tt> when a &amp; b are &lt;script&gt; tags"
    );
    // An entity in the source round-trips: markdown decodes `&lt;` to a
    // literal `<`, and the escape puts it back, so the label renders the
    // `<` the note meant rather than the six characters that spelled it.
    assert_eq!(markdown_to_pango("a &lt; b"), "a &lt; b");
    // `&` is escaped before the angle brackets, or the escapes those two
    // introduce get escaped a second time and show as `&amp;lt;`.
    assert_eq!(escape("<&>"), "&lt;&amp;&gt;");
}

#[test]
fn the_docs_cross_reference_syntax_survives_the_markdown_parser() {
    let entries = parse_docs_notes(&docs_page()).unwrap();
    // The reference reduction runs inside code spans, so it still applies
    // once markdown owns the parse -- and what comes out is a `<tt>` run
    // rather than bare words.
    assert_eq!(
        entries[0].text,
        "Adds the <tt>Rotation</tt> property to <tt>Texture</tt> and <tt>Decal</tt> \
         instances to support UV map rotations."
    );
    assert_eq!(entries[2].text, "Fixes <tt>ImageHandleAdornment</tt> edge sampling.");
}

#[test]
fn a_page_that_changed_shape_fails_loudly_rather_than_showing_an_empty_changelog() {
    // If Roblox renames or moves the fields, an empty list reads like a release with no
    // changes.
    assert!(parse_docs_notes(&serde_json::json!({"pageProps": {"data": {}}})).is_err());
    assert!(parse_docs_notes(&serde_json::json!(null)).is_err());
}

/// The live service: `cargo test -p cordial-update -- --ignored --nocapture` prints what the
/// window would show. A fixture cannot tell you the day Roblox renames a field.
#[test]
#[ignore = "fetches create.roblox.com"]
fn the_real_service_still_answers() {
    let (source, entries) = docs_notes().expect("the current release");
    println!("{source:?} -- {} entries", entries.len());
    println!("{}", render_entries(&entries));
    assert!(!entries.is_empty());
    // Every entry has to survive the parse with something in it: an entry
    // that renders empty is what a changed field name looks like from here.
    assert!(entries.iter().all(|e| !e.text.trim().is_empty()));
}

#[test]
fn a_data_url_is_the_build_id_and_the_site_path_joined() {
    assert_eq!(
        docs_data_url("LkiE_NqiUYTmYBZV17_Xx", "/updates"),
        "https://create.roblox.com/docs/_next/data/LkiE_NqiUYTmYBZV17_Xx/updates.json"
    );
    assert_eq!(
        docs_data_url("LkiE_NqiUYTmYBZV17_Xx", "/updates/2026-08-24"),
        "https://create.roblox.com/docs/_next/data/LkiE_NqiUYTmYBZV17_Xx/updates/2026-08-24.json"
    );
}

/// The tail of the real shell page's `__NEXT_DATA__`, fetched 2026-08-28.
/// The rest of that blob is the whole site's navigation tree -- over
/// 100 kB -- and none of it is the field this is pinning.
const DOCS_SHELL_TAIL: &str = r#"{"props":{"pageProps":{}},"page":"/updates","query":{},"buildId":"LkiE_NqiUYTmYBZV17_Xx","assetPrefix":"https://assets.create.roblox.com/docs/93e5457f3047d1f35c22c74cf428dec3fa9f2006","isFallback":false,"isExperimentalCompile":false,"gsp":true,"scriptLoader":[]}"#;

#[test]
fn the_build_id_is_read_out_of_the_shells_next_data() {
    let html = format!(
        r#"<!doctype html><html><body><script id="__NEXT_DATA__" type="application/json">{DOCS_SHELL_TAIL}</script></body></html>"#
    );
    assert_eq!(find_build_id(&html).as_deref(), Some("LkiE_NqiUYTmYBZV17_Xx"));
}

#[test]
fn a_shell_with_no_build_id_is_a_named_failure_not_a_panic() {
    assert_eq!(find_build_id("<html><body>no script here</body></html>"), None);
}

/// Trimmed from the real `updates.json` response. The `null` path on `Recent releases` is
/// real, and [`collect_nav_items`] must skip it.
const DOCS_NAV: &str = r#"{"pageProps":{"navigation":{"navigationContent":[
        {"heading":"Release notes","navigation":[
            {"title":"Current release","path":"/updates/2026-08-24"},
            {"title":"Pending release","path":"/updates/pending"},
            {"title":"Recent releases","path":null,"section":[
                {"title":"Week of August 17, 2026","path":"/updates/2026-08-17"},
                {"title":"Week of August 10, 2026","path":"/updates/2026-08-10"}
            ]}
        ]}
    ]}}}"#;

#[test]
fn pick_release_finds_current_release_by_name() {
    let nav = serde_json::from_str(DOCS_NAV).unwrap();
    let (source, path) = pick_release(&nav).unwrap();
    assert_eq!(source, DocsSource::CurrentRelease);
    assert_eq!(path, "/updates/2026-08-24");
}

#[test]
fn pick_release_falls_back_to_the_newest_dated_entry_if_the_label_is_gone() {
    // `Current release` edited out: a renamed label must not be a failure.
    let without_label = DOCS_NAV.replace("Current release", "This week");
    let nav = serde_json::from_str(&without_label).unwrap();
    let (source, path) = pick_release(&nav).unwrap();
    assert_eq!(source, DocsSource::Newest { date: "2026-08-24".into() });
    assert_eq!(path, "/updates/2026-08-24");
}

#[test]
fn pick_release_never_falls_back_to_the_pending_page() {
    // `/updates/pending` is not a date and must never win the "newest"
    // comparison just because it sorts after every real date as a string.
    let without_label = DOCS_NAV.replace("Current release", "This week");
    let nav = serde_json::from_str(&without_label).unwrap();
    let (_, path) = pick_release(&nav).unwrap();
    assert_ne!(path, "/updates/pending");
}

#[test]
fn a_navigation_with_no_dates_at_all_is_a_named_failure() {
    let nav = serde_json::json!({"pageProps": {"navigation": {"navigationContent": []}}});
    assert!(pick_release(&nav).is_err());
}

#[test]
fn the_listing_shape_is_the_one_that_was_observed() {
    let releases = parse_releases(&serde_json::from_str(LISTING).unwrap()).unwrap();
    assert_eq!(releases.len(), 2, "the category's own About post is not a release");
    assert_eq!(releases[0].major, 732);
    assert_eq!(releases[0].id, 4763851);
    assert_eq!(releases[0].slug, "release-notes-for-732");
    assert_eq!(releases[1].major, 731);
}

#[test]
fn a_topic_url_carries_both_slug_and_id() {
    // `/t/<id>.json` answers 403. Measured, and not obvious enough to be
    // left to whoever next edits this line.
    let releases = parse_releases(&serde_json::from_str(LISTING).unwrap()).unwrap();
    assert_eq!(releases[0].url(), "https://devforum.roblox.com/t/release-notes-for-732/4763851.json");
    assert!(!releases[0].web_url().ends_with(".json"));
}

#[test]
fn a_listing_with_nothing_recognisable_is_a_named_failure() {
    // Not an empty list. "Roblox retitled their release notes" and "there
    // are no release notes" have to look different, or the button says
    // "up to date" forever.
    let e = parse_releases(&serde_json::json!({"topic_list":{"topics":[
        {"id":1,"slug":"x","title":"Something else entirely"}
    ]}}))
    .unwrap_err();
    assert!(e.contains("Release Notes"), "{e}");
}

#[test]
fn a_reshaped_listing_is_refused_rather_than_read_as_empty() {
    assert!(parse_releases(&serde_json::json!({"topics":[]})).is_err());
}

#[test]
fn the_topic_shape_is_the_one_that_was_observed() {
    let topic = serde_json::json!({
        "title": "Release Notes for 732",
        "created_at": "2026-07-29T18:44:52.923Z",
        "post_stream": {"posts": [{"cooked": "<p>Hi all,<br>\nPleased to announce that 732 has landed. Enjoy!</p>"}]}
    });
    let notes = parse_notes(&topic).unwrap();
    assert_eq!(notes.title, "Release Notes for 732");
    assert!(notes.html.starts_with("<p>"));
    assert_eq!(notes.text(), "Hi all,\nPleased to announce that 732 has landed. Enjoy!");
}

#[test]
fn the_plain_rendering_drops_markup_and_restores_entities() {
    let notes = Notes {
        title: String::new(),
        created_at: String::new(),
        html: "<p>Fixed <code>a &lt; b &amp;&amp; c</code></p>".into(),
    };
    assert_eq!(notes.text(), "Fixed a < b && c");
}

#[test]
fn the_major_is_the_number_in_the_title() {
    assert_eq!(major_in_title("Release Notes for 732"), Some(732));
    assert_eq!(major_in_title("Release Notes for Release 645"), Some(645));
    assert_eq!(major_in_title("About the Release Notes category"), None);
}

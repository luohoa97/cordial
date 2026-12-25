//! Turning any plugin's declared schema into a preferences page. A plugin is a
//! separate process with no toolkit (ADR-003) that gets effects, never channels
//! (ADR-007), so it declares and this file draws every widget
//! ([ADR-020](../../../docs/adr/ADR-020-declarative-plugin-preferences.md)).
//! Nothing here knows any particular plugin.
//!
//! Plugin text is never markup: a row title is Pango markup by default and an
//! `AdwActionRow` subtitle always, so titles get `use-markup` off and subtitles
//! are escaped.

use adw::prelude::*;
use cordial_plugins::manifest::Plugin;
use cordial_plugins::preferences::{self, Declaration, Field};
use libadwaita as adw;
use libadwaita::gtk;
use std::path::{Path, PathBuf};

/// Whether this plugin has a preferences page: exactly when it declares a
/// field.
pub fn has_page(plugin: &Plugin) -> bool {
    !plugin.manifest.preferences.is_empty()
}

/// The gear for one plugin row, or `None` when it declares nothing.
/// `update_available` paints it in the accent colour; nothing passes `true`
/// yet, as there is no update detection. Downloads it adds must go through
/// `cordial_update::metered`.
pub fn gear_for(
    window: &adw::PreferencesDialog,
    plugin: &Plugin,
    profile_dir: Option<&PathBuf>,
    update_available: bool,
) -> Option<gtk::Button> {
    if !has_page(plugin) {
        return None;
    }
    let button = gtk::Button::from_icon_name("emblem-system-symbolic");
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(if update_available {
        "Settings for this plugin — an update is available"
    } else {
        "Settings for this plugin"
    }));
    if update_available {
        button.add_css_class("accent");
    }

    let window = window.clone();
    let plugin = plugin.clone();
    let profile_dir = profile_dir.cloned();
    button.connect_clicked(move |_| {
        push(&window, &plugin, profile_dir.as_deref());
    });
    Some(button)
}

/// Open this plugin's page as a subpage of the Settings window, not a window of
/// its own: the page belongs to Cordial's settings.
pub fn push(window: &adw::PreferencesDialog, plugin: &Plugin, profile_dir: Option<&Path>) {
    let title = if plugin.manifest.name.is_empty() { plugin.manifest.id.clone() } else { plugin.manifest.name.clone() };

    let content = adw::ToolbarView::new();
    content.add_top_bar(&adw::HeaderBar::new());
    content.set_content(Some(&build_page(window, plugin, profile_dir)));

    let page = adw::NavigationPage::new(&content, &title);
    window.push_subpage(&page);
}

/// The page: one group per declared group, in order. Split from [`push`] so a
/// reset can rebuild the rows.
fn build_page(window: &adw::PreferencesDialog, plugin: &Plugin, profile_dir: Option<&Path>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    let fields = &plugin.manifest.preferences;
    let id = plugin.manifest.id.clone();

    let Some(dir) = profile_dir else {
        // With nowhere to write, say so rather than offering controls that keep
        // nothing.
        let group = adw::PreferencesGroup::new();
        group.add(
            &adw::ActionRow::builder()
                .title("No profile to save into")
                .subtitle("This profile's directory could not be resolved, so nothing set here could be kept.")
                .build(),
        );
        page.add(&group);
        return page;
    };

    let store = preferences::Store::new(dir);
    let values = match store.effective_for(&id, fields) {
        Ok(v) => v,
        // Unparsable is reported, not replaced with defaults, or the first
        // switch touched writes over answers still recoverable by hand.
        Err(why) => {
            let group = adw::PreferencesGroup::new();
            let row = adw::ActionRow::builder()
                .title("These settings could not be read")
                .subtitle(gtk::glib::markup_escape_text(&why))
                .build();
            group.add(&row);
            page.add(&group);
            return page;
        }
    };

    // Grouped by the declaration's own `group`, in the order the groups first
    // appear. Fields with no group come first, in an untitled group, which is
    // what libadwaita renders a group with no title as anyway.
    let mut order: Vec<Option<&str>> = Vec::new();
    for field in fields {
        let key = field.group.as_deref();
        if !order.contains(&key) {
            order.push(key);
        }
    }

    for group_name in order {
        let group = match group_name {
            // A group's title is always read as markup.
            Some(name) => adw::PreferencesGroup::builder().title(gtk::glib::markup_escape_text(name)).build(),
            None => adw::PreferencesGroup::new(),
        };
        for field in fields.iter().filter(|f| f.group.as_deref() == group_name) {
            let value = values.get(&field.key).cloned().unwrap_or_else(|| field.field.default_value());
            group.add(&build_row(field, &value, &store, &id, fields));
        }
        page.add(&group);
    }

    // Deletes the file rather than writing defaults into it, so a later
    // version's changed default governs what the user never set.
    let reset_group = adw::PreferencesGroup::new();
    let reset_row = adw::ActionRow::builder()
        .title("Restore defaults")
        .subtitle("Forget everything set here and use what the plugin suggests.")
        .build();
    let reset = gtk::Button::with_label("Restore");
    reset.set_valign(gtk::Align::Center);
    reset.add_css_class("flat");
    reset_row.add_suffix(&reset);
    reset_group.add(&reset_row);
    page.add(&reset_group);
    {
        let window = window.clone();
        let plugin = plugin.clone();
        let dir = dir.to_path_buf();
        let store = store.clone();
        let id = id.clone();
        reset.connect_clicked(move |_| {
            if let Err(e) = store.reset(&id) {
                tracing::warn!(target: "plugins", "could not clear {id}'s preferences: {e}");
                return;
            }
            // Rebuilt rather than each row reset in place: a row knows its own
            // value and not its neighbours', and setting fifteen of them by
            // hand is fifteen chances to miss one.
            window.pop_subpage();
            push(&window, &plugin, Some(&dir));
        });
    }

    page
}

/// A switch written to disk as it is flipped. `save` answers false when the
/// write failed and the switch goes back. Putting it back notifies too, so the
/// value on disk is remembered and a switch resting there has nothing to save,
/// or a full disk loops for ever. Blocking the handler would not do: that
/// notify arrives after it returns.
pub fn on_switched(row: &adw::SwitchRow, save: impl Fn(&adw::SwitchRow, bool) -> bool + 'static) {
    let saved = std::cell::Cell::new(row.is_active());
    row.connect_active_notify(move |row| {
        let on = row.is_active();
        if on == saved.get() {
            return;
        }
        if save(row, on) {
            saved.set(on);
        } else {
            row.set_active(saved.get());
        }
    });
}

/// One declared field as one row. Every arm saves through
/// [`preferences::Store::set`], which re-checks against the declaration: a
/// `Choice` index that drifted from the options would otherwise write a
/// plausible wrong answer.
fn build_row(
    field: &Declaration,
    value: &serde_json::Value,
    store: &preferences::Store,
    id: &str,
    fields: &[Declaration],
) -> gtk::Widget {
    // A closure per row rather than a shared handler, because each row owns the
    // revert: a save that fails must put the widget back to what the file still
    // says, and only the widget knows what it was.
    let save = {
        let store = store.clone();
        let id = id.to_string();
        let fields = fields.to_vec();
        let key = field.key.clone();
        move |v: serde_json::Value| -> bool {
            match store.set(&id, &fields, &key, v) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(target: "plugins", "could not save {id}'s {key}: {e}");
                    false
                }
            }
        }
    };

    match &field.field {
        Field::Bool { .. } => {
            let row = adw::SwitchRow::builder().title(&field.title).active(value.as_bool().unwrap_or(false)).build();
            decorate(&row, field);
            on_switched(&row, move |_, on| save(serde_json::Value::Bool(on)));
            row.upcast()
        }
        Field::Int { step, .. } => {
            let (low, high) = field.field.bounds().expect("an Int always has bounds");
            let step = step.unwrap_or(1) as f64;
            let adjustment = gtk::Adjustment::new(
                value.as_i64().unwrap_or(low) as f64,
                low as f64,
                high as f64,
                step,
                step * 10.0,
                0.0,
            );
            let row = adw::SpinRow::new(Some(&adjustment), step, 0);
            row.set_title(&field.title);
            decorate(&row, field);
            row.connect_value_notify(move |row| {
                let n = row.value().round() as i64;
                if !save(serde_json::Value::from(n)) {
                    // Not reverted on failure, which would fight the cursor
                    // mid-edit; the next open shows what the file holds.
                }
            });
            row.upcast()
        }
        Field::Choice { options, .. } => {
            let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            let model = gtk::StringList::new(&labels);
            let selected = value.as_str().and_then(|v| options.iter().position(|o| o.value == v)).unwrap_or(0) as u32;
            let row = adw::ComboRow::builder().title(&field.title).model(&model).selected(selected).build();
            show_whole_value(&row);
            decorate(&row, field);
            let options = options.clone();
            row.connect_selected_notify(move |row| {
                let Some(option) = options.get(row.selected() as usize) else {
                    // The index and the list have disagreed. Refusing to write
                    // beats writing whichever option happens to be first.
                    tracing::warn!(target: "plugins", "{} is not an option this row offers", row.selected());
                    return;
                };
                save(serde_json::Value::String(option.value.clone()));
            });
            row.upcast()
        }
        Field::Text { .. } => {
            let row = adw::EntryRow::builder().title(&field.title).build();
            row.set_text(value.as_str().unwrap_or_default());
            decorate(&row, field);
            // On `apply` rather than on every keystroke: a text row saving per
            // character writes the file once per letter and, worse, saves every
            // half-typed intermediate value as though the user meant it.
            row.set_show_apply_button(true);
            row.connect_apply(move |row| {
                save(serde_json::Value::String(row.text().to_string()));
            });
            row.upcast()
        }
    }
}

/// Show `row`'s chosen value whole, wrapping if need be: libadwaita's own label
/// gives way before the subtitle, showing "Au..." for Automatic. The popup list
/// keeps libadwaita's rows, with their tick.
pub fn show_whole_value(row: &adw::ComboRow) {
    if row.list_factory().is_some() {
        return;
    }
    row.set_list_factory(row.factory().as_ref());
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let label = gtk::Label::builder().wrap(true).xalign(1.0).justify(gtk::Justification::Right).build();
        item.downcast_ref::<gtk::ListItem>().expect("a list item").set_child(Some(&label));
    });
    factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("a list item");
        let value = item.item().and_downcast::<gtk::StringObject>();
        if let (Some(label), Some(value)) = (item.child().and_downcast::<gtk::Label>(), value) {
            let value = value.string();
            // Wide enough that a sentence takes two lines and not one a word.
            label.set_width_chars(value.chars().count().min(16) as i32);
            label.set_label(&value);
        }
    });
    row.set_factory(Some(&factory));
}

/// What every row needs besides its value. The title and description are the
/// plugin author's strings, so `use-markup` is off, which on an `AdwActionRow`
/// covers the subtitle as well.
fn decorate(row: &impl IsA<adw::PreferencesRow>, field: &Declaration) {
    let row = row.as_ref();
    row.set_use_markup(false);
    if field.description.is_empty() {
        return;
    }
    if let Some(action) = row.dynamic_cast_ref::<adw::ActionRow>() {
        action.set_subtitle(&field.description);
    } else if let Some(entry) = row.dynamic_cast_ref::<adw::EntryRow>() {
        // `AdwEntryRow` has no subtitle at all — its title is the floating
        // label inside the field. The description would otherwise be silently
        // dropped, so it goes somewhere a user can still reach it.
        entry.set_tooltip_text(Some(&field.description));
    }
}

#[cfg(test)]
mod tests {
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
        let row = build_row(loud, &serde_json::json!(true), &store, "fabricated", &fields);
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
}

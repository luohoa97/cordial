use super::*;
use cordial_shell::settings_table::SETTINGS;

fn rows(under: &gtk::Widget, found: &mut Vec<adw::PreferencesRow>) {
    let mut next = under.first_child();
    while let Some(widget) = next {
        found.extend(widget.downcast_ref::<adw::PreferencesRow>().cloned());
        rows(&widget, found);
        next = widget.next_sibling();
    }
}

fn all_of<T: IsA<gtk::Widget>>(under: &gtk::Widget) -> Vec<T> {
    let mut found = Vec::new();
    let mut next = under.first_child();
    while let Some(widget) = next {
        found.extend(widget.downcast_ref::<T>().cloned());
        found.extend(all_of::<T>(&widget));
        next = widget.next_sibling();
    }
    found
}

/// Runs the main loop for `ms`, then until what was queued for idle has run: on a loaded
/// machine one frame can outlast `ms`, and idle work such as the flag list waits behind it.
fn pump(ms: u64) {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < until {
        glib::MainContext::default().iteration(false);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let done = Rc::new(std::cell::Cell::new(false));
    let ran = done.clone();
    glib::idle_add_local_once(move || ran.set(true));
    while !done.get() {
        glib::MainContext::default().iteration(true);
    }
}

/// At the usual text size and at twice it, on every page: the dialog fits
/// its window and every row says which value is chosen.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn settings_open_on_general_fit_and_show_every_value_whole() {
    adw::init().unwrap();
    for text in [96, 192] {
        gtk::Settings::default().unwrap().set_gtk_xft_dpi(text * 1024);
        let parent = adw::Window::builder().default_width(1024).default_height(800).build();
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
        parent.present();
        dialog.present(Some(&parent));
        pump(600);
        assert_eq!(dialog.visible_page_name().as_deref(), Some("general"));
        for page in ["general", "graphics", "roblox", "version", "vr", "plugins", "fastflags"] {
            dialog.set_visible_page_name(page);
            if dialog.visible_page_name().as_deref() != Some(page) {
                assert_eq!(page, "vr", "every other page is always there");
                continue;
            }
            pump(400);
            let shown = dialog.visible_page().unwrap();
            // A collapsed row's contents have to fit as well.
            for row in all_of::<adw::ExpanderRow>(shown.upcast_ref()) {
                row.set_expanded(true);
            }
            pump(400);
            // Graphics card is hidden, and empty, until there is a second card.
            for row in all_of::<adw::ComboRow>(shown.upcast_ref()).iter().filter(|r| r.is_mapped()) {
                let chosen = row.selected_item().and_downcast::<gtk::StringObject>().unwrap().string();
                let labels = all_of::<gtk::Label>(row.upcast_ref());
                let value = labels.iter().find(|l| l.is_mapped() && l.label() == chosen);
                let value = value.unwrap_or_else(|| panic!("{} does not show {chosen}", row.title()));
                assert!(!value.layout().is_ellipsized(), "{}: {chosen} is cut", row.title());
            }
            for row in all_of::<adw::ActionRow>(shown.upcast_ref()) {
                for label in all_of::<gtk::Label>(row.upcast_ref()) {
                    let cut = label.is_mapped() && label.layout().is_ellipsized();
                    assert!(!cut, "{page} at {text}: \"{}\" is cut", label.label());
                }
            }
            // Not what the dialog says it needs: it hides that it is too small.
            let sheet = dialog.child().unwrap();
            let mut content: Vec<gtk::Widget> =
                all_of::<gtk::Label>(sheet.upcast_ref()).into_iter().map(Cast::upcast).collect();
            content.extend(all_of::<gtk::Button>(sheet.upcast_ref()).into_iter().map(Cast::upcast));
            // An entry row also places the title it is not showing.
            content.retain(|w| w.is_mapped() && w.ancestor(adw::EntryRow::static_type()).is_none());
            for widget in &content {
                let at = widget.compute_bounds(&sheet).unwrap();
                let fits = at.x() + at.width() <= sheet.width() as f32 + 1.0;
                assert!(fits, "{page} at {text}: {widget:?} {:?} goes past the edge: {at:?}", widget.css_classes());
            }
        }

        // A pasted list is the whole document: there is nothing before it.
        let page = dialog.visible_page().unwrap();
        let editor = all_of::<gtk::TextView>(page.upcast_ref()).remove(0);
        editor.buffer().insert_at_cursor(r#"{"FFlagA": "True"}"#);
        assert!(all_of::<gtk::Label>(page.upcast_ref()).iter().any(|l| l.label() == "1 override."));
        dialog.force_close();
        parent.destroy();
    }
}

/// A name the installed build and Roblox's settings both lack is named under the editor, and a
/// list they know is not remarked on. A stand-in build of a few bytes, so no real one is needed.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_flag_name_nothing_knows_is_pointed_out_and_still_saves() {
    let home = tempfile::tempdir().unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", home.path().join("data"));
        std::env::set_var("XDG_CACHE_HOME", home.path().join("cache"));
        std::env::remove_var("CORDIAL_FLAGS");
        std::env::remove_var("CORDIAL_APK");
    }
    let build = cordial_update::store::root().join("2.749.0.1427");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join("libroblox.so"), b"\0DebugDisplayFPS\0").unwrap();
    let cache = cordial_update::install::cache_root();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("enginesettings.json"), r#"{"applicationSettings": {}}"#).unwrap();

    adw::init().unwrap();
    let parent = adw::Window::builder().default_width(1024).default_height(800).build();
    let config = Rc::new(RefCell::new(ShellConfig::default()));
    let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
    parent.present();
    dialog.present(Some(&parent));
    dialog.set_visible_page_name("fastflags");
    pump(600);
    let page = dialog.visible_page().unwrap();
    let editor = all_of::<gtk::TextView>(page.upcast_ref()).remove(0);
    let note = || {
        all_of::<gtk::Label>(page.upcast_ref())
            .into_iter()
            .find(|l| l.is_visible() && l.label().starts_with("Not found in"))
    };

    editor.buffer().set_text(r#"{"FFlagDebugDisplayFPS": "True", "FFlagInvented": "True"}"#);
    pump(1500);
    let said = note().expect("an invented name is pointed out").label();
    assert!(said.contains("2.749.0.1427") && said.ends_with(": FFlagInvented"), "{said}");
    let apply = all_of::<gtk::Button>(page.upcast_ref()).into_iter().find(|b| b.label().as_deref() == Some("Apply"));
    assert!(apply.unwrap().is_sensitive(), "a hint never stops a save");

    editor.buffer().set_text(r#"{"FFlagDebugDisplayFPS": "True"}"#);
    assert!(note().is_none(), "the old answer is not left up while the next one is worked out");
    pump(1500);
    assert!(note().is_none(), "a list that is all known has nothing said about it");
    dialog.force_close();
    parent.destroy();
}

/// Settings on the FastFlags page, over a throwaway profile holding these two files.
struct FlagsPage {
    _home: tempfile::TempDir,
    window: adw::Window,
    config: Rc<RefCell<ShellConfig>>,
    dialog: adw::PreferencesDialog,
    flags: PathBuf,
    off: PathBuf,
    presets: PathBuf,
}

fn flags_page(used: &str, off: &str) -> FlagsPage {
    use cordial_plugins::flag_document as fd;
    let home = tempfile::tempdir().unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", home.path().join("data"));
        std::env::set_var("XDG_CACHE_HOME", home.path().join("cache"));
        std::env::remove_var("CORDIAL_FLAGS");
        std::env::remove_var("CORDIAL_APK");
    }
    let config = Rc::new(RefCell::new(ShellConfig::default()));
    let profile = cordial_shell::profile::dir(&config.borrow().profile).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    let flags = fd::path_in(&profile);
    std::fs::write(&flags, used).unwrap();
    std::fs::write(fd::off_path(&flags), off).unwrap();

    adw::init().unwrap();
    let window = adw::Window::builder().default_width(1024).default_height(800).build();
    let config_path = home.path().join("config/cordial/shell.json");
    let presets = config_path.with_file_name("flag-presets");
    let dialog = build_preferences_window(&window, config.clone(), Rc::new(config_path));
    window.present();
    dialog.present(Some(&window));
    dialog.set_visible_page_name("fastflags");
    pump(600);
    let page = FlagsPage { _home: home, window, config, dialog, off: fd::off_path(&flags), flags, presets };
    // The page is mapped by its first layout, which a loaded machine may not have reached
    // yet. The flag list is queued from that map, so wait for it and then let it run.
    while !page.find::<gtk::TextView>().first().is_some_and(|view| view.is_mapped()) {
        glib::MainContext::default().iteration(true);
    }
    pump(0);
    page
}

impl FlagsPage {
    fn find<T: IsA<gtk::Widget>>(&self) -> Vec<T> {
        all_of::<T>(self.dialog.visible_page().unwrap().upcast_ref())
    }

    fn editor(&self) -> gtk::TextBuffer {
        self.find::<gtk::TextView>().remove(0).buffer()
    }

    fn switch(&self, name: &str) -> adw::SwitchRow {
        let found = self.find::<adw::SwitchRow>().into_iter().find(|r| r.title() == name);
        found.unwrap_or_else(|| panic!("{name} has no switch"))
    }

    fn press(&self, label: &str) {
        let found = self.find::<gtk::Button>().into_iter().find(|b| b.label().as_deref() == Some(label));
        found.unwrap_or_else(|| panic!("no {label} button")).emit_clicked();
        pump(300);
    }

    /// The editor, then the two files, as name and value.
    fn holds(&self) -> [Vec<String>; 3] {
        let pairs = |text: String| -> Vec<String> {
            let read = cordial_plugins::flag_document::parse(&text).unwrap();
            read.into_iter().map(|(name, value)| format!("{name}={value}")).collect()
        };
        let editor = self.editor();
        let shown = editor.text(&editor.start_iter(), &editor.end_iter(), false).to_string();
        let file = |path: &PathBuf| std::fs::read_to_string(path).unwrap_or_default();
        [pairs(shown), pairs(file(&self.flags)), pairs(file(&self.off))]
    }
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_flag_switch_moves_it_between_the_files_and_never_over_unsaved_typing() {
    let page = flags_page(r#"{"FFlagA": "True", "FIntB": "1"}"#, r#"{"FFlagC": "False"}"#);
    assert!(page.switch("FFlagA").is_active() && !page.switch("FFlagC").is_active());

    let a = page.switch("FFlagA");
    a.set_active(false);
    pump(300);
    assert_eq!(page.holds(), [vec!["FIntB=1"], vec!["FIntB=1"], vec!["FFlagA=True", "FFlagC=False"]]);
    assert!(page.switch("FFlagA") == a && a.is_sensitive(), "a switch does not rebuild the list");
    page.switch("FFlagC").set_active(true);
    pump(300);
    assert_eq!(page.holds()[1], ["FFlagC=False", "FIntB=1"]);

    // Unsaved typing: nothing can be switched, so nothing is saved or lost behind it.
    page.editor().set_text(r#"{"FFlagA": "False", "FIntB": "1"}"#);
    pump(300);
    assert!(!page.switch("FIntB").is_sensitive() && !page.switch("FFlagA").is_sensitive());
    page.press("Apply");
    assert!(page.switch("FFlagA").is_sensitive() && page.switch("FFlagA").is_active());
    // Typed back while it was switched off: in use, and off the other list.
    assert_eq!(page.holds()[1], ["FFlagA=False", "FIntB=1"]);
    assert_eq!(page.holds()[2], Vec::<String>::new());

    // Clear all empties what is in use, can be undone, and leaves what is switched off.
    page.switch("FIntB").set_active(false);
    pump(300);
    page.press("Clear all");
    assert!(page.editor().can_undo() && !page.switch("FIntB").is_sensitive());
    page.press("Apply");
    assert_eq!(page.holds(), [vec![], vec![], vec!["FIntB=1"]]);
    assert!(!page.switch("FIntB").is_active());

    // Elsewhere and back with the files changed, and with Rosemary chosen.
    std::fs::write(&page.flags, r#"{"DFIntTaskSchedulerTargetFps": "144"}"#).unwrap();
    page.config.borrow_mut().game_runtime = Some("rosemary".into());
    page.dialog.set_visible_page_name("general");
    pump(300);
    page.dialog.set_visible_page_name("fastflags");
    pump(600);
    let fps = page.switch("DFIntTaskSchedulerTargetFps").subtitle().unwrap();
    assert!(fps.ends_with(frame_rate::ROSEMARY_CANNOT), "{fps}");

    // A damaged switched-off file stops the switches and is not written over.
    std::fs::write(&page.off, "{oops").unwrap();
    page.dialog.set_visible_page_name("general");
    pump(300);
    page.dialog.set_visible_page_name("fastflags");
    pump(600);
    assert!(!page.switch("DFIntTaskSchedulerTargetFps").is_sensitive());
    page.press("Apply");
    assert_eq!(std::fs::read_to_string(&page.off).unwrap(), "{oops");
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_flag_preset_is_saved_merged_replaced_and_deleted() {
    let page = flags_page(r#"{"FFlagA": "True"}"#, "{}");
    let top = || page.window.visible_dialog().unwrap();
    let in_top = |label: &str| {
        let found = all_of::<gtk::Button>(top().upcast_ref())
            .into_iter()
            .find(|b| b.label().as_deref() == Some(label) || b.tooltip_text().as_deref() == Some(label));
        found.unwrap_or_else(|| panic!("no {label} button")).emit_clicked();
        pump(400);
    };
    let answer = |response: &str| {
        let alert = top().downcast::<adw::AlertDialog>().expect("a question is being asked");
        let signal = glib::subclass::SignalId::lookup("response", adw::AlertDialog::static_type()).unwrap();
        alert.emit_with_details::<()>(signal, glib::Quark::from_str(response), &[&response]);
        alert.force_close();
        pump(400);
    };
    let save_as = |name: &str| {
        page.press("Presets…");
        in_top("Save current flags…");
        all_of::<gtk::Entry>(top().upcast_ref()).remove(0).set_text(name);
        answer("save");
    };

    save_as("Mine");
    let file = page.presets.join("Mine.json");
    let saved = || std::fs::read_to_string(&file).unwrap();
    assert!(saved().contains("FFlagA"));

    // A second save over the same name asks first.
    page.editor().set_text(r#"{"FFlagB": "True"}"#);
    page.press("Apply");
    save_as("Mine");
    assert!(saved().contains("FFlagA"), "not written before the answer");
    answer("cancel");
    assert!(saved().contains("FFlagA"));
    top().force_close();
    pump(400);

    page.press("Presets…");
    in_top("Apply…");
    answer("merge");
    assert_eq!(page.holds()[1], ["FFlagA=True", "FFlagB=True"]);
    page.press("Presets…");
    in_top("Apply…");
    answer("replace");
    assert_eq!(page.holds()[0], ["FFlagA=True"]);
    assert_eq!(page.holds()[1], ["FFlagA=True"]);

    // Replace with a preset that has nothing usable changes nothing.
    std::fs::write(&file, r#"{"FFlagA": "perhaps"}"#).unwrap();
    page.press("Presets…");
    in_top("Apply…");
    answer("replace");
    assert_eq!(page.holds()[1], ["FFlagA=True"]);

    page.press("Presets…");
    in_top("Delete");
    answer("delete");
    assert!(!file.exists());
}

/// Hundreds of flags: the page still answers, and a switch does not build them all again.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn five_hundred_flags_are_listed_without_holding_up_the_page() {
    let many: Vec<String> = (0..500).map(|n| format!("\"FFlagMany{n:03}\": \"True\"")).collect();
    let started = std::time::Instant::now();
    let page = flags_page(&format!("{{{}}}", many.join(",")), "{}");
    eprintln!("opened with 500 flags in {:?}", started.elapsed());
    assert_eq!(page.find::<adw::SwitchRow>().len(), 500);
    let last = page.switch("FFlagMany499");
    let started = std::time::Instant::now();
    last.set_active(false);
    pump(0);
    while glib::MainContext::default().iteration(false) {}
    eprintln!("one switch took {:?}", started.elapsed());
    assert_eq!(page.holds()[2], ["FFlagMany499=True"]);
    assert!(page.switch("FFlagMany499") == last, "a switch does not rebuild the list");
}

/// The page names at the bottom stay whole at large text and in a narrow
/// window, and keep to one equal-width row wherever that row holds them.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn page_names_are_whole_at_every_text_size() {
    adw::init().unwrap();
    for (text, width) in [(96, 1024), (96, 360), (144, 1024), (144, 360), (192, 1024), (192, 360)] {
        gtk::Settings::default().unwrap().set_gtk_xft_dpi(text * 1024);
        let parent = adw::Window::builder().default_width(width).default_height(800).build();
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
        parent.present();
        dialog.present(Some(&parent));
        pump(600);
        let bar = all_of::<adw::ViewSwitcherBar>(dialog.upcast_ref()).remove(0);
        let switcher = all_of::<adw::ViewSwitcher>(bar.upcast_ref()).remove(0);
        let names: Vec<gtk::Label> =
            all_of::<gtk::Label>(switcher.upcast_ref()).into_iter().filter(|l| l.is_mapped()).collect();
        assert!(names.len() >= 6, "{} page names at {text}", names.len());
        let mut rows: Vec<i32> = Vec::new();
        for name in &names {
            assert!(!name.layout().is_ellipsized(), "{} is cut at {text} in {width}", name.label());
            let at = name.compute_bounds(&switcher).unwrap();
            assert!(at.x() >= 0.0 && at.x() + at.width() <= switcher.width() as f32, "{} {at:?}", name.label());
            assert!(at.y() + at.height() <= switcher.height() as f32, "{} is below the bar", name.label());
            if !rows.iter().any(|y| (y - at.y() as i32).abs() < 8) {
                rows.push(at.y() as i32);
            }
        }
        if text == 96 && width == 1024 {
            assert_eq!(rows.len(), 1, "a second row where one does");
        }
        dialog.force_close();
        parent.destroy();
    }
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_setting_rosemary_cannot_honour_has_a_row_that_greys_out_and_comes_back() {
    adw::init().unwrap();
    let parent = gtk::Window::new();
    let config = Rc::new(RefCell::new(ShellConfig::default()));
    let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
    // A dialog has no children to find until it is shown.
    parent.present();
    dialog.present(Some(&parent));
    let mut all = Vec::new();
    rows(dialog.upcast_ref(), &mut all);

    // A row with no name of its own answers with its type's, `AdwSwitchRow`.
    for name in all.iter().map(|r| r.widget_name()).filter(|n| !n.starts_with("Adw")) {
        let known = setting(&name).is_some() || name == frame_rate::NAME || name == lower_cpu::NAME;
        assert!(known, "a row is named {name}, which is not a setting");
    }
    // As a row that is dead for a reason of its own.
    let dead = all.iter().find(|r| r.widget_name() == "gamepad").unwrap();
    dead.set_sensitive(false);
    let greyed: Vec<_> = SETTINGS
        .iter()
        .map(|s| s.key)
        .chain([frame_rate::NAME, lower_cpu::NAME])
        .filter_map(|key| Some((key, rosemary_cannot(key)?)))
        .collect();
    for &(key, reason) in &greyed {
        let row = all.iter().find(|r| r.widget_name() == key);
        let row = row.unwrap_or_else(|| panic!("{key} has no row to grey out"));
        let row = row.downcast_ref::<adw::ActionRow>().expect("only an ActionRow has a subtitle for the reason");
        let before = (row.subtitle(), row.get_sensitive());
        apply_runtime_support(dialog.upcast_ref(), Some("rosemary"));
        assert!(!row.get_sensitive() && row.subtitle().unwrap().starts_with(reason), "{key}");
        apply_runtime_support(dialog.upcast_ref(), None);
        assert_eq!((row.subtitle(), row.get_sensitive()), before, "{key}");
    }

    assert!(!dead.get_sensitive(), "switching runtimes brought a dead switch to life");

    // Already chosen when Settings opens: nothing here touches the runtime,
    // so the dialog has to grey the rows itself. In this test because GTK
    // may only be used from the thread that initialised it.
    dialog.force_close();
    let config = ShellConfig { game_runtime: Some("rosemary".into()), ..Default::default() };
    let config = Rc::new(RefCell::new(config));
    let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
    dialog.present(Some(&parent));
    let mut all = Vec::new();
    rows(dialog.upcast_ref(), &mut all);
    // The Frame rate row fills itself in each time its page is shown, so look
    // after leaving the page and coming back.
    for page in ["graphics", "fastflags", "graphics"] {
        dialog.set_visible_page_name(page);
        pump(300);
    }
    for (key, reason) in greyed {
        let row = all.iter().find(|r| r.widget_name() == key).and_then(|r| r.downcast_ref::<adw::ActionRow>());
        let row = row.unwrap_or_else(|| panic!("{key} has no row to grey out"));
        assert!(key != frame_rate::NAME || row.is_mapped(), "its page was never shown");
        assert!(!row.get_sensitive() && row.subtitle().unwrap().starts_with(reason), "{key} at open");
    }
}

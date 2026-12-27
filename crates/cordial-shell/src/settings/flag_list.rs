//! The profile's flags listed under the FastFlags editor, a switch each, with what
//! this project knows about some of them. Switching moves a flag between
//! `flags.json` and `flags-off.json` (`flag_document::switch`).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordial_plugins::flag_document as fd;
use cordial_shell::settings_table::setting;
use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::ShellConfig;

use super::frame_rate;

/// Only flags whose effect this repository documents or has measured (docs/fastflags.md,
/// docs/nvidia.md, docs/analysis/, ADR-005): name, what it does and costs, and whether to say
/// when a change applies, which there is no point in for one that does nothing.
const KNOWN: &[(&str, &str, bool)] = &[
    ("CordialDeviceProfile", "The kind of device Cordial says it is.", true),
    ("CordialGraphicsBackend", "Vulkan or OpenGL ES, like General, Graphics.", true),
    ("CordialPresentMode", "How frames reach your screen, like General, Frame pacing.", true),
    ("DFFlagTextureQualityOverrideEnabled", "Does nothing: Roblox 2.749 no longer has it.", false),
    (
        "DFIntEstimatedGmaSafeVideoMemoryMB",
        "Did not change the video memory Roblox reports, on one NVIDIA card.",
        false,
    ),
    (
        frame_rate::FLAG,
        "The frame rate Roblox aims for. Above 60 on a 60 Hz screen, one test got far fewer frames.",
        true,
    ),
    ("DFIntTextureQualityOverride", "Does nothing: Roblox 2.749 no longer has it.", false),
    (
        "FFlagDebugDisableDRS",
        "Stops Roblox lowering the 3D resolution for a moment at 200% scale and up. The 80% limit there stays.",
        true,
    ),
    ("FFlagUserLaunchedWithBloxstrap", "True tells games your launcher supports BloxstrapRPC, for Discord.", true),
    ("FIntDebugForceMSAASamples", "4 smooths edges at graphics quality 8 too. Uses more of the graphics card.", true),
    ("FIntTaskSchedulerAutoThreadLimit", "No change measured in Roblox's threads or CPU use.", false),
    ("FIntTaskSchedulerTargetFps", "Does nothing: the frame rate flag starts with DF.", false),
    ("FLogGraphics", "Graphics lines in Roblox's log. 0 turns them off.", true),
    ("FLogNativeDM", "A log channel. Give it a word such as Verbose: a number silences it.", true),
    ("FStringDebugGraphicsPreferredBackend", "Does nothing. Choose under General, Graphics.", false),
    (
        "FStringGraphicsTextureManager2DenyPattern2",
        "\".*\" turns off Roblox's newer texture loading. Loading was visibly slower when tried.",
        true,
    ),
];

/// Why Cordial (rosemary) does nothing with `name`, where that is documented (ADR-071).
fn rosemary_ignores(name: &str) -> Option<&'static str> {
    match name {
        frame_rate::FLAG => Some(frame_rate::ROSEMARY_CANNOT),
        "FFlagDebugDisplayFPS" => Some("Nothing visible happens with Cordial (rosemary)."),
        "CordialGraphicsBackend" => setting("graphics").and_then(|s| s.rosemary_cannot),
        "CordialPresentMode" => setting("present_mode").and_then(|s| s.rosemary_cannot),
        _ => None,
    }
}

fn subtitle(name: &str, value: &str, rosemary: bool) -> String {
    // A list can run to thousands of characters; the box has all of it.
    let mut text = match value.char_indices().nth(60) {
        Some((at, _)) => format!("{}…", &value[..at]),
        None if value.is_empty() => "(empty)".to_string(),
        None => value.to_string(),
    };
    let known = KNOWN.iter().find(|k| k.0 == name);
    if let Some((_, about, _)) = known {
        text = format!("{text}\n{about}");
    }
    match rosemary_ignores(name).filter(|_| rosemary) {
        Some(reason) => format!("{text}\n{reason}"),
        None if known.is_some_and(|k| k.2) => {
            // Rosemary is handed its flags at Play and at no other time.
            let live = name.starts_with("DF") && !rosemary;
            format!("{text} {}", if live { "Changes apply while playing." } else { super::NEXT_LAUNCH })
        }
        None => text,
    }
}

/// Every flag in either file, with its value and whether it is on.
type Listed = BTreeMap<String, (String, bool)>;

/// The two files as one list, then whether `flags` could be read, then why the switched-off
/// file could not be. A name in both is on, which is how Roblox gets it.
fn listed(flags: &Path) -> (Listed, bool, Option<String>) {
    let off_path = fd::off_path(flags);
    let off = fd::read(&off_path);
    let used = fd::read(flags);
    let readable = used.is_ok();
    let mut all = Listed::new();
    let error = match off {
        Ok(off) => {
            all.extend(off.into_iter().map(|(name, value)| (name, (value, false))));
            None
        }
        Err(e) => Some(format!("{}: {e}", off_path.display())),
    };
    all.extend(used.unwrap_or_default().into_iter().map(|(name, value)| (name, (value, true))));
    (all, readable, error)
}

/// Weak references to the widgets, which hold this in their signal handlers.
struct List {
    flags: PathBuf,
    config: Rc<RefCell<ShellConfig>>,
    group: glib::WeakRef<adw::PreferencesGroup>,
    rows: glib::WeakRef<gtk::ListBox>,
    editor: glib::WeakRef<gtk::TextView>,
    /// What the rows were built from, so they are built again only when it differs: a switch
    /// must not rebuild hundreds of rows and lose the scroll position.
    built: RefCell<Option<(Listed, bool)>>,
    queued: Cell<bool>,
}

impl List {
    /// Refresh once the current signal is over, however many asked.
    fn queue(self: &Rc<Self>) {
        if !self.queued.replace(true) {
            let list = self.clone();
            glib::idle_add_local_once(move || {
                list.queued.set(false);
                list.refresh();
            });
        }
    }

    fn refresh(self: &Rc<Self>) {
        let (Some(group), Some(rows), Some(editor)) =
            (self.group.upgrade(), self.rows.upgrade(), self.editor.upgrade())
        else {
            return;
        };
        let (flags, readable, off_error) = listed(&self.flags);
        let runtime = self.config.borrow().game_runtime.clone();
        let rosemary = crate::launch::effective_runtime(runtime.as_deref()) == Some("rosemary");
        group.set_visible(!flags.is_empty() || off_error.is_some());
        let now = Some((flags, rosemary));
        if *self.built.borrow() != now {
            rows.remove_all();
            for (name, (value, on)) in now.iter().flat_map(|(flags, _)| flags) {
                rows.append(&self.row(name, value, *on, rosemary));
            }
            self.built.replace(now);
        }
        // With unsaved typing, a switch would either throw it away or save it unasked.
        let unsaved = editor.buffer().is_modified() || !readable;
        rows.set_sensitive(!unsaved && off_error.is_none());
        group.set_description(Some(&match off_error {
            Some(e) => glib::markup_escape_text(&format!("Fix or delete this file to use the switches. {e}")),
            None if unsaved => "Press Apply to use the switches.".into(),
            None => "Switch a flag off to keep it for later. Clear all leaves switched-off flags here.".into(),
        }));
    }

    fn row(self: &Rc<Self>, name: &str, value: &str, on: bool, rosemary: bool) -> adw::SwitchRow {
        let row = adw::SwitchRow::builder().use_markup(false).active(on).build();
        row.set_title(name);
        row.set_subtitle(&subtitle(name, value, rosemary));
        let (list, name) = (self.clone(), name.to_string());
        row.connect_active_notify(move |row| list.switched(&name, row));
        row
    }

    fn switched(self: &Rc<Self>, name: &str, row: &adw::SwitchRow) {
        let on = row.is_active();
        match fd::switch(&self.flags, name, on).and_then(|()| fd::read(&self.flags)) {
            Ok(saved) => {
                if let Some(flag) = self.built.borrow_mut().as_mut().and_then(|(flags, _)| flags.get_mut(name)) {
                    flag.1 = on;
                }
                if let Some(editor) = self.editor.upgrade() {
                    super::fastflags::show_saved(&editor.buffer(), &saved);
                }
            }
            Err(e) => {
                if let Some(dialog) =
                    row.ancestor(adw::PreferencesDialog::static_type()).and_downcast::<adw::PreferencesDialog>()
                {
                    dialog.add_toast(super::plain_toast(&format!("Could not save: {e}")));
                }
                // Back to what the files say.
                self.built.replace(None);
                self.queue();
            }
        }
    }
}

/// The group under the editor. Filled when the page is shown, not when Settings opens.
// ponytail: a plain ListBox, about 0.1 s for 500 flags and 0.4 s for 2000 in a debug build.
// A ListView with its own scroller if lists ever get there.
pub(super) fn build_group(
    flags: PathBuf,
    editor: &gtk::TextView,
    config: Rc<RefCell<ShellConfig>>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Your flags").visible(false).build();
    let rows = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    rows.add_css_class("boxed-list");
    group.add(&rows);
    let list = Rc::new(List {
        flags,
        config,
        group: group.downgrade(),
        rows: rows.downgrade(),
        editor: editor.downgrade(),
        built: RefCell::new(None),
        queued: Cell::new(false),
    });
    {
        let list = list.clone();
        editor.connect_map(move |_| list.queue());
    }
    // Every save ends by marking the box unmodified, and typing marks it modified.
    editor.buffer().connect_modified_changed(move |_| list.queue());
    group
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_both_files_and_a_name_in_both_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let flags = dir.path().join("flags.json");
        std::fs::write(&flags, r#"{"FFlagA": "True", "FIntBoth": "2"}"#).unwrap();
        std::fs::write(fd::off_path(&flags), r#"{"FFlagOff": "False", "FIntBoth": "1"}"#).unwrap();
        let (all, readable, error) = listed(&flags);
        assert!(readable && error.is_none());
        assert_eq!(all["FFlagA"], ("True".into(), true));
        assert_eq!(all["FFlagOff"], ("False".into(), false));
        assert_eq!(all["FIntBoth"], ("2".into(), true));

        std::fs::write(fd::off_path(&flags), "{oops").unwrap();
        let (all, _, error) = listed(&flags);
        assert_eq!(all.len(), 2);
        assert!(error.unwrap().contains("flags-off.json"));
    }

    #[test]
    fn a_row_says_its_value_what_is_known_and_when_it_applies() {
        assert_eq!(subtitle("FFlagNobodyKnows", "True", false), "True");
        assert_eq!(subtitle("FFlagNobodyKnows", "True", true), "True");

        let fps = subtitle(frame_rate::FLAG, "144", false);
        assert!(fps.starts_with("144\nThe frame rate") && fps.ends_with("Changes apply while playing."), "{fps}");
        let msaa = subtitle("FIntDebugForceMSAASamples", "4", false);
        assert!(msaa.ends_with(super::super::NEXT_LAUNCH), "{msaa}");
        let inert = subtitle("DFIntTextureQualityOverride", "3", false);
        assert!(inert.ends_with("no longer has it."), "{inert}");

        let ignored = subtitle(frame_rate::FLAG, "144", true);
        assert!(ignored.ends_with(&format!("\n{}", frame_rate::ROSEMARY_CANNOT)), "{ignored}");
        for name in ["CordialGraphicsBackend", "CordialPresentMode", "FFlagDebugDisplayFPS"] {
            let reason = rosemary_ignores(name).expect(name);
            assert!(subtitle(name, "True", true).ends_with(reason), "{name}");
            assert!(!subtitle(name, "True", false).contains(reason), "{name}");
        }
    }

    #[test]
    fn a_long_value_is_cut_and_every_known_flag_is_listed_once() {
        let long = "é".repeat(5000);
        assert_eq!(subtitle("FStringX", &long, false), format!("{}…", "é".repeat(60)));
        assert_eq!(subtitle("FStringX", "", false), "(empty)");
        let names: std::collections::HashSet<_> = KNOWN.iter().map(|k| k.0).collect();
        assert_eq!(names.len(), KNOWN.len());
    }
}

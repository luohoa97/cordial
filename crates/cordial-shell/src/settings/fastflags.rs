//! The FastFlags page: the profile's flags.json edited as text, with highlighting and import.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::ShellConfig;

use super::notice;

/// The colour tags the FastFlags editor paints with, in scanner order. A list
/// because every user walks the whole set.
type HighlightTags = std::rc::Rc<Vec<(cordial_shell::json_highlight::Token, gtk::TextTag)>>;

fn highlight_tags(buffer: &gtk::TextBuffer) -> HighlightTags {
    use cordial_shell::json_highlight::Token;
    let table = buffer.tag_table();
    let tags: Vec<_> = [Token::Key, Token::Str, Token::Number, Token::Keyword, Token::Punct]
        .into_iter()
        .map(|token| {
            let tag = gtk::TextTag::new(None);
            table.add(&tag);
            (token, tag)
        })
        .collect();
    std::rc::Rc::new(tags)
}

/// Repaint the tags for the theme. Two palettes of Adwaita's colours, dark ends
/// on light backgrounds and light ends on dark, as no one colour reads well on
/// both.
fn recolour(tags: &HighlightTags, dark: bool) {
    use cordial_shell::json_highlight::Token;
    for (token, tag) in tags.iter() {
        let colour = match (token, dark) {
            // The flag name, and the one thing somebody is scanning for.
            (Token::Key, false) => "#1a5fb4",
            (Token::Key, true) => "#99c1f1",
            (Token::Str, false) => "#26a269",
            (Token::Str, true) => "#8ff0a4",
            (Token::Number, false) => "#c64600",
            (Token::Number, true) => "#ffbe6f",
            (Token::Keyword, false) => "#813d9c",
            (Token::Keyword, true) => "#dc8add",
            // Structure recedes: braces and commas carry no information once
            // you can see the shape, so they are dimmed rather than coloured.
            (Token::Punct, false) => "#9a9996",
            (Token::Punct, true) => "#77767b",
        };
        tag.set_foreground(Some(colour));
    }
}

/// Recolour the whole buffer: at this size tracking changed lines would only
/// add stale-colour bugs.
fn apply_highlight(buffer: &gtk::TextBuffer, tags: &HighlightTags) {
    let (start, end) = buffer.bounds();
    for (_, tag) in tags.iter() {
        buffer.remove_tag(tag, &start, &end);
    }
    let text = buffer.text(&start, &end, false).to_string();
    for (from, to, token) in cordial_shell::json_highlight::spans(&text) {
        if let Some((_, tag)) = tags.iter().find(|(t, _)| *t == token) {
            buffer.apply_tag(tag, &buffer.iter_at_offset(from as i32), &buffer.iter_at_offset(to as i32));
        }
    }
}

/// Everything in the box.
fn buffer_text(buffer: &gtk::TextBuffer) -> String {
    buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
}

/// The box, filled from the file and filled again each time the page is shown.
fn editor_view(path: Option<PathBuf>) -> gtk::TextView {
    let view = gtk::TextView::builder()
        .monospace(true)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .build();
    let existing = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    view.buffer().set_text(shown(&existing));
    view.buffer().set_modified(false);
    // General's Frame rate row writes this file too, so Apply on a box filled
    // before it did would undo the choice. Unsaved typing is kept instead.
    if let Some(path) = path {
        view.connect_map(move |view| {
            if !view.buffer().is_modified() {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    view.buffer().set_text(shown(&text));
                    view.buffer().set_modified(false);
                }
            }
        });
    }
    view
}

/// Colour tags, made once and recoloured when the theme flips, since a
/// `TextTag` holds a literal colour and does not follow the palette.
fn wire_live_check(view: &gtk::TextView, status_label: &gtk::Label, apply: &gtk::Button) {
    let tags = highlight_tags(&view.buffer());
    {
        let buffer = view.buffer();
        let tags = tags.clone();
        adw::StyleManager::default().connect_dark_notify(move |manager| {
            recolour(&tags, manager.is_dark());
            apply_highlight(&buffer, &tags);
        });
    }
    recolour(&tags, adw::StyleManager::default().is_dark());

    // One handler for both jobs, because they answer the same question about
    // the same text and running them apart would let the colours and the
    // status disagree for a keystroke.
    let refresh = {
        let tags = tags.clone();
        let status_label = status_label.clone();
        let apply = apply.clone();
        move |buffer: &gtk::TextBuffer| {
            apply_highlight(buffer, &tags);
            let text = buffer_text(buffer);
            status_label.remove_css_class("error");
            match cordial_plugins::flag_document::parse(&text) {
                Ok(values) => {
                    status_label.add_css_class("dim-label");
                    status_label.set_label(&match values.len() {
                        0 => "No overrides. The engine's own defaults apply.".to_string(),
                        1 => "1 override.".to_string(),
                        n => format!("{n} overrides."),
                    });
                    apply.set_sensitive(true);
                }
                Err(e) => {
                    status_label.remove_css_class("dim-label");
                    status_label.add_css_class("error");
                    status_label.set_label(&e);
                    // Insensitive, so that the button need not be pressed to
                    // learn that nothing would be written.
                    apply.set_sensitive(false);
                }
            }
        }
    };
    view.buffer().connect_changed({
        let refresh = refresh.clone();
        move |buffer| refresh(buffer)
    });
    refresh(&view.buffer());
}

/// Import merges into the box's contents, saved or not, and saves at once,
/// unlike typing, which waits for Apply. Per entry, so one refused value costs
/// that flag only (`flag_document::import`).
fn wire_import(
    import: &gtk::Button,
    view: &gtk::TextView,
    dialog: &adw::PreferencesDialog,
    profile_dir: Option<PathBuf>,
) {
    let view = view.clone();
    let dialog = dialog.clone();
    import.connect_clicked(move |button| {
        let Some(dir) = profile_dir.clone() else {
            dialog.add_toast(adw::Toast::new("There is no profile directory to save into."));
            return;
        };
        let parent = button.root().and_downcast::<gtk::Window>();
        let json = gtk::FileFilter::new();
        json.set_name(Some("Flag lists (JSON)"));
        json.add_suffix("json");
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&json);
        let view = view.clone();
        let dialog = dialog.clone();
        gtk::FileDialog::builder().title("Import FastFlags").filters(&filters).build().open(
            parent.as_ref(),
            gtk::gio::Cancellable::NONE,
            move |result| {
                // A dismissed picker is an error result too.
                let Ok(file) = result else { return };
                let Some(source) = file.path() else {
                    dialog.add_toast(adw::Toast::new("That file has no path Cordial can read."));
                    return;
                };
                import_flags_file(&view, &dialog, &dir, &source);
            },
        );
    });
}

/// The Apply button: save the box as it stands, or say why not.
fn apply_flags(view: &gtk::TextView, dialog: &adw::PreferencesDialog, profile_dir: Option<&Path>) {
    let buffer = view.buffer();
    let text = buffer_text(&buffer);
    let Some(dir) = profile_dir else {
        dialog.add_toast(adw::Toast::new("There is no profile directory to save into."));
        return;
    };
    match cordial_plugins::flag_document::parse(&text) {
        // Named, because "invalid JSON" against a long paste makes
        // somebody bisect their own document by hand.
        Err(e) => dialog.add_toast(adw::Toast::new(&format!("Not saved — {e}"))),
        Ok(values) => {
            let target = cordial_plugins::flag_document::path_in(dir);
            match cordial_plugins::flag_document::write(&target, &values) {
                Err(e) => dialog.add_toast(adw::Toast::new(&format!("Could not save: {e}"))),
                Ok(()) => {
                    // Show what was written, pretty-printed, so the editor and
                    // the file agree.
                    if let Ok(pretty) = serde_json::to_string_pretty(&values) {
                        buffer.set_text(shown(&format!("{pretty}\n")));
                    }
                    buffer.set_modified(false);
                    dialog.add_toast(adw::Toast::new(&format!(
                        "Saved {} flag{}. DF flags apply now, others at the next launch.",
                        values.len(),
                        if values.len() == 1 { "" } else { "s" }
                    )));
                }
            }
        }
    }
}

/// "FastFlags": the user's `flags.json` as text. Text rather than a row per
/// flag, since Roblox publishes no flag types. The format is Bloxstrap's
/// (`flags::read_layer`).
pub(super) fn build_fastflags_page(
    config: Rc<RefCell<ShellConfig>>,
    dialog: &adw::PreferencesDialog,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("FastFlags")
        .name("fastflags")
        .icon_name("preferences-system-symbolic")
        .build();

    let profile = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile).ok();
    let path = profile_dir.as_ref().map(|d| cordial_plugins::flag_document::path_in(d));

    // The buttons stay under the editor: in the group's header suffix they
    // squeeze the title and stretch to its height.
    let group = adw::PreferencesGroup::builder()
        .title("Engine flag overrides")
        .description(
            "The same format Bloxstrap uses, so a list pastes straight in, and Import reads a \
             Bloxstrap, Fishstrap or Sober list from a file. Flags that start with DF reach \
             a running game, the others apply the next time you press Play.",
        )
        .build();

    let import = gtk::Button::with_label("Import…");
    let clear = gtk::Button::with_label("Clear all");
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");

    let view = editor_view(path.clone());

    // Only the framed editor in the card; the path is a caption below.
    let scroller = gtk::ScrolledWindow::builder().child(&view).min_content_height(280).vexpand(true).build();
    scroller.add_css_class("card");
    group.add(&scroller);

    let where_label = gtk::Label::builder()
        .label(match &path {
            Some(p) => format!("Saved in {}", p.display()),
            None => format!("No profile directory for {profile:?}, so nothing can be saved."),
        })
        .wrap(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    where_label.add_css_class("dim-label");
    where_label.add_css_class("caption");

    // Validity is shown as you type, not found by a save that fails.
    let status_label = gtk::Label::builder().wrap(true).xalign(0.0).build();
    status_label.add_css_class("caption");

    let status_column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    status_column.append(&status_label);
    status_column.append(&where_label);

    // Under the path and not beside it: with large text the two together were
    // wider than Settings, and every page of it then went off its right edge,
    // close button included.
    let actions = gtk::Box::builder().spacing(6).halign(gtk::Align::End).build();
    actions.append(&import);
    actions.append(&clear);
    actions.append(&apply);

    let footer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).build();
    footer.append(&status_column);
    footer.append(&actions);
    group.add(&footer);
    page.add(&group);

    wire_live_check(&view, &status_label, &apply);

    wire_import(&import, &view, dialog, profile_dir.clone());
    {
        let view = view.clone();
        clear.connect_clicked(move |_| {
            // Only the box. Nothing is written until Apply, so a mis-click is
            // one undo away rather than a file that is already gone.
            view.buffer().set_text("");
        });
    }
    {
        let view = view.clone();
        let dialog = dialog.clone();
        apply.connect_clicked(move |_| apply_flags(&view, &dialog, profile_dir.as_deref()));
    }

    page
}

/// The Import button's body: read `source`, merge it into the editor's
/// document, save and report. The decisions are `flag_document`'s.
fn import_flags_file(view: &gtk::TextView, dialog: &adw::PreferencesDialog, profile_dir: &Path, source: &Path) {
    use cordial_plugins::flag_document as fd;

    let text = match std::fs::read_to_string(source) {
        Ok(t) => t,
        Err(e) => {
            dialog.add_toast(adw::Toast::new(&format!("Could not read {}: {e}", source.display())));
            return;
        }
    };
    let imported = match fd::import(&text) {
        Ok(i) => i,
        Err(e) => {
            dialog.add_toast(adw::Toast::new(&format!("Nothing imported: {e}")));
            return;
        }
    };
    let buffer = view.buffer();
    let current = buffer_text(&buffer);
    // The box may hold a document that does not parse; merging into it would
    // discard whatever is wrong with it.
    let mut flags = match fd::parse(&current) {
        Ok(f) => f,
        Err(e) => {
            dialog.add_toast(adw::Toast::new(&format!("Fix the editor first, then import: {e}")));
            return;
        }
    };
    let (added, changed) = fd::merge(&mut flags, &imported.flags);
    if let Err(e) = fd::write(&fd::path_in(profile_dir), &flags) {
        dialog.add_toast(adw::Toast::new(&format!("Could not save: {e}")));
        return;
    }
    if let Ok(pretty) = serde_json::to_string_pretty(&flags) {
        buffer.set_text(shown(&format!("{pretty}\n")));
    }
    buffer.set_modified(false);
    let summary = format!("{} DF flags apply now, others at the next launch.", fd::summary(&imported, added, changed));
    if imported.skipped.is_empty() && imported.unrecognised.is_empty() {
        dialog.add_toast(adw::Toast::new(&summary));
        return;
    }
    // Skipped entries are named, in a dialog rather than a toast: a toast is
    // gone in a few seconds and the list is the part somebody has to act on.
    let mut body = String::new();
    if !imported.skipped.is_empty() {
        body.push_str(&format!("Not imported:\n{}", fd::describe_skipped(&imported)));
    }
    if !imported.unrecognised.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&format!(
            "Imported, but these do not start with a FastFlag prefix, so check the spelling:\n{}",
            imported.unrecognised.join("\n")
        ));
    }
    notice(dialog, &summary, &body);
}

/// `text` as the box shows it: nothing at all when there are no overrides. With
/// `{}` in the box, a list pasted at the cursor landed after it, and two
/// documents in a row do not parse.
fn shown(text: &str) -> &str {
    if text.trim() == "{}" {
        ""
    } else {
        text
    }
}

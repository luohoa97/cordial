//! The FastFlags page: the profile's flags.json edited as text, with highlighting and import.

use std::cell::RefCell;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::ShellConfig;

/// "FastFlags" — the user's own `flags.json`, edited as text.
///
/// **A sixth page, in a window that was cut from seven to five.** That
/// reduction was reported as "why are there so many tabs" and the rule it
/// established is the one applied here: Appearance and Get Plugins went
/// because neither was a *destination* -- nobody opens Settings to change a
/// theme. FastFlags is the opposite. Somebody who has a flag list from a video
/// or a Discord message came here for exactly this and nothing else, and
/// burying a JSON editor inside another page would put it behind a scroll.
///
/// **Text rather than a row per flag.** The flags people actually use arrive as
/// a block of JSON copied from somewhere, so the paste is the interaction. A
/// typed editor would mean transcribing forty lines by hand, and would have to
/// know every flag's type -- which nothing here does, and which Roblox does not
/// publish.
///
/// The format is Bloxstrap's because it is already Cordial's:
/// `flags::read_layer` has always taken a flat object of name to value. That is
/// asserted in `flags::tests::a_bloxstrap_style_document_parses` rather than
/// claimed here.
/// The colour tags the FastFlags editor paints with, in scanner order.
///
/// Kept as a list rather than five named fields because every user of them
/// walks the whole set; there is no code that wants only the string colour.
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

/// Repaint the tags for the current theme.
///
/// **Two palettes rather than one clever set.** A single colour that is legible
/// on both a near-white and a near-black background is a colour that is drab on
/// both, and the point of colouring a flag list is to pick the names out at a
/// glance. These are GNOME's own palette values -- the blues, greens and
/// purples from the Adwaita colour sheet -- with the darker end used on light
/// backgrounds and the lighter end on dark ones.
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

/// Recolour the whole buffer.
///
/// Every pass clears and re-tags the lot. That is the naive approach and it is
/// the right one at this size: a FastFlags document is a flat object of a few
/// hundred lines, and the alternative -- tracking which lines changed -- is
/// where highlighters grow their stale-colour bugs.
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

pub(super) fn build_fastflags_page(
    config: Rc<RefCell<ShellConfig>>,
    dialog: &adw::PreferencesDialog,
) -> adw::PreferencesPage {
    use gtk::prelude::TextBufferExt;
    use gtk::prelude::TextViewExt;

    let page = adw::PreferencesPage::builder()
        .title("FastFlags")
        .name("fastflags")
        .icon_name("preferences-system-symbolic")
        .build();

    let profile = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile).ok();
    let path = profile_dir.as_ref().map(|d| cordial_plugins::flag_document::path_in(d));

    // **The actions sit under the editor, in a row with the path, and this is
    // the third arrangement.** They started as a floating button box below the
    // editor with a bare status label beside them, which had no structure --
    // three things loose at the bottom of a page. That was read as "the bottom
    // is wrong" and they moved into the group's header suffix, which was the
    // wrong lesson: the problem was that nothing was grouped, not where the
    // group was.
    //
    // The header made it worse in a way only a screenshot shows. A suffix
    // shares its row with the title *and* the description, so a two-line
    // description squeezes into a narrow column while the buttons take a third
    // of the width, and a suffix box with no `valign` stretches to the height
    // of all of it -- two slabs the height of a paragraph. libadwaita means a
    // suffix for one small control, a switch or a single button, not a
    // destructive action and a suggested one side by side.
    //
    // So: back to the bottom, but as one row rather than three loose widgets.
    // The path and the actions share it, which is the structure that was
    // missing the first time. It also puts them in reading order -- what this
    // is, then the thing you edit, then where it goes and what to press --
    // where the header put "Apply" above the box it applies.
    //
    // Not a pinned `GtkActionBar`: an `AdwPreferencesPage` scrolls its own
    // content and the dialog's view switcher already owns the real bottom of
    // the window, so a second pinned bar would stack two bars for one page.
    // This page fits without scrolling anyway.
    let group = adw::PreferencesGroup::builder()
        .title("Engine flag overrides")
        .description(
            "The same format Bloxstrap uses, so a list pastes straight in, and Import reads a \
             Bloxstrap, Fishstrap or Sober list from a file. Applies the next time you press \
             Roblox.",
        )
        .build();

    let import = gtk::Button::with_label("Import…");
    let clear = gtk::Button::with_label("Clear all");
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");

    let view = gtk::TextView::builder()
        .monospace(true)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .build();
    let existing = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| "{}\n".to_string());
    view.buffer().set_text(&existing);

    // A framed scroller and nothing else in the card. The path used to sit in
    // an `AdwActionRow` above the text inside the same card, which read as a
    // header welded to the editor rather than as the note it is; it is a
    // caption under the box now.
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

    // **What the document says right now, said as you type.** Applying used to
    // be the only way to find out whether a paste was valid, which meant the
    // feedback for a misplaced comma was a toast after a save that did not
    // happen. A long list pasted from somewhere else is the normal case here,
    // and it is exactly the case where "somewhere there is a syntax error" is
    // least useful.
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

    // The one row. `valign: Center` on the buttons is what stops them growing
    // to the height of a wrapped path, which is the same mistake the header
    // suffix made one paragraph up.
    let actions = gtk::Box::builder().spacing(6).valign(gtk::Align::Center).build();
    actions.append(&import);
    actions.append(&clear);
    actions.append(&apply);

    let footer = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(12).margin_top(12).build();
    footer.append(&status_column);
    footer.append(&actions);
    group.add(&footer);
    page.add(&group);

    // Colour tags, made once and recoloured when the theme flips. A `TextTag`
    // holds a literal colour, so unlike a CSS class it does not follow the
    // palette on its own -- a page that looked right in dark mode would be
    // unreadable the moment somebody switched to light.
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
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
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
                    // **Insensitive rather than allowed-and-refused.** Nothing
                    // is written when the document does not parse either way,
                    // so the only difference is whether pressing the button
                    // teaches you that.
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

    // **Import merges into what is there and saves at once**, unlike the text
    // box, which saves on Apply: choosing a file is the whole gesture, and a
    // second press to confirm it would be the step people forget. What was in
    // the box, saved or not, is kept and the file's flags land on top; the box
    // then shows what was written. Per entry, so one value the check refuses
    // costs that flag and not the list -- see `flag_document::import`.
    {
        let view = view.clone();
        let dialog = dialog.clone();
        let profile_dir = profile_dir.clone();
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
    {
        let view = view.clone();
        clear.connect_clicked(move |_| {
            // Only the box. Nothing is written until Apply, so a mis-click is
            // one undo away rather than a file that is already gone.
            view.buffer().set_text("{}\n");
        });
    }
    {
        let view = view.clone();
        let dialog = dialog.clone();
        apply.connect_clicked(move |_| {
            let buffer = view.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
            let Some(dir) = profile_dir.clone() else {
                dialog.add_toast(adw::Toast::new("There is no profile directory to save into."));
                return;
            };
            match cordial_plugins::flag_document::parse(&text) {
                // Named, because "invalid JSON" against a long paste makes
                // somebody bisect their own document by hand.
                Err(e) => dialog.add_toast(adw::Toast::new(&format!("Not saved — {e}"))),
                Ok(values) => {
                    let target = cordial_plugins::flag_document::path_in(&dir);
                    match cordial_plugins::flag_document::write(&target, &values) {
                        Err(e) => dialog.add_toast(adw::Toast::new(&format!("Could not save: {e}"))),
                        Ok(()) => {
                            // **Show back what was written, not what was
                            // typed.** A paste arrives with whatever
                            // indentation its author used, tabs included, and
                            // the file is written two-space pretty-printed
                            // regardless -- so leaving the box as typed means
                            // the editor and the file disagree the moment you
                            // save. Rewriting it is also the whole of "make
                            // the whitespace apply automatically": no
                            // formatter to configure, because the canonical
                            // form is whatever the loader will read back.
                            if let Ok(pretty) = serde_json::to_string_pretty(&values) {
                                buffer.set_text(&format!("{pretty}\n"));
                            }
                            dialog.add_toast(adw::Toast::new(&format!(
                                "Saved {} flag{}. Applies at the next launch.",
                                values.len(),
                                if values.len() == 1 { "" } else { "s" }
                            )));
                        }
                    }
                }
            }
        });
    }

    page
}

/// The body of the FastFlags page's Import button: read `source`, merge it into
/// the editor's current document, save, and say what happened.
///
/// Split from the button so the widget wiring stays a few lines. Everything that
/// decides anything is `flag_document::import` and `merge`, which are tested;
/// this only moves their results to the screen.
fn import_flags_file(
    view: &gtk::TextView,
    dialog: &adw::PreferencesDialog,
    profile_dir: &std::path::Path,
    source: &std::path::Path,
) {
    use cordial_plugins::flag_document as fd;
    use gtk::prelude::{TextBufferExt, TextViewExt};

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
    let current = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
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
        buffer.set_text(&format!("{pretty}\n"));
    }
    let summary = format!("{} Applies at the next launch.", fd::summary(&imported, added, changed));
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
    let alert = adw::AlertDialog::new(Some(&summary), Some(&body));
    alert.add_response("ok", "OK");
    alert.present(Some(dialog));
}

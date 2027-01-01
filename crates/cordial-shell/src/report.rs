//! The one screen for "something went wrong": the diagnostics block, copy or
//! save, and the issue tracker. The About dialog links here rather than keeping
//! a second copy.
//!
//! A dialog of its own because `AdwAboutDialog` cannot open on a chosen page,
//! and the launcher's X11 notice has to land exactly here.

use crate::settings::suffix_button;
use crate::shell_config::ShellConfig;
use cordial_shell::doctor::{Check, Level};
use cordial_shell::i18n::{noop, tr};
use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Where a report goes. One constant, because the row here and the About
/// dialog's link both name it and two copies drift.
pub const ISSUES_URL: &str = "https://github.com/luohoa97/cordial/issues/new/choose";

/// Where "Open an issue" goes, and a note when that is not obvious. An
/// unofficial build reports to the repository it was built from when known,
/// since the project cannot see what a fork changed; otherwise upstream, with a
/// note. A triage hint only, see `version::Origin`.
pub fn issues_target(origin: &cordial_shell::version::Origin) -> (String, Option<&'static str>) {
    use cordial_shell::version::UPSTREAM_REPO;
    if origin.is_official() {
        return (ISSUES_URL.to_string(), None);
    }
    match origin.github_slug() {
        Some(slug) if !slug.eq_ignore_ascii_case(UPSTREAM_REPO) => (
            format!("https://github.com/{slug}/issues/new/choose"),
            Some(noop("Unofficial build: this goes to the repository it was built from.")),
        ),
        _ => (
            ISSUES_URL.to_string(),
            Some(noop("Unofficial build: mention that when you report it. The diagnostics say so.")),
        ),
    }
}

/// The file name the Save button offers. The same one the About dialog's own
/// Troubleshooting page offered, so anyone who knew it does not have to learn
/// a second.
const SAVE_NAME: &str = "cordial-diagnostics.txt";

/// The file name the Save logs button offers. A `.zip` because that is what a
/// GitHub issue accepts as an attachment without being renamed first.
const LOGS_NAME: &str = "cordial-logs.zip";

/// One line each, shared by the row and the prompt before the issue form, so
/// the two cannot describe the archive differently.
const LOGS_SUBTITLE: &str = noop(
    "A .zip to attach to the issue: the diagnostics, this session's launcher output, \
     the last client run and the engine's newest logs. Cookies, tickets, link queries, user ids, \
     names and typed text are removed first.",
);

/// Ask where to put the log archive, build it and write it, on a worker (it
/// reads engine logs and asks `coredumpctl`). `done` says whether a file was
/// written, and is also called when the picker is dismissed, since the issue
/// form opens either way.
fn save_logs(
    parent: Option<gtk::Window>,
    toasts: adw::ToastOverlay,
    profile: String,
    diagnostics: String,
    done: impl FnOnce(bool) + 'static,
) {
    gtk::FileDialog::builder().title(tr("Save logs")).initial_name(LOGS_NAME).build().save(
        parent.as_ref(),
        gtk::gio::Cancellable::NONE,
        move |result| {
            let Ok(file) = result else { return done(false) };
            glib::MainContext::default().spawn_local(async move {
                let built =
                    gtk::gio::spawn_blocking(move || cordial_shell::log_export::export(&profile, diagnostics)).await;
                let message = match built {
                    Ok(Ok(bytes)) => match file.replace_contents(
                        &bytes,
                        None,
                        false,
                        gtk::gio::FileCreateFlags::NONE,
                        gtk::gio::Cancellable::NONE,
                    ) {
                        Ok(_) => {
                            done(true);
                            tr("Saved. Drag the .zip into the issue.")
                        }
                        Err(e) => {
                            tracing::warn!(target: "cordial", "could not save the logs: {e}");
                            done(false);
                            tr("The logs could not be saved.")
                        }
                    },
                    Ok(Err(e)) => {
                        tracing::warn!(target: "cordial", "could not build the log archive: {e}");
                        done(false);
                        tr("The logs could not be collected.")
                    }
                    Err(_) => {
                        done(false);
                        tr("The logs could not be collected.")
                    }
                };
                toasts.add_toast(adw::Toast::new(&message));
            });
        },
    );
}

/// Builds the report screen. Nothing is shown until it is presented.
pub fn build(config: Rc<RefCell<ShellConfig>>) -> adw::Dialog {
    // What Copy and Save hand over. The block alone at first, and the doctor's
    // checks are added when they finish, so a press before that still copies
    // something true rather than waiting on a driver.
    let text = Rc::new(RefCell::new(String::new()));

    // Off until the block is there: before that every button here would copy or
    // save an empty report.
    let page = adw::PreferencesPage::builder().sensitive(false).build();

    let toasts = adw::ToastOverlay::new();
    let (group, view) = diagnostics_group(&config, &text, &toasts);
    page.add(&group);
    page.add(&checks_group(&page, view, &text));
    page.add(&issue_group(&config, &text, &toasts));

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));

    toasts.set_child(Some(&toolbar));

    adw::Dialog::builder().title(tr("Report a Problem")).content_width(520).content_height(680).child(&toasts).build()
}

/// Monospace and selectable: the columns only line up in a fixed-width font,
/// and somebody who wants one line rather than the block should be able to
/// take it without the button's all-or-nothing.
fn report_view() -> (gtk::TextView, gtk::Frame) {
    let view = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .cursor_visible(false)
        // Wrapped, or the `uname -a` line runs off the edge where nobody can
        // check it before pasting. `WordChar`, as a kernel version has no
        // spaces.
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    view.buffer().set_text(&tr("Collecting…"));
    let frame = gtk::Frame::new(None);
    frame.set_child(Some(&view));
    frame.set_margin_top(6);
    (view, frame)
}

/// The block itself and the ways to take it: copy, save, and the log archive.
fn diagnostics_group(
    config: &Rc<RefCell<ShellConfig>>,
    text: &Rc<RefCell<String>>,
    toasts: &adw::ToastOverlay,
) -> (adw::PreferencesGroup, gtk::TextView) {
    let group = adw::PreferencesGroup::builder()
        .title(tr("Diagnostics"))
        // One line. The block says what it contains by containing it, and the
        // reasoning about what is deliberately absent lives in `diagnostics.rs`
        // next to the code that decides it.
        .description(tr("Paste this into a GitHub issue, and attach the logs."))
        .build();

    let (view, frame) = report_view();

    let copy_row = adw::ActionRow::builder().title(tr("Copy diagnostics")).build();
    let copy = suffix_button(&copy_row, &tr("Copy"));
    let copied = text.clone();
    copy.connect_clicked(move |b| {
        if let Some(display) = gtk::gdk::Display::default() {
            display.clipboard().set_text(&copied.borrow());
            // The label is the confirmation. A button that looks identical
            // after a press is one people press three times.
            b.set_label(&tr("Copied"));
            let b = b.clone();
            glib::timeout_add_seconds_local_once(2, move || b.set_label(&tr("Copy")));
        }
    });
    group.add(&copy_row);

    // Kept from the About dialog's Troubleshooting page, which had it and the
    // Settings page did not: a report attached to an issue as a file survives
    // a paste box that mangles columns.
    let save_row = adw::ActionRow::builder().title(tr("Save to a file")).build();
    let save = suffix_button(&save_row, &tr("Save…"));
    let saved = text.clone();
    save.connect_clicked(move |b| {
        let parent = b.root().and_downcast::<gtk::Window>();
        let text = saved.borrow().clone();
        gtk::FileDialog::builder().title(tr("Save diagnostics")).initial_name(SAVE_NAME).build().save(
            parent.as_ref(),
            gtk::gio::Cancellable::NONE,
            move |result| {
                // A dismissed picker is an error result too; only a real
                // failure to write is worth saying anything about.
                let Ok(file) = result else { return };
                if let Err(e) = file.replace_contents(
                    text.as_bytes(),
                    None,
                    false,
                    gtk::gio::FileCreateFlags::NONE,
                    gtk::gio::Cancellable::NONE,
                ) {
                    tracing::warn!(target: "cordial", "could not save the diagnostics: {e}");
                }
            },
        );
    });
    group.add(&save_row);

    // Issue threads keep asking for terminal output, engine log and coredump
    // from people not using a terminal; see `log_export`.
    let logs_row = adw::ActionRow::builder().title(tr("Save logs")).subtitle(tr(LOGS_SUBTITLE)).build();
    let logs = suffix_button(&logs_row, &tr("Save logs…"));
    {
        let (toasts, config, text) = (toasts.clone(), config.clone(), text.clone());
        logs.connect_clicked(move |b| {
            let parent = b.root().and_downcast::<gtk::Window>();
            save_logs(parent, toasts.clone(), config.borrow().profile.clone(), text.borrow().clone(), |_| {});
        });
    }
    let detailed = adw::SwitchRow::builder()
        .title(tr("Record a detailed log"))
        .subtitle(tr("For a problem you can make happen again: turn this on, start Roblox, make it happen, then save \
             the logs. It turns off when Cordial closes."))
        .active(crate::launch::detailed_log())
        .build();
    detailed.connect_active_notify(|row| crate::launch::set_detailed_log(row.is_active()));
    group.add(&detailed);
    group.add(&logs_row);
    group.add(&frame);
    (group, view)
}

/// The block and the doctor's checks, filled in by workers so the screen opens
/// at once: the package manager query has taken 8 s, the Vulkan question runs a
/// child process and D-Bus can wait on a session bus.
fn checks_group(page: &adw::PreferencesPage, view: gtk::TextView, text: &Rc<RefCell<String>>) -> adw::PreferencesGroup {
    let checks_group = adw::PreferencesGroup::builder().title(tr("This machine")).description(tr("Checking…")).build();
    {
        let checks_group = checks_group.clone();
        let (text, page) = (text.clone(), page.clone());
        glib::MainContext::default().spawn_local(async move {
            let block = gtk::gio::spawn_blocking(crate::diagnostics::report);
            // Offline: opening a report screen is not a reason to make a
            // network request. `cordial --doctor` asks the mirror; this does not.
            let checks = gtk::gio::spawn_blocking(|| crate::doctor_run::checks(true));
            let block = block.await.unwrap_or_else(|_| "The diagnostics could not be collected.\n".into());
            view.buffer().set_text(&block);
            text.borrow_mut().clone_from(&block);
            page.set_sensitive(true);
            match checks.await {
                Ok(checks) => {
                    checks_group.set_description(Some(&cordial_shell::doctor::verdict(&checks)));
                    for check in &checks {
                        checks_group.add(&check_row(check));
                    }
                    *text.borrow_mut() = crate::diagnostics::with_checks(&block, &checks);
                }
                Err(_) => checks_group.set_description(Some(&tr("The checks could not be run."))),
            }
        });
    }
    checks_group
}

/// The way to the issue tracker, offering the log archive first.
fn issue_group(
    config: &Rc<RefCell<ShellConfig>>,
    text: &Rc<RefCell<String>>,
    toasts: &adw::ToastOverlay,
) -> adw::PreferencesGroup {
    let where_group = adw::PreferencesGroup::builder().title(tr("Bugs and feature requests")).build();
    // A link row rather than prose with a URL in it: this is the last place
    // somebody is before they give up, and it should take one press to get from
    // here to the form.
    let (issues_url, issues_note) = issues_target(&cordial_shell::version::origin());
    let subtitle = match issues_note {
        Some(note) => format!("{}\n{}", issues_url.trim_start_matches("https://"), tr(note)),
        None => issues_url.trim_start_matches("https://").to_string(),
    };
    let issues = adw::ActionRow::builder()
        .title(tr("Open an issue"))
        .subtitle(glib::markup_escape_text(&format!("{subtitle}\n{}", tr("Save the logs first and attach them."))))
        .activatable(true)
        .build();
    // `go-next-symbolic`, checked on disk rather than guessed: the first
    // attempt used `external-link-symbolic`, which is in no icon theme here and
    // rendered as the missing-image glyph.
    issues.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    {
        let (toasts, config, text) = (toasts.clone(), config.clone(), text.clone());
        issues.connect_activated(move |row| {
            let parent = row.root().and_downcast::<gtk::Window>();
            // Offered before the form opens: once the user is in the browser
            // there is nowhere left to say "attach the logs".
            let ask = adw::AlertDialog::builder()
                .heading(tr("Attach the logs?"))
                .body(tr("A report is much easier to act on with the logs. Cordial can save them as a .zip \
                     now, with cookies, tickets, user ids, names and typed text removed, so you can \
                     drag it into the form."))
                .build();
            ask.add_responses(&[
                ("cancel", &tr("Cancel")),
                ("skip", &tr("Open Without Logs")),
                ("save", &tr("Save Logs and Open")),
            ]);
            ask.set_response_appearance("save", adw::ResponseAppearance::Suggested);
            ask.set_default_response(Some("save"));
            ask.set_close_response("cancel");
            let (toasts, config, text, url) = (toasts.clone(), config.clone(), text.clone(), issues_url.clone());
            let window = parent.clone();
            ask.choose(parent.as_ref(), gtk::gio::Cancellable::NONE, move |response| match response.as_str() {
                "skip" => open_issue_form(window.as_ref(), &url),
                "save" => {
                    let profile = config.borrow().profile.clone();
                    let diagnostics = text.borrow().clone();
                    let opener = window.clone();
                    // Opens the form whether or not a file was written: a
                    // picker dismissed or a full disk is no reason to strand
                    // someone who pressed the button to report a problem.
                    save_logs(window, toasts, profile, diagnostics, move |_| open_issue_form(opener.as_ref(), &url));
                }
                _ => {}
            });
        });
    }
    where_group.add(&issues);
    where_group
}

/// `GtkUriLauncher`, not `cordial_plugins::urlopen`: a plugin has no window, so
/// that path passes no parent or activation token and GNOME does not raise the
/// browser.
fn open_issue_form(parent: Option<&gtk::Window>, url: &str) {
    gtk::UriLauncher::new(url).launch(parent, gtk::gio::Cancellable::NONE, |result| {
        if let Err(e) = result {
            tracing::warn!(target: "cordial", "could not open the issue tracker: {e}");
        }
    });
}

/// One check as a row, the level also carried by an icon. The text goes through
/// `private` and is escaped, since titles are Pango markup and a GPU name may
/// contain `&` or `<`.
fn check_row(check: &Check) -> adw::ActionRow {
    let (icon, class) = match check.level {
        Level::Ok => ("object-select-symbolic", "success"),
        Level::Info => ("dialog-information-symbolic", "dim-label"),
        Level::Warn => ("dialog-warning-symbolic", "warning"),
        Level::Fail => ("dialog-error-symbolic", "error"),
    };
    let row =
        adw::ActionRow::builder().title(glib::markup_escape_text(&cordial_shell::doctor::private(&check.what))).build();
    if !check.fix.trim().is_empty() {
        row.set_subtitle(&glib::markup_escape_text(&cordial_shell::doctor::private(check.fix.trim())));
    }
    let image = gtk::Image::from_icon_name(icon);
    image.add_css_class(class);
    row.add_prefix(&image);
    row
}

/// Put the report screen over `parent`. `config` is read when a button is
/// pressed, so the archive takes the profile chosen at that moment.
pub fn present(parent: &impl IsA<gtk::Widget>, config: &Rc<RefCell<ShellConfig>>) {
    build(config.clone()).present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordial_shell::version::Origin;

    /// The block waits for the package manager, and the launcher must not.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn the_screen_opens_before_the_diagnostics_are_collected() {
        adw::init().unwrap();
        fn text_view(from: &gtk::Widget) -> Option<gtk::TextView> {
            from.clone()
                .downcast()
                .ok()
                .or_else(|| std::iter::successors(from.first_child(), |w| w.next_sibling()).find_map(|w| text_view(&w)))
        }
        let screen = build(Default::default());
        let view = text_view(&screen.child().unwrap()).unwrap();
        let shown = || {
            let buffer = view.buffer();
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
        };
        assert_eq!((shown().as_str(), view.is_sensitive()), ("Collecting…", false));

        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !view.is_sensitive() && std::time::Instant::now() < until {
            glib::MainContext::default().iteration(false);
        }
        assert!(view.is_sensitive() && shown().starts_with("Cordial "), "{}", shown());
    }

    #[test]
    fn an_official_build_reports_upstream_with_no_note() {
        assert_eq!(issues_target(&Origin::Official), (ISSUES_URL.to_string(), None));
    }

    #[test]
    fn an_unofficial_build_reports_to_the_repository_it_came_from() {
        let fork = Origin::Unofficial { remote: Some("https://github.com/somebody/cordial".into()) };
        let (url, note) = issues_target(&fork);
        assert_eq!(url, "https://github.com/somebody/cordial/issues/new/choose");
        assert!(note.is_some());
    }

    /// Unknown, or not GitHub, or a checkout of upstream itself: upstream's
    /// link, marked. Never a guessed address on another host.
    #[test]
    fn where_the_origin_is_unknown_the_link_stays_upstreams_and_is_marked() {
        for origin in [
            Origin::Unofficial { remote: None },
            Origin::Unofficial { remote: Some("https://codeberg.org/a/b".into()) },
            Origin::Unofficial { remote: Some("https://github.com/luohoa97/cordial".into()) },
            Origin::Unofficial { remote: Some("https://github.com/Luohoa97/Cordial".into()) },
        ] {
            let (url, note) = issues_target(&origin);
            assert_eq!(url, ISSUES_URL, "{origin:?}");
            assert!(note.is_some_and(|n| n.contains("Unofficial")), "{origin:?}");
        }
    }
}

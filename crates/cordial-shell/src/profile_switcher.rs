//! Choosing the profile the next instance runs (ADR-012: a profile is a
//! directory, an instance a window): a header-bar menu button listing
//! [`profile::list`], with "New Profile…" and "Delete Profile…". That GNOME
//! would put it there is `INFERRED`. What needs saying about the chosen profile
//! is a caption under the version lines.
//!
//! In the shell because a running client cannot change profile
//! (`cordial_runtime::profile::set_active` refuses a second directory, and the
//! `flock` and storage root are fixed for the process). This is deliberately
//! the only control for it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{gio, glib};
use libadwaita::prelude::*;

use crate::settings::persist;
use crate::shell_config::ShellConfig;
use crate::window::browser_sign_in;
use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::profile;

/// The most characters a profile name may give the row. Names can be 64 long,
/// and an uncapped `GtkLabel` stretches the window.
const NAME_WIDTH: i32 = 24;

/// Whether a profile can be handed to a new instance, answered by taking
/// ADR-012's claim and dropping it: the `flock` alone decides, and a PID file
/// or `/proc` scan could disagree with it. The probe holds each lock briefly,
/// so a launch racing the list can be refused; trying again succeeds.
#[derive(Debug, PartialEq, Eq)]
pub enum Availability {
    Free,
    /// Held by another instance. Not a fault: it is the lock doing its job.
    Running,
    /// The directory is there and cannot be used, permissions most likely.
    /// Apart from `Running` because the answer to it differs.
    Unusable(String),
}

fn availability(name: &str) -> Availability {
    match profile::acquire(name) {
        Ok(claim) => {
            // Released at once: this claim belongs to nobody, and holding it
            // would make the chooser itself keep the profile busy.
            drop(claim);
            Availability::Free
        }
        Err(profile::Error::Busy(..)) => Availability::Running,
        Err(profile::Error::Unusable(message)) => Availability::Unusable(message),
    }
}

/// What the create dialog makes of what has been typed so far.
#[derive(Debug, PartialEq, Eq)]
pub enum NameCheck {
    /// Nothing typed yet. No complaint to make, and nothing to create either.
    Empty,
    /// [`profile::dir`]'s own refusal, in the user's language. Refused rather than sanitised
    /// (`profile`'s decision), or the profile asked for is not the one got.
    Invalid(String),
    /// A profile by that name is already there, so "create" is really "switch
    /// to". Said out loud rather than left to look like a no-op.
    Existing,
    New,
}

pub fn check_name(name: &str, existing: &[String]) -> NameCheck {
    if name.is_empty() {
        return NameCheck::Empty;
    }
    if profile::dir(name).is_err() {
        return NameCheck::Invalid(fill(
            &tr("{name} is not a usable profile name; use letters, digits, - and _"),
            &[("name", &format!("{name:?}"))],
        ));
    }
    if existing.iter().any(|e| e == name) {
        NameCheck::Existing
    } else {
        NameCheck::New
    }
}

/// The profiles that exist and nothing else. A profile is a signed-in session,
/// so listing one that is not on disk, even the chosen one, claims an account
/// that was never there.
fn offered() -> Vec<String> {
    profile::list()
}

/// The caption's line about the profile; a free one says nothing. `None` is a
/// profile with no directory yet, not probed because [`profile::acquire`]
/// creates it.
fn subtitle(name: &str, availability: Option<&Availability>) -> String {
    match availability {
        None => fill(&tr("{profile} will be created when you launch"), &[("profile", &name)]),
        Some(Availability::Free) => String::new(),
        // "Opened", not "Open", which reads as an instruction. The button stays
        // live: its dialog offers to close the other client.
        Some(Availability::Running) => tr("Opened in another window"),
        Some(Availability::Unusable(message)) => message.clone(),
    }
}

/// Longest a profile name or an operating-system message is drawn in a menu
/// item before it is shortened in the middle. See [`shorten`].
const MENU_TEXT_CHARS: usize = 40;

/// `text` cut to `max` characters with a middle ellipsis, keeping the end that
/// tells long names apart. A menu item does not ellipsise itself.
fn shorten(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(1);
    let tail = keep / 2;
    let head = keep - tail;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(chars[chars.len() - tail..].iter());
    out
}

/// A string as a menu item's label, which reads `_` as a mnemonic marker.
/// `profile::is_valid_name` allows underscores, so `alt_account` would otherwise
/// be drawn as "altaccount" with the `a` underlined.
fn menu_label(text: &str) -> String {
    text.replace('_', "__")
}

/// A menu item's text and whether it can be chosen. A busy profile can, because
/// Play on it offers to close the client holding it, the only way to clear a
/// stray one from Cordial.
fn item_text(name: &str, availability: &Availability) -> (String, bool) {
    let shown = shorten(name, MENU_TEXT_CHARS);
    match availability {
        Availability::Free => (shown, true),
        Availability::Running => (fill(&tr("{profile} (opened in another window)"), &[("profile", &shown)]), true),
        Availability::Unusable(message) => {
            let why = shorten(message, MENU_TEXT_CHARS);
            (fill(&tr("{profile} (unusable: {why})"), &[("profile", &shown), ("why", &why)]), false)
        }
    }
}

/// The config, the file it is saved to, and the widgets showing the answer.
#[derive(Clone)]
struct Switcher {
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    /// The header bar button. Its label is the profile the next launch uses,
    /// which is the configured name even when no such directory exists yet.
    button: gtk::MenuButton,
    label: gtk::Label,
    /// The menu the button opens, rewritten each time it is about to open.
    menu: gio::Menu,
    /// Radio state for the list: the string state is the chosen profile.
    choose: gio::SimpleAction,
    /// Disabled when there is no profile on disk to delete, which is the state
    /// of a fresh install.
    delete: gio::SimpleAction,
    /// Under the version lines. Empty, and hidden, in the ordinary case.
    note: gtk::Label,
}

impl Switcher {
    fn current(&self) -> String {
        self.config.borrow().profile.clone()
    }

    /// Persisted, not only shown. `ShellConfig.profile` is what `try_launch`
    /// reads, so a choice this window forgets is a choice that never happened.
    fn choose(&self, name: &str) {
        self.config.borrow_mut().profile = name.to_string();
        persist(&self.config, &self.config_path);
        self.describe();
    }

    /// Re-read the disk and redraw, on every occasion it might be stale
    /// (including the menu opening), since profiles appear and vanish under
    /// this window.
    fn refresh(&self) {
        self.rebuild_menu();
        self.describe();
    }

    /// The list, as it is right now. Availability is asked here, as the menu
    /// opens, so what it shows is what was true when it was opened.
    fn rebuild_menu(&self) {
        self.menu.remove_all();

        let names = offered();
        let profiles = gio::Menu::new();
        if names.is_empty() {
            // A disabled item rather than an empty section, which would draw a
            // menu that opens onto nothing but its own two actions.
            let none = gio::MenuItem::new(Some(&tr("No Profiles Yet")), Some("profile.none"));
            profiles.append_item(&none);
        }
        for name in &names {
            let (text, choosable) = item_text(name, &availability(name));
            let item = gio::MenuItem::new(Some(&menu_label(&text)), None);
            if choosable {
                item.set_action_and_target_value(Some("profile.choose"), Some(&name.to_variant()));
            } else {
                item.set_action_and_target_value(Some("profile.unavailable"), None);
            }
            profiles.append_item(&item);
        }
        self.menu.append_section(None, &profiles);

        let actions = gio::Menu::new();
        if crate::browser_account::enabled() {
            actions.append(Some(&tr(browser_sign_in::START)), Some(browser_sign_in::ACTION));
        }
        actions.append(Some(&tr("_New Profile…")), Some("profile.new"));
        actions.append(Some(&tr("_Delete Profile…")), Some("profile.delete"));
        self.menu.append_section(None, &actions);
    }

    /// Say what the launch will actually do. The wording, and why the ordinary
    /// case says nothing at all, is on [`subtitle`].
    fn describe(&self) {
        let name = self.current();
        // Probe only a profile that exists: `profile::acquire` creates the
        // directory, so drawing the caption would create an account.
        let exists = offered().contains(&name);
        self.delete.set_enabled(exists);
        self.choose.set_state(&name.to_variant());
        let availability = exists.then(|| availability(&name));
        let pin = profile::dir(&name).ok().and_then(|d| profile::pinned_version(&d));
        let note = with_pin(subtitle(&name, availability.as_ref()), pin.as_deref());
        self.note.set_text(&note);
        self.note.set_visible(!note.is_empty());

        self.label.set_text(&name);
        // The visible label is the bare name, which says nothing about what it
        // names to somebody who cannot see where the button sits.
        self.button.update_property(&[gtk::accessible::Property::Label(&fill(
            &tr("Profile: {profile}"),
            &[("profile", &name)],
        ))]);
    }
}

/// A pin is shown even when the caption would otherwise say nothing, since it
/// stops Roblox updates reaching somebody (ADR-033).
fn with_pin(base: String, pin: Option<&str>) -> String {
    match (pin, base.is_empty()) {
        (None, _) => base,
        (Some(v), true) => fill(&tr("Pinned to Roblox {version}"), &[("version", &v)]),
        (Some(_), false) => format!("{base}. {}", with_pin(String::new(), pin)),
    }
}

/// The header-bar button and the landing page's caption, sharing one state. The
/// button is public so that `win.profile` can open the menu; focusing a
/// container instead changes nothing visible.
pub struct Chooser {
    pub button: gtk::MenuButton,
    pub note: gtk::Label,
    /// Re-read what both say. Settings can pin the profile shown here, and
    /// nothing else would tell them until the profile was switched.
    pub refresh: Rc<dyn Fn()>,
}

pub fn build(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> Chooser {
    let label = gtk::Label::new(None);
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    // Ellipsising alone does nothing: a `GtkLabel` still asks for its whole
    // natural width and the header bar grows to give it. Capping the character
    // count is what bounds that request.
    label.set_max_width_chars(NAME_WIDTH);

    let menu = gio::Menu::new();
    // `always_show_arrow` because a custom child gets none of its own, and the
    // caret is what tells somebody a name in a header bar is a menu.
    let button = gtk::MenuButton::builder()
        .child(&label)
        .always_show_arrow(true)
        .tooltip_text(tr("Switch Profile"))
        .menu_model(&menu)
        .build();

    let current = config.borrow().profile.clone();
    let choose = gio::SimpleAction::new_stateful("choose", Some(glib::VariantTy::STRING), &current.to_variant());
    let new = gio::SimpleAction::new("new", None);
    let delete = gio::SimpleAction::new("delete", None);
    // Present so the menu can draw an item for a profile that cannot be chosen,
    // and never enabled, which is what makes GTK grey that item out. An item
    // with no action at all is drawn live and does nothing.
    let unavailable = gio::SimpleAction::new("unavailable", None);
    unavailable.set_enabled(false);
    let none = gio::SimpleAction::new("none", None);
    none.set_enabled(false);

    let group = gio::SimpleActionGroup::new();
    for action in [
        choose.upcast_ref::<gio::Action>(),
        new.upcast_ref(),
        delete.upcast_ref(),
        unavailable.upcast_ref(),
        none.upcast_ref(),
    ] {
        group.add_action(action);
    }
    button.insert_action_group("profile", Some(&group));

    let note = gtk::Label::new(None);
    note.set_wrap(true);
    note.set_justify(gtk::Justification::Center);
    note.add_css_class("caption");
    note.add_css_class("dim-label");
    note.set_visible(false);

    let switcher = Switcher {
        config,
        config_path,
        button: button.clone(),
        label,
        menu,
        choose: choose.clone(),
        delete: delete.clone(),
        note: note.clone(),
    };

    {
        let switcher = switcher.clone();
        choose.connect_activate(move |_, target| {
            if let Some(name) = target.and_then(|t| t.str()) {
                switcher.choose(name);
            }
        });
    }

    // Actions beside the list rather than entries in it: an entry would show as
    // the chosen profile until reverted.
    {
        let switcher = switcher.clone();
        new.connect_activate(move |_, _| {
            if let Some(window) = switcher.button.root().and_downcast::<gtk::Window>() {
                create(&window, &switcher);
            }
        });
    }
    {
        let switcher = switcher.clone();
        delete.connect_activate(move |_, _| {
            if let Some(window) = switcher.button.root().and_downcast::<gtk::Window>() {
                delete_current(&window, &switcher);
            }
        });
    }

    // Called by GTK before every popup, which is what makes the availability
    // notes current. Giving the button a function also keeps it sensitive.
    {
        let switcher = switcher.clone();
        button.set_create_popup_func(move |_| switcher.refresh());
    }

    switcher.refresh();

    let refresh: Rc<dyn Fn()> = Rc::new(move || switcher.refresh());
    Chooser { button, note, refresh }
}

/// What the deletion confirmation says, split out to be tested. It names the
/// keyring, since people do not think of the sign-in as "in the profile".
fn delete_body(name: &str, data_bytes: u64) -> String {
    let body = if data_bytes == 0 {
        tr("This deletes profile {name}: its saved sign-in, including the copy in your desktop \
            keyring, its settings, FastFlags and plugin grants, and Roblox's data for it. It cannot be undone.")
    } else {
        tr("This deletes profile {name}: its saved sign-in, including the copy in your desktop \
            keyring, its settings, FastFlags and plugin grants, and Roblox's data for it ({size}). It cannot be undone.")
    };
    fill(&body, &[("name", &format!("{name:?}")), ("size", &profile::human_bytes(data_bytes))])
}

/// Confirm, then delete the shown profile and move to another. The destructive
/// response is not the default, so Enter cancels. The current profile may be
/// deleted, or the only one never could be; the row then moves to a remaining
/// one or `default`.
fn delete_current(parent: &gtk::Window, switcher: &Switcher) {
    let name = switcher.current();
    if !offered().contains(&name) {
        return;
    }
    let dialog = adw::AlertDialog::builder()
        .heading(fill(&tr("Delete profile {name}?"), &[("name", &format!("{name:?}"))]))
        .body(delete_body(&name, 0))
        .build();
    if let Ok(dir) = profile::dir(&name) {
        let (dialog, name) = (dialog.clone(), name.clone());
        // Off the GTK thread: a played profile holds tens of thousands of files.
        gtk::glib::spawn_future_local(async move {
            if let Ok(bytes) = gtk::gio::spawn_blocking(move || profile::engine_data_bytes(&dir)).await {
                dialog.set_body(&delete_body(&name, bytes));
            }
        });
    }
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("delete", &tr("Delete"));
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let switcher = switcher.clone();
    let parent = parent.clone();
    let present_parent = parent.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "delete" {
            return;
        }
        match profile::remove(&name) {
            Ok(removed) => {
                let next = offered().into_iter().next().unwrap_or_else(|| "default".to_string());
                switcher.choose(&next);
                switcher.refresh();
                if let Some(why) = removed.keyring_unreached {
                    crate::window::alert(
                        &parent,
                        noop("Profile deleted, but not its keyring entry"),
                        noop(
                            "The desktop keyring was not available ({why}), so a sign-in kept there for \
                                 this profile could not be erased. Remove it in your keyring application \
                                 (Seahorse, KeePassXC) under \"Cordial\".",
                        ),
                        &[("why", &why)],
                    );
                }
            }
            Err(e) => crate::window::alert(&parent, noop("Cordial could not delete that profile"), &e.to_string(), &[]),
        }
    });
    dialog.present(Some(&present_parent));
}

/// Make a profile, or say why not. Through [`profile::acquire`], as a launch
/// does, so failures read the same and the directory is `0700`. The claim is
/// dropped at once.
fn create(parent: &gtk::Window, switcher: &Switcher) {
    let entry = adw::EntryRow::builder().title(tr("Name")).activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&entry);

    let hint = gtk::Label::new(None);
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("caption");
    hint.add_css_class("dim-label");

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.append(&group);
    body.append(&hint);

    let dialog = adw::AlertDialog::builder()
        .heading(tr("New profile"))
        .body(tr("A profile is one account's Roblox storage: its own session, settings, flag \
             overrides and plugin grants. Creating one does not sign you in — Cordial \
             selects a directory and never sees a password."))
        .extra_child(&body)
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("create", &tr("Create"));
    dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("create"));
    dialog.set_close_response("cancel");
    // The button follows what is typed, as a refusal after the dialog closes
    // has nowhere to be corrected.
    dialog.set_response_enabled("create", false);

    {
        let dialog = dialog.clone();
        let hint = hint.clone();
        entry.connect_changed(move |entry| {
            let name = entry.text().to_string();
            match check_name(&name, &offered()) {
                NameCheck::Empty => {
                    entry.remove_css_class("error");
                    hint.set_text("");
                    dialog.set_response_enabled("create", false);
                }
                NameCheck::Invalid(message) => {
                    entry.add_css_class("error");
                    hint.set_text(&message);
                    dialog.set_response_enabled("create", false);
                }
                NameCheck::Existing => {
                    entry.remove_css_class("error");
                    hint.set_text(&tr("That profile already exists; this will switch to it."));
                    dialog.set_response_enabled("create", true);
                }
                NameCheck::New => {
                    entry.remove_css_class("error");
                    hint.set_text("");
                    dialog.set_response_enabled("create", true);
                }
            }
        });
    }

    // Kept for `present`, which needs the parent after the closure below has
    // taken its own copy.
    let present_parent = parent.clone();
    let switcher = switcher.clone();
    let parent = parent.clone();
    // Capture the entry itself: a walk of the dialog's widget tree for it
    // silently returned nothing.
    let typed = entry.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "create" {
            return;
        }
        let name = typed.text().to_string();
        match profile::acquire(&name) {
            Ok(claim) => {
                drop(claim);
                switcher.choose(&name);
                switcher.refresh();
            }
            // Both remaining cases already have a sentence written for them on
            // `profile::Error`, and this is not the place to write a second one.
            Err(e) => crate::window::alert(&parent, noop("Cordial could not open that profile"), &e.to_string(), &[]),
        }
    });

    dialog.present(Some(&present_parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        // Shared with `launch.rs`, as `CORDIAL_PROFILE_ROOT` is process-wide;
        // see `crate::PROFILE_ROOT_ENV`.
        let guard = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("cordial-switcher-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", &p) };
        (p, guard)
    }

    #[test]
    fn a_running_profile_is_shown_as_unavailable_rather_than_offered() {
        // The whole reason the probe is `acquire` and not a check of this
        // module's own: what the list says has to be what the launch will do,
        // and only the lock knows that.
        let (_root, _g) = scratch("running");
        let held = profile::acquire("main").expect("a fresh profile is free");
        assert_eq!(availability("main"), Availability::Running);
        drop(held);
        // Allow a moment: a child forked by another test shares the open lock
        // until its exec closes the descriptor.
        let freed = (0..50).any(|_| {
            let free = availability("main") == Availability::Free;
            if !free {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            free
        });
        assert!(freed, "a released profile must read as free again");
    }

    #[test]
    fn probing_does_not_leave_the_profile_held() {
        // The hazard in answering the question by taking the lock. If the probe
        // kept it, opening the dropdown would make every profile in it
        // unlaunchable — the chooser would be the instance holding them.
        let (_root, _g) = scratch("release");
        assert_eq!(availability("main"), Availability::Free);
        profile::acquire("main").expect("the probe must have let go again");
    }

    #[test]
    fn an_impossible_name_is_refused_in_profiles_own_words() {
        // Not "matches an error", but "is the same sentence". A second wording
        // for the same refusal is how a user ends up believing there are two
        // different rules.
        let (_root, _g) = scratch("names");
        let expected = profile::dir("has/slash").unwrap_err();
        assert_eq!(check_name("has/slash", &[]), NameCheck::Invalid(expected));
        assert_eq!(check_name("../escape", &[]), NameCheck::Invalid(profile::dir("../escape").unwrap_err()));
    }

    #[test]
    fn every_profile_the_list_offers_is_one_the_create_dialog_would_accept() {
        // A name must not exist on disk yet be untypeable: `list` and `dir`
        // both go through `profile::is_valid_name`, and loosening one must fail
        // here. `default.testruns` (a dot) is invisible and untypeable alike.
        let (root, _g) = scratch("agree");
        for name in ["default", "alt_account-2", "default.testruns", "fdsafdsagfdsgfdgfdgfd"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        let listed = offered();
        assert!(!listed.iter().any(|n| n == "default.testruns"), "a dot is not a usable name: {listed:?}");
        for name in &listed {
            assert!(
                !matches!(check_name(name, &[]), NameCheck::Invalid(_)),
                "{name} is offered by the list but refused by the create dialog"
            );
        }
    }

    #[test]
    fn the_confirmation_names_the_profile_the_keyring_and_that_it_cannot_be_undone() {
        let body = delete_body("alt", 0);
        assert!(body.contains("\"alt\""), "{body}");
        assert!(body.contains("keyring"), "{body}");
        assert!(body.contains("cannot be undone"), "{body}");
        assert!(delete_body("alt", 2_500_000_000).contains("2.5 GB"), "{}", delete_body("alt", 2_500_000_000));
    }

    #[test]
    fn a_pin_is_said_even_where_the_row_would_otherwise_say_nothing() {
        assert_eq!(with_pin(String::new(), None), "");
        assert_eq!(with_pin(String::new(), Some("2.738.0.1397")), "Pinned to Roblox 2.738.0.1397");
        assert_eq!(
            with_pin("Opened in another window".into(), Some("2.738.0.1397")),
            "Opened in another window. Pinned to Roblox 2.738.0.1397"
        );
    }

    #[test]
    fn a_profile_that_is_free_has_nothing_to_say_about_itself() {
        // Deliberately blank for a free profile; a definition of "profile" here
        // made the launcher look like a settings page.
        assert_eq!(subtitle("default", Some(&Availability::Free)), "");
    }

    #[test]
    fn the_cases_that_change_what_the_button_does_all_still_say_so() {
        // Dropping the definition must not drop the three that are worth
        // reading. Each of these changes what pressing Play will do.
        assert!(subtitle("alt", None).contains("will be created"), "an uncreated profile has to say so");
        // Not "refused": the button stays live for a busy profile and its
        // dialog offers to close the other client.
        let running = subtitle("alt", Some(&Availability::Running));
        assert!(running.contains("another window"), "{running}");
        // Verbatim, for the same reason `check_name` quotes `profile::dir`: the
        // sentence a user meets is the one the operating system produced.
        assert_eq!(subtitle("alt", Some(&Availability::Unusable("permission denied".into()))), "permission denied");
    }

    #[test]
    fn nothing_typed_is_not_an_error_and_is_not_creatable_either() {
        let (_root, _g) = scratch("empty");
        assert_eq!(check_name("", &[]), NameCheck::Empty);
    }

    #[test]
    fn a_name_that_already_exists_is_a_switch_rather_than_a_create() {
        let (_root, _g) = scratch("existing");
        let existing = vec!["default".to_string()];
        assert_eq!(check_name("default", &existing), NameCheck::Existing);
        assert_eq!(check_name("alt_account-2", &existing), NameCheck::New);
    }

    #[test]
    fn the_list_offers_no_profile_that_does_not_exist() {
        // A profile is a signed-in session, so an empty profile root must offer
        // nothing, not a synthesised chosen one.
        let (root, _g) = scratch("nothing");
        assert!(offered().is_empty(), "an empty profile root must offer nothing at all");

        // And exactly what is there once something is, in `profile::list`'s own
        // order, with nothing added on either side.
        std::fs::create_dir_all(root.join("main")).unwrap();
        std::fs::create_dir_all(root.join("alt")).unwrap();
        assert_eq!(offered(), vec!["alt".to_string(), "main".to_string()]);
    }

    #[test]
    fn an_underscore_in_a_name_is_not_a_mnemonic() {
        // `profile::is_valid_name` allows underscores, and a menu item reads a
        // single one as "underline the next letter", so `alt_account` would be
        // drawn as "altaccount". Doubled, GTK draws one.
        assert_eq!(menu_label("alt_account-2"), "alt__account-2");
        assert_eq!(menu_label("default"), "default");
    }

    #[test]
    fn a_long_name_keeps_both_ends_and_a_short_one_is_untouched() {
        assert_eq!(shorten("default", 40), "default");
        let long = "fdsafdsagfdsgfdgfdgfdfdsafdsagfdsgfdgfdgfdfdsafdsagfdsgfdgfdgfd9";
        let short = shorten(long, 20);
        assert_eq!(short.chars().count(), 20, "{short}");
        assert!(short.starts_with("fdsafdsag") && short.ends_with("gfd9"), "{short}");
        assert!(short.contains('…'), "{short}");
        // Counted in characters: a name is ASCII today, an operating-system
        // message need not be, and slicing it by bytes would panic.
        assert_eq!(shorten("ééééééééé", 5).chars().count(), 5);
    }

    #[test]
    fn a_menu_item_says_what_choosing_it_will_run_into() {
        assert_eq!(item_text("main", &Availability::Free), ("main".to_string(), true));
        // Still choosable: the dialog behind the button offers to close the
        // client holding it, and a greyed item would hide the one profile that
        // needs that.
        assert_eq!(item_text("main", &Availability::Running), ("main (opened in another window)".to_string(), true));
        let (text, choosable) = item_text("main", &Availability::Unusable("permission denied".into()));
        assert!(!choosable, "nothing can fix an unusable profile from here");
        assert!(text.contains("permission denied"), "{text}");
    }
}

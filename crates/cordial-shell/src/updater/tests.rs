use super::settings_group::{connection_line, source_line, AUTO_UPDATE_SUBTITLE, SETTINGS_DESCRIPTION};
use super::window::{action_label, banner_text, present_with, CHECK, CHECKING, DOWNLOAD};
use super::wording::{
    check_outcome, release_lines_full, status_lines, version_line, FETCH_EXPLAINS, INSTALLED_DESCRIPTION,
    NOT_DOWNLOADED, STORES,
};
use super::*;
use crate::runtime_versions::DownloadJob;
use cordial_update::download::Source;
use cordial_update::settings::DownloadOn;
use std::path::PathBuf;

/// Closing the window leaves its download running, and the window opened
/// again shows it and can stop it.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_download_outlives_its_window_and_can_still_be_cancelled() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FINISH: AtomicBool = AtomicBool::new(false);
    fn job() -> DownloadJob {
        Box::new(|_, cancel| {
            while !FINISH.load(Ordering::SeqCst) {
                if cancel.stopped() {
                    return Err(Unreachable::Cancelled.to_string());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok("2.700.0.1".to_string())
        })
    }
    fn find(from: &gtk::Widget) -> Option<gtk::Button> {
        match from.downcast_ref::<gtk::Button>().filter(|b| b.has_css_class("pill")) {
            Some(button) => Some(button.clone()),
            None => std::iter::successors(from.first_child(), |c| c.next_sibling()).find_map(|c| find(&c)),
        }
    }
    adw::init().unwrap();
    let pump = |ms| glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(ms)));
    let shown = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::Window>().ok())
            .find(|w| w.title().as_deref() == Some("Roblox build"))
    };
    let parent = gtk::Window::new();
    parent.present();
    // Something to download, and nothing asked of the network to learn it.
    let last = Rc::new(RefCell::new(Some(Checked {
        obtainable: Some("2.700.0.1".into()),
        missing: true,
        ..checked(None, None)
    })));
    let header = gtk::Button::new();
    let installing = Rc::new(std::cell::Cell::new(false));
    let open = || {
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        present_with(&parent, config, last.clone(), header.clone(), installing.clone(), job);
        pump(200);
        let window = shown().expect("no update window");
        let action = find(window.upcast_ref()).unwrap();
        (window, action)
    };

    // When the window is closed during a download, and opened again.
    let (window, action) = open();
    action.emit_clicked();
    window.close();
    pump(200);
    assert!(installing.get() && !window.is_visible(), "closing must not stop the download");
    let (again, action) = open();
    assert!(again == window && again.is_visible());
    assert_eq!(action.label().as_deref(), Some("Cancel"));

    // Then Cancel stops it, and a closed window is gone for good.
    action.emit_clicked();
    pump(400);
    assert!(!installing.get());
    assert_eq!(action.label().as_deref(), Some(DOWNLOAD));
    again.close();
    pump(200);
    assert!(shown().is_none());
    // The last references: `OPEN` is weak and must find nothing now.
    drop((window, again));

    // A download that finishes while the window is closed takes it with it.
    let (window, action) = open();
    action.emit_clicked();
    window.close();
    FINISH.store(true, Ordering::SeqCst);
    pump(400);
    assert!(!installing.get() && shown().is_none());
}

/// The banner's button opens Settings in the main window, and the update
/// window, which is modal over it, makes way.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn the_banners_settings_button_opens_settings_in_the_main_window() {
    adw::init().unwrap();
    let parent = gtk::Window::new();
    let asked = Rc::new(RefCell::new(None));
    let settings = gtk::gio::SimpleAction::new("settings", Some(glib::VariantTy::STRING));
    settings.connect_activate({
        let asked = asked.clone();
        move |_, page| *asked.borrow_mut() = page.and_then(|p| p.str()).map(str::to_string)
    });
    let actions = gtk::gio::SimpleActionGroup::new();
    actions.add_action(&settings);
    parent.insert_action_group("win", Some(&actions));
    parent.present();

    let config = ShellConfig { automatic_updates: Automatic::Manual, ..Default::default() };
    let last = Rc::new(RefCell::new(Some(checked(Some("2.700.0.1"), Some(700)))));
    present(&parent, Rc::new(RefCell::new(config)), last, gtk::Button::new(), Rc::default());
    let window = OPEN.with(|open| open.borrow().as_ref().and_then(glib::WeakRef::upgrade)).unwrap();
    let banner = crate::find(window.upcast_ref::<gtk::Widget>(), &|w| w.is::<adw::Banner>()).unwrap();
    let banner = banner.downcast::<adw::Banner>().unwrap();
    assert_eq!(banner.button_label().as_deref(), Some("Settings"));

    banner.emit_by_name::<()>("button-clicked", &[]);
    assert_eq!(asked.borrow().as_deref(), Some("version"));
    assert!(!window.is_visible());
    parent.close();
}

/// Manual mode has no background check, so each opening asks again.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn reopening_the_window_in_manual_mode_checks_again() {
    adw::init().unwrap();
    let parent = gtk::Window::new();
    parent.present();
    let config = ShellConfig { automatic_updates: Automatic::Manual, ..Default::default() };
    let config = Rc::new(RefCell::new(config));
    let last = Rc::new(RefCell::new(Some(checked(Some("2.700.0.1"), Some(700)))));

    present(&parent, config, last, gtk::Button::new(), Rc::default());

    let window = OPEN.with(|open| open.borrow().as_ref().and_then(glib::WeakRef::upgrade)).unwrap();
    let action = crate::find(window.upcast_ref::<gtk::Widget>(), &|w| w.has_css_class("pill")).unwrap();
    let action = action.downcast::<gtk::Button>().unwrap();
    assert_eq!(action.label().as_deref(), Some(CHECKING));
    assert!(!action.is_sensitive());
    window.close();
    parent.close();
}

use cordial_update::Sha256Hash;

fn release(major: u32) -> Release {
    Release {
        major,
        title: format!("Release Notes for {major}"),
        id: 4763851,
        slug: format!("release-notes-for-{major}"),
        created_at: "2026-07-29T18:44:52.923Z".into(),
    }
}

fn notes(major: u32) -> Notes {
    Notes {
        title: format!("Release Notes for {major}"),
        created_at: "2026-07-29T18:44:52.923Z".into(),
        html: "<p>Hi all,<br>\nPleased to announce that it has landed.</p>".into(),
    }
}

/// The reason shown must be a reason, not the URL's `https` scheme.
#[test]
fn a_short_reason_is_the_status_and_not_the_url_scheme() {
    let real = "https://create.roblox.com/docs/release-notes/release-notes-736 \
                answered HTTP 404: <!DOCTYPE html><html lang=\"en-US\">";
    assert_eq!(short_reason(real), "HTTP 404");
    assert_ne!(short_reason(real), "https");

    // No status at all: a first line, bounded, rather than a fragment cut
    // at a character that means nothing here.
    let dns = "https://create.roblox.com/x: could not resolve host";
    let short = short_reason(dns);
    assert!(!short.is_empty());
    assert!(!short.contains('\n'));

    // The bound is in characters: a multi-byte one across byte 59 panicked
    // the worker, ordinary for translated messages.
    let translated = format!("{}é rest of a translated message", "x".repeat(58));
    let short = short_reason(&translated);
    assert!(short.ends_with('…'), "{short}");
    assert_eq!(short.chars().count(), 61, "60 characters and the ellipsis");

    // And a message that is entirely multi-byte, so every boundary is one
    // the byte arithmetic would have got wrong.
    let all_wide = "ネットワークに接続できません".repeat(8);
    let short = short_reason(&all_wide);
    assert!(short.chars().count() <= 61, "{short}");
}

fn checked(installed: Option<&str>, latest: Option<u32>) -> Checked {
    Checked {
        metered: Metered::GuessNo,
        installed: installed.map(str::to_string),
        // By default the mirror offers what Roblox announced; at the
        // installed major it offers exactly what is installed.
        obtainable: match (installed, latest) {
            (Some(i), Some(m)) => Some(match version::major_of(i) {
                Some(here) if here < m => format!("2.{m}.9999"),
                _ => i.to_string(),
            }),
            (Some(i), None) => Some(i.to_string()),
            (None, Some(m)) => Some(format!("2.{m}.9999")),
            (None, None) => None,
        },
        release: match latest {
            Some(major) => Ok((release(major), notes(major))),
            None => Err(Unreachable::Transport { url: changelog::CATEGORY.into(), why: "no route to host".into() }),
        },
        // No docs table here, so the fallback to the announcement post is
        // what is tested.
        entries: None,
        // `None` rather than a reason, so these fixtures describe "nobody
        // asked" and not "the request failed" -- the second is its own
        // state and gets its own test below.
        entries_why: None,
        missing: false,
        broken: None,
    }
}

/// A build on offer that does not work is not an update, and the user is told why (ADR-106).
#[test]
fn a_build_known_not_to_work_is_held_back_and_said_to_be() {
    let update = checked(Some("2.738.0.1397"), Some(740));
    assert!(update.update_available() && update.held_back().is_none());

    let stays = Checked { broken: update.obtainable.clone(), ..update.clone() };
    let held = Some(stays.clone());
    let (text, settings) = banner_text(&held, Automatic::Background).unwrap();
    assert!(text.contains("Staying on Roblox 2.738.0.1397") && text.contains("2.740.9999"), "{text}");
    assert!(settings, "the button leads to where it can be chosen anyway");
    assert_eq!(dressing(&held, Automatic::Background).0, HELD_ICON);
    assert_eq!(action_label(&held), CHECK);

    // A newer build that works is an update, whatever the one between is.
    let past = Checked { broken: Some("2.739.0.1".into()), ..update };
    assert!(past.update_available());
    // Nothing to stay on: the only build there is can still be downloaded.
    let first = Checked { missing: true, installed: None, ..stays };
    assert!(first.offers_download() && first.held_back().is_none());
}

/// A press of Check must leave a sentence behind in every state, or nobody
/// can tell it ran.
#[test]
fn every_check_outcome_says_something() {
    // Nothing newer, and the version is known because Cordial fetched it.
    let (line, err) = check_outcome(&checked(Some("2.736.100"), Some(736)));
    assert!(line.contains("nothing newer"), "{line}");
    assert!(line.contains("736"), "{line}");
    assert!(!err);

    // The ordinary state: no installed version to compare. It must report
    // that the check happened and what it learned, and must NOT claim the
    // build is current -- that is the guess this whole module refuses.
    let (line, err) = check_outcome(&checked(None, Some(736)));
    assert!(line.contains("Checked just now"), "{line}");
    assert!(line.contains("736"), "{line}");
    assert!(!line.contains("up to date"), "{line}");
    assert!(!err);

    // The DevForum did not answer. This one is an error and says why.
    let (line, err) = check_outcome(&checked(None, None));
    assert!(line.starts_with("Could not check"), "{line}");
    assert!(err, "a failed check must be styled as one");

    // An update waiting says nothing here, because the button and the
    // banner both already say it.
    let (line, _) = check_outcome(&checked(Some("2.730.1"), Some(736)));
    assert!(line.is_empty(), "expected the button to speak for this state: {line}");
}

/// With no build at all the window said "You are on the newest one there is",
/// "Not known." and "Which engine this APK is cannot be read", and offered
/// another check.
#[test]
fn without_a_build_the_window_says_so_and_offers_the_download() {
    let missing = |latest| Checked { missing: true, ..checked(None, latest) };
    let there = missing(Some(736));
    assert!(!there.update_available(), "a first build is not an update, and wears no badge");
    assert_eq!(action_label(&Some(there.clone())), DOWNLOAD);
    let ahead = Checked { obtainable: Some("2.735.1".into()), ..there.clone() };
    assert_eq!(banner_text(&Some(ahead), Automatic::Background), None);
    assert_eq!(version_line(None, true), NOT_DOWNLOADED);
    assert!(check_outcome(&there).0.contains("2.736"), "{:?}", check_outcome(&there));
    for text in [check_outcome(&there).0, status_lines(&Some(there), Automatic::Background).1] {
        assert!(!text.contains("APK "), "there is no APK to speak of: {text}");
    }
    // Nothing to download: the button stays the check.
    assert_eq!(action_label(&Some(missing(None))), CHECK);
    let unlisted = Checked { obtainable: None, ..missing(Some(736)) };
    assert_eq!(action_label(&Some(unlisted.clone())), CHECK);
    assert!(check_outcome(&unlisted).1);
}

#[test]
fn a_failed_check_gives_the_reason_once_and_in_plain_words() {
    let c = checked(Some("2.736.100"), None);
    let (_, card) = release_lines_full(&c.release, None);
    let (footer, _) = check_outcome(&c);
    assert!(card.contains("internet connection"), "{card}");
    for text in [&card, &footer] {
        assert!(!text.contains("http") && !text.contains("no route to host"), "{text}");
    }
    assert!(!footer.contains("forum"), "{footer}");
}

#[test]
fn an_unknown_installed_version_is_not_an_old_one_nor_a_current_one() {
    // Roblox serves no version for the Android build, so claiming an update
    // or "up to date" would both be inventions.
    let c = checked(None, Some(732));
    assert!(!c.update_available());
    let (title, body) = status_lines(&Some(c), Automatic::Background);
    assert!(title.contains("cannot be established"), "{title}");
    assert!(body.contains("cannot tell which"), "{body}");
    assert!(!body.contains("up to date") || body.contains("would be a guess"), "{body}");
}

#[test]
fn an_older_installed_engine_than_the_release_notes_is_an_update() {
    // The one honest route to the attention state: the changelog half works,
    // and an installed version Cordial recorded itself is a real operand.
    let c = checked(Some("0.700.1.7001000"), Some(732));
    assert!(c.update_available());
    let (title, body) = status_lines(&Some(c), Automatic::Ask);
    assert!(title.contains("732"), "{title}");
    assert!(body.contains("0.700.1.7001000"), "{body}");
    // And it still refuses to imply a fetch it cannot perform.
    assert!(body.contains("cannot fetch this build itself"), "{body}");
}

#[test]
fn a_current_engine_is_reported_as_nothing_newer() {
    let c = checked(Some("0.732.23.7321040"), Some(732));
    assert!(!c.update_available());
    assert_eq!(status_lines(&Some(c), Automatic::Background).0, "Nothing newer");
}

#[test]
fn a_devforum_that_did_not_answer_is_not_read_as_nothing_published() {
    // Silence here would read as Roblox having published nothing, which is
    // the shape ADR-015 rules out for the version check and is no better for
    // the half that does work.
    let c = checked(Some("0.700.1.7001000"), None);
    assert!(!c.update_available(), "an unreachable forum is not evidence of anything");
    let (title, body) = status_lines(&Some(c), Automatic::Background);
    assert_eq!(title, "Could not check");
    assert!(body.contains("forum could not be reached"), "{body}");
}

#[test]
fn opening_the_window_is_itself_the_check_manual_mode_promises() {
    // Manual means no background checks, so a window opened from the button
    // is already asking and says so.
    let (title, body) = status_lines(&None, Automatic::Manual);
    assert_eq!(title, "Checking…");
    assert!(body.contains("Only when I check"), "{body}");
    assert!(body.contains("one you asked for"), "{body}");
}

/// The fetch is never offered without saying what is checked (ADR-025).
#[test]
fn nothing_offers_the_download_without_saying_what_is_checked() {
    for text in [SETTINGS_DESCRIPTION, FETCH_EXPLAINS] {
        assert!(text.contains("APKPure"), "{text}");
        assert!(
            text.contains("signing certificate") || text.contains("signed it"),
            "names the mirror without naming the check: {text}"
        );
    }
}

#[test]
fn the_dropdown_subtitle_distinguishes_the_three_modes() {
    // Ask first and Download automatically differ by one behaviour, the dialog
    // on launch, and a dropdown of short options is where that goes missing.
    assert!(AUTO_UPDATE_SUBTITLE.contains("opens the changelog"), "{AUTO_UPDATE_SUBTITLE}");
    assert!(AUTO_UPDATE_SUBTITLE.contains("Only when I check"), "{AUTO_UPDATE_SUBTITLE}");
}

/// When something fails, the text says what to do next.
#[test]
fn the_failure_text_says_what_to_do_rather_than_only_what_broke() {
    assert!(!STORES.contains("Google Play"), "{STORES}");
    assert!(!STORES.contains("Amazon"), "{STORES}");
    assert!(STORES.contains("Version page"), "{STORES}");
    assert!(STORES.contains("Try again"), "{STORES}");
}

#[test]
fn the_button_says_download_only_when_there_is_something_to_download() {
    // The label is the promise: Download exactly when pressing it downloads
    // (ADR-025), and Check never says Download.
    assert_eq!(action_label(&None), CHECK);
    assert_eq!(action_label(&Some(checked(None, Some(732)))), CHECK);
    assert_eq!(action_label(&Some(checked(Some("0.732.23.7321040"), Some(732)))), CHECK);

    let available = checked(Some("0.700.1.7001000"), Some(732));
    assert!(available.update_available());
    assert_eq!(action_label(&Some(available)), DOWNLOAD);

    assert!(!CHECK.contains("Download"), "{CHECK}");
    // No ellipsis on either. GNOME's convention is that `…` means the
    // button opens something rather than doing it, and both of these now
    // do the thing they name.
    assert!(!DOWNLOAD.ends_with('…'), "{DOWNLOAD}");
    assert!(!CHECK.ends_with('…'), "{CHECK}");
}

/// A build not published for this architecture is not an update: announced
/// 735 with only an ARM build must leave 2.734 quiet.
#[test]
fn an_announced_build_with_no_obtainable_version_is_not_an_update() {
    let mut state = checked(Some("2.734.0.917"), Some(735));
    // What the mirror can actually supply for x86-64.
    state.obtainable = Some("2.734.917".to_string());

    assert!(!state.update_available(), "the newest obtainable build is installed, so nothing is waiting");
    assert!(
        state.newer_announced_than_obtainable(),
        "and the window should still be able to explain why 735 is not on offer"
    );

    let (_, attention) = (0, dressing(&Some(state.clone()), Automatic::Ask).2);
    assert!(!attention, "no attention for an update that cannot be installed");

    // And once a 735 does appear for this architecture, it is an update again.
    state.obtainable = Some("2.735.1200".to_string());
    assert!(state.update_available());
}

/// The banner says the more urgent of two things, and says nothing when
/// there is nothing to say.
#[test]
fn the_banner_prefers_news_over_a_standing_setting() {
    let waiting = checked(Some("2.700.1.7001000"), Some(732));
    let (text, has_button) = banner_text(&Some(waiting), Automatic::Manual).expect("a banner");
    assert!(text.contains("newer Roblox build is available"), "{text}");
    assert!(!has_button, "the window already has the Download button below it");

    // Nothing waiting, checks off: the standing condition surfaces, with
    // somewhere to go about it.
    let current = checked(Some("2.732.9999"), Some(732));
    let (text, has_button) = banner_text(&Some(current.clone()), Automatic::Manual).expect("a banner");
    assert!(text.contains("Automatic update checks are off"), "{text}");
    assert!(has_button, "a banner naming a setting must offer a way to it");

    // Nothing waiting, checks on: no banner at all.
    assert!(banner_text(&Some(current), Automatic::Ask).is_none());
}

/// The badge must go out once its update is installed: `Checked::installed`
/// is a snapshot from before the download.
#[test]
fn installing_the_update_puts_the_badge_out() {
    let automatic = Automatic::Ask;

    // Before: behind by a major, so the button asks for attention.
    let mut state = checked(Some("0.700.1.7001000"), Some(732));
    let (icon, _, attention) = dressing(&Some(state.clone()), automatic);
    assert!(attention, "a build behind the published one must ask for attention");
    assert_eq!(icon, UPDATE_ICON);

    // After: `reread_installed` would have picked this up off disk.
    state.installed = Some("0.732.23.7321040".to_string());
    let (icon, _, attention) = dressing(&Some(state), automatic);
    assert!(!attention, "the badge must go out once the update is installed");
    assert_eq!(icon, PACKAGE_ICON, "and the icon goes back to the package");
}

#[test]
fn the_header_icon_is_the_arrow_only_while_an_update_is_actually_waiting() {
    // The arrow means "update waiting" to any GNOME user, so it is not the
    // resting icon.
    assert_ne!(PACKAGE_ICON, UPDATE_ICON);
    for automatic in [Automatic::Background, Automatic::Ask, Automatic::Manual] {
        let (icon, _, attention) = dressing(&None, automatic);
        assert_eq!(icon, PACKAGE_ICON, "{automatic:?} resting");
        assert!(!attention, "{automatic:?} resting");

        let (icon, _, attention) = dressing(&Some(checked(Some("0.732.23.7321040"), Some(732))), automatic);
        assert_eq!(icon, PACKAGE_ICON, "{automatic:?} nothing newer");
        assert!(!attention, "{automatic:?} nothing newer");

        let (icon, _, attention) = dressing(&Some(checked(Some("0.700.1.7001000"), Some(732))), automatic);
        assert_eq!(icon, UPDATE_ICON, "{automatic:?} update waiting");
        assert!(attention, "{automatic:?} update waiting");
    }
}

#[test]
fn the_installed_group_says_where_the_build_is_chosen_now_that_it_is_not_chosen_here() {
    // The picker lives in Settings only, and a group without one must say
    // where it is.
    assert!(INSTALLED_DESCRIPTION.contains("Version page in Settings"), "{INSTALLED_DESCRIPTION}");
}

#[test]
fn an_unknown_roblox_version_says_why_rather_than_guessing() {
    let line = version_line(None, false);
    assert_eq!(line, "Not known.");
    assert!(version_line(Some("0.732.23.7321040".into()), false).contains("0.732.23.7321040"));
}

/// A build superseded by a chosen APK also reaches `None`, so the line must
/// not claim nothing was ever fetched.
#[test]
fn the_unknown_version_line_does_not_claim_nothing_was_ever_fetched() {
    let line = version_line(None, false);
    assert!(!line.contains("has fetched none"), "the line names a specific, unverifiable cause: {line}");
}

/// `CORDIAL_APK` is process-wide, so the test that sets it is kept apart
/// from any other that reads it.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// While `CORDIAL_APK` names the build, the installed version is not known.
#[test]
fn installed_version_is_unknown_while_the_override_is_set() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var(install::APK_OVERRIDE, "/from/env/base.apk") };
    let overridden = installed_version();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(install::APK_OVERRIDE) };
    assert_eq!(overridden, None);
    assert_eq!(installed_version(), install::installed_version(), "otherwise the store's newest, in one place");
}

#[test]
fn the_ordinary_desktops_guess_is_shown_as_unmetered_and_as_a_guess() {
    // An ordinary LAN answers GUESS_NO, which the rules treat as unmetered.
    let line = connection_line(Metered::GuessNo);
    assert!(line.contains("guess"), "{line}");
    assert!(line.contains("go ahead either way"), "{line}");

    let metered = connection_line(Metered::GuessYes);
    assert!(metered.contains("wait unless this is on"), "{metered}");
}

#[test]
fn the_source_row_reports_the_refusal_it_was_given() {
    // Not a second copy of the reasoning: whatever `Source::configured`
    // decides is what the row says, including the half-configured cases.
    let refused = source_line(&Source::configured());
    // The row reports where Cordial gets a build, not Google Play.
    assert!(refused.contains("APKPure"), "{refused}");

    let hash = Sha256Hash::parse(&format!("sha256:{}", "ab".repeat(32))).unwrap();
    let configured = source_line(&Source::new("https://example.invalid/base.apk", hash));
    assert!(configured.contains("https://example.invalid/base.apk"), "{configured}");
    assert!(configured.contains("does not fetch"), "{configured}");
}

#[test]
fn a_fetched_changelog_shows_its_title_date_and_opening() {
    let (title, body) = release_lines_full(&Ok((release(732), notes(732))), None);
    assert_eq!(title, "Release Notes for 732 — 2026-07-29");
    assert!(body.starts_with("Hi all,"), "{body}");
}

#[test]
fn a_long_set_of_notes_arrives_whole_now_that_it_has_a_window() {
    // Nothing is dropped: a truncated changelog sends people to the
    // DevForum instead.
    let long: String = (0..200).map(|i| format!("line {i}\n")).collect();
    let mut release = notes(732);
    release.html = long.clone();
    let (_, body) = release_lines_full(&Ok((self::release(732), release)), None);
    assert!(body.contains("line 199"), "the last line was dropped");
    assert!(!body.ends_with('…'), "{body}");
}

#[test]
fn an_answer_from_the_worker_thread_reaches_the_main_loop() {
    // Thread, channel and main-loop source can each silently fail to
    // deliver, leaving "Checking…" for ever.
    use std::cell::Cell;
    use std::time::Instant;

    let context = glib::MainContext::default();
    let _guard = context.acquire().expect("the test thread can own the default context");
    let landed = Rc::new(Cell::new(false));
    on_worker(|| checked(Some("0.700.1.7001000"), Some(732)), {
        let landed = landed.clone();
        move |checked: Checked| {
            assert!(checked.update_available());
            landed.set(true);
        }
    });

    let started = Instant::now();
    while !landed.get() && started.elapsed() < Duration::from_secs(5) {
        context.iteration(false);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(landed.get(), "the answer never reached the main loop");
}

#[test]
fn the_shell_config_becomes_the_pair_the_update_crate_plans_from() {
    // The seam between the rows and `UpdateSettings::plan`. If these stopped
    // agreeing, the settings page would be governing nothing and there would
    // be nothing on screen to say so.
    use cordial_update::settings::Plan;
    let config = ShellConfig {
        automatic_updates: Automatic::Background,
        download_on: DownloadOn { metered: false },
        ..Default::default()
    };
    // The switch off and the link metered: held, with the reason.
    match update_settings(&config).plan(Metered::GuessYes) {
        Plan::CheckAndAsk { why: Some(why) } => {
            assert!(why.contains("Download on metered connection"), "{why}");
        }
        other => panic!("a metered link with the switch off must not plan a download: {other:?}"),
    }
    // The same settings on an unmetered link download, which is what stops
    // "off" meaning "never" now that it is the only connection switch.
    assert_eq!(update_settings(&config).plan(Metered::No), Plan::CheckAndDownload);
}

/// The press that cancels a download is not also a press of Download. The
/// provider is a local listener named as the proxy. Run it alone: it sets
/// process-wide variables.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn cancel_in_the_update_window_does_not_claim_a_background_install() {
    fn walk(widget: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
        found.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(c) = child {
            walk(&c, found);
            child = c.next_sibling();
        }
    }
    let widgets = || {
        let mut found = Vec::new();
        for top in gtk::Window::list_toplevels() {
            walk(&top, &mut found);
        }
        found
    };

    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()));
        std::env::remove_var("NO_PROXY");
        std::env::remove_var(install::APK_OVERRIDE);
    }

    adw::init().unwrap();
    present(
        &gtk::Window::new(),
        Rc::new(RefCell::new(ShellConfig::default())),
        Rc::new(RefCell::new(Some(checked(Some("2.700.100"), Some(800))))),
        gtk::Button::new(),
        Rc::default(),
    );
    let action = widgets()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(DOWNLOAD))
        .expect("the window offers the download");

    action.emit_clicked();
    assert_eq!(action.label().as_deref(), Some("Cancel"));
    action.emit_clicked();
    assert_eq!(action.label().as_deref(), Some("Stopping..."));
    assert!(!action.is_sensitive());
    let said: Vec<String> =
        widgets().into_iter().filter_map(|w| w.downcast::<gtk::Label>().ok()).map(|l| l.label().into()).collect();
    assert!(!said.iter().any(|s| s.contains("already installing")), "{said:?}");
}

#[test]
fn a_release_post_is_shown_as_written() {
    let shown = |release| {
        let (_, body) = release_lines_full(&release, None);
        gtk::pango::parse_markup(&body, '\0').expect("markup the label can read").1.to_string()
    };
    let mut post = notes(732);
    post.html = "<p>Fixes &lt;Frame&gt; &amp; friends</p>".into();
    assert_eq!(shown(Ok((release(732), post))), "Fixes <Frame> & friends");

    let why = Unreachable::Malformed { url: "https://x.invalid/?a=1&b=2".into(), why: "not <json>".into() };
    let said = why.to_string();
    assert_eq!(shown(Err(why)), said);
}

#[test]
#[ignore = "needs a display; run alone with --ignored"]
fn a_download_url_is_shown_as_written() {
    use cordial_update::download::{HASH_ENV, URL_ENV};
    adw::init().unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var(URL_ENV, "https://example.invalid/base.apk?v=1&sig=2");
        std::env::set_var(HASH_ENV, format!("sha256:{}", "ab".repeat(32)));
    }
    let line = source_line(&Source::configured());
    assert!(line.contains("v=1&sig=2"), "{line}");
    let group = build_update_group(Rc::new(RefCell::new(ShellConfig::default())), Rc::new(PathBuf::new()));
    assert!(crate::shows(&group, &line));
}

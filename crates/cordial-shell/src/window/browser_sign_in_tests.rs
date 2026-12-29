//! Whether a link can sign somebody in to an account that they did not choose.
//! Any web page can open one with a ticket of its own in it.

use super::super::browser_sign_in::{SignedOutBar, YES};
use super::*;
use crate::browser_account::offer_for_test;
use std::time::{Duration, Instant};

const LINK: &str = "roblox-player:1+launchmode:play+gameinfo:FAKE+placelauncherurl:x";

/// Profiles kept in files under a directory of its own.
fn profiles() -> (tempfile::TempDir, std::sync::MutexGuard<'static, ()>) {
    let guard = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path());
        std::env::set_var(cordial_shell::secrets::SETTING, "file");
    }
    (root, guard)
}

fn wait_for(what: &str, mut there: impl FnMut() -> bool) {
    let start = Instant::now();
    while !there() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what} did not happen");
        glib::MainContext::default().iteration(false);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A click on a link whose ticket is `name`'s, up to the question about it.
fn asked(shell: &Shell, id: u64, name: &'static str) -> (adw::AlertDialog, glib::JoinHandle<()>) {
    let task = shell
        .queue_with_lookup(LINK.into(), move |_| offer_for_test(id, name, "last-used", Store::File).map(Found::Account))
        .unwrap();
    let heading = format!("Sign in as @{name}?");
    let question = || shell.join.question.borrow().clone().filter(|asked| asked.heading() == Some((&heading).into()));
    wait_for("the question", || question().is_some_and(|asked| asked.is_mapped()));
    (question().unwrap(), task)
}

/// The button itself, as a click reaches it.
fn press_yes(question: &adw::AlertDialog) {
    fn find(widget: &adw::gtk::Widget) -> Option<adw::gtk::Button> {
        let button = widget.downcast_ref::<adw::gtk::Button>().filter(|b| b.label().as_deref() == Some("Sign In"));
        button.cloned().or_else(|| {
            let mut children = std::iter::successors(widget.first_child(), WidgetExt::next_sibling);
            children.find_map(|child| find(&child))
        })
    }
    let button = find(question.upcast_ref()).expect("the question has its button");
    wait_for("the button", || button.is_sensitive());
    button.emit_clicked();
}

fn sessions(root: &tempfile::TempDir) -> Vec<String> {
    let Ok(profiles) = std::fs::read_dir(root.path()) else { return Vec::new() };
    let jars = profiles.filter_map(|dir| std::fs::read_to_string(dir.unwrap().path().join("cookies")).ok());
    jars.filter_map(|jar| jar.split_once(".ROBLOSECURITY=").map(|(_, value)| value.trim().to_string())).collect()
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_link_alone_signs_nobody_in() {
    let (root, _env) = profiles();
    let (shell, launches, _config) = super::tests::fallback_shell();
    let (question, task) = asked(&shell, 34, "fake_name");
    // It says whose account and where, and Enter and Escape are both a no.
    let body = question.body();
    assert!(body.contains("@fake_name") && body.contains("“last-used”"), "{body}");
    assert_eq!(question.default_response().as_deref(), Some("cancel"));
    assert_eq!(question.close_response(), "cancel");
    // A click that was already on its way does not answer it.
    assert!(!question.is_response_enabled(YES));
    wait_for("the button", || question.is_response_enabled(YES));
    assert!(sessions(&root).is_empty() && launches.get() == 0, "nothing is done before an answer");

    question.close();
    glib::MainContext::default().block_on(task).unwrap();
    assert!(sessions(&root).is_empty());
    assert_eq!((launches.get(), shell.config.borrow().profile.as_str()), (0, "last-used"));
    // As before this was offered: the link waits, without its ticket.
    assert_eq!(shell.join.peek().as_deref(), Some("roblox-player:1+launchmode:play+placelauncherurl:x"));
    assert!(shell.join.banner.title().contains("choose a profile"));
    shell.window.close();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn yes_signs_in_and_launches_once() {
    let (root, _env) = profiles();
    let (shell, launches, _config) = super::tests::fallback_shell();
    // The client that would not let the user in is still open.
    let open = profile::acquire("last-used").unwrap();
    let (question, task) = asked(&shell, 34, "fake_name");
    assert!(question.body().contains("Close that window first"), "{}", question.body());
    press_yes(&question);
    wait_for("the same question again", || {
        shell.join.question.borrow().as_ref().is_some_and(|again| *again != question && again.is_mapped())
    });
    assert!(sessions(&root).is_empty());
    drop(open);
    let again = shell.join.question.borrow().clone().unwrap();
    press_yes(&again);
    glib::MainContext::default().block_on(task).unwrap();
    assert_eq!(sessions(&root), ["SESSION-34"]);
    assert_eq!((launches.get(), shell.config.borrow().profile.as_str()), (1, "last-used"));
    // What the launch checks the profile by, once it holds the lock.
    let dir = root.path().join("last-used");
    assert_eq!(shell.join.matched_store_if_current("last-used", &dir), Ok(Some(Store::File)));
    shell.window.close();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_yes_to_one_account_never_counts_for_the_next() {
    let (root, _env) = profiles();
    let (shell, launches, _config) = super::tests::fallback_shell();
    let (mine, first) = asked(&shell, 34, "my_name");
    wait_for("the button", || mine.is_response_enabled(YES));
    // A page opens its own link just as the user reaches for Sign In.
    let (theirs, second) = asked(&shell, 56, "their_name");
    assert!(!theirs.is_response_enabled(YES), "and that one has to be read as well");
    glib::MainContext::default().block_on(first).unwrap();
    wait_for("the first question going", || !mine.is_mapped());
    press_yes(&mine);
    theirs.close();
    glib::MainContext::default().block_on(second).unwrap();
    assert!(sessions(&root).is_empty());
    assert_eq!(launches.get(), 0);

    // Discard, and starting Roblox by hand, take it away too.
    let ends: [&dyn Fn(); 2] = [&|| shell.join.banner.emit_by_name::<()>("button-clicked", &[]), &|| {
        shell.join.invalidate_lookup("last-used")
    }];
    for end in ends {
        let (question, task) = asked(&shell, 34, "my_name");
        end();
        press_yes(&question);
        glib::MainContext::default().block_on(task).unwrap();
        assert!(sessions(&root).is_empty());
    }
    shell.window.close();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn the_bar_is_there_only_while_nobody_is_signed_in() {
    let (root, _env) = profiles();
    let (shell, _launches, _config) = super::tests::fallback_shell();
    let bar = SignedOutBar::new(shell.config.clone(), &shell.join.banner);
    let shown = || bar.banner().is_revealed();
    bar.refresh();
    wait_for("the bar", shown);

    // A waiting link says something more urgent, and Discard brings this back.
    shell.join.banner.set_revealed(true);
    assert!(!shown());
    shell.join.banner.set_revealed(false);
    assert!(shown());

    let jar = |name: &str, body: &str| {
        std::fs::create_dir_all(root.path().join(name)).unwrap();
        std::fs::write(root.path().join(name).join("cookies"), body).unwrap();
    };
    jar("last-used", ".roblox.com\t.ROBLOSECURITY=MADE-UP\n");
    bar.refresh();
    wait_for("the bar going", || !shown());
    // Nor does it come back with the end of a link.
    shell.join.banner.set_revealed(true);
    shell.join.banner.set_revealed(false);
    assert!(!shown());

    // An empty file is what a sign-out leaves.
    jar("last-used", "");
    bar.refresh();
    wait_for("the bar after a sign-out", shown);
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_BROWSER_ACCOUNT_ROUTING", "0") };
    bar.refresh();
    wait_for("the bar going when this is turned off", || !shown());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_BROWSER_ACCOUNT_ROUTING") };
    shell.window.close();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn the_bar_says_to_press_play_until_a_link_comes() {
    let (root, _env) = profiles();
    // Somebody is signed in here, so only the wait can show the bar.
    std::fs::create_dir_all(root.path().join("last-used")).unwrap();
    std::fs::write(root.path().join("last-used/cookies"), ".roblox.com\t.ROBLOSECURITY=MADE-UP\n").unwrap();
    let (shell, _launches, _config) = super::tests::fallback_shell();
    let bar = SignedOutBar::new(shell.config.clone(), &shell.join.banner);
    let says_play = || bar.banner().is_revealed() && bar.banner().title().contains("press Play");
    let press = || bar.banner().emit_by_name::<()>("button-clicked", &[]);
    assert!(!bar.banner().is_revealed());

    bar.wait_for_play();
    assert!(says_play());
    // Looking again who is signed in does not end it.
    bar.refresh();
    let settled = Instant::now();
    wait_for("the lookup", || settled.elapsed() > Duration::from_millis(500));
    assert!(says_play());
    press();
    assert!(!bar.banner().is_revealed(), "Cancel ends it");

    // The link ends it for good: Discard does not bring it back.
    bar.wait_for_play();
    shell.join.queue(LINK.into());
    assert!(!bar.banner().is_revealed());
    shell.join.clear();
    assert!(!bar.banner().is_revealed());

    // Also when an earlier link, declined, still had its bar up.
    shell.join.queue(LINK.into());
    shell.join.banner.set_title("Roblox link waiting");
    bar.wait_for_play();
    shell.join.queue(LINK.into());
    shell.join.clear();
    assert!(!bar.banner().is_revealed());

    // With nobody signed in, Cancel goes back to saying that.
    std::fs::write(root.path().join("last-used/cookies"), "").unwrap();
    bar.refresh();
    wait_for("the bar", || bar.banner().is_revealed());
    assert!(!says_play());
    bar.wait_for_play();
    assert!(says_play());
    press();
    assert!(bar.banner().is_revealed() && !says_play());
    shell.window.close();
}

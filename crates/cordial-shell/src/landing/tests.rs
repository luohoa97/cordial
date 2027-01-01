use super::player::for_the_same;
use super::search::{describe_join, patiently};
use super::*;
use crate::game_search::Failed;
use std::time::Duration;

#[test]
fn the_roblox_line_is_short_and_dated_only_when_that_is_known() {
    assert_eq!(with_date("2.749.0.1427", Some("16 Dec 2026")), "Roblox 2.749  ·  updated 16 Dec 2026");
    assert_eq!(with_date("2.749.0.1427", None), "Roblox 2.749");
}

#[test]
fn the_time_played_is_every_games_together() {
    let game = |seconds| Played { seconds, ..Default::default() };
    assert_eq!(all_played(&[]), "No games played yet");
    assert_eq!(all_played(&[game(2700)]), "45 min played  ·  1 game");
    assert_eq!(all_played(&[game(2700), game(36_900)]), "11 h played  ·  2 games");
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn resizing_does_not_draw_the_logo_at_every_step_and_ends_sharp() {
    adw::init().unwrap();
    let page = Page::new(&gtk::Label::new(None), Rc::default());
    let drawn = || page.imp().logo.borrow().as_ref().map(|(pixels, _)| *pixels);
    let logo = |size: f64| page.imp().logo(size).unwrap();
    let first = logo(1000.0);
    assert_eq!(logo(1003.0), first);
    assert_eq!(logo(960.0), first);
    assert_eq!(drawn(), Some(1000));
    // Maximised.
    logo(1500.0);
    assert_eq!(drawn(), Some(1500));
    let started = std::time::Instant::now();
    while page.imp().logo_waits.get() {
        assert!(started.elapsed() < Duration::from_secs(10));
        glib::MainContext::default().iteration(false);
    }
    logo(1503.0);
    assert_eq!(drawn(), Some(1503));
}

#[test]
fn a_character_is_not_shown_for_somebody_who_left_meanwhile() {
    let signed_in = Cell::new(Some(1));
    let load = |then| {
        for_the_same(
            || signed_in.get(),
            |user| {
                signed_in.set(then);
                Some(user * 10)
            },
        )
    };
    assert_eq!(load(Some(1)), Some((1, 10)));
    assert_eq!(load(Some(2)), Some((2, 20)));
    assert_eq!(load(None), None);
    assert_eq!(load(Some(1)), None);
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn signing_out_takes_the_character_off_the_logo() {
    // On a Frostbite day the solid logo stays, with nobody on it.
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var(branding::BRAND_ENV, "cordial") };
    adw::init().unwrap();
    let page = Page::new(&gtk::Label::new(None), Rc::default());
    let dir = profile::dir(&page.config().borrow().profile).unwrap();
    // As if somebody's were there. Nobody is signed in on this profile.
    page.imp().player_of.replace(Some((dir, true, LauncherLayout::Shelf)));
    page.imp().user.set(Some(156));
    page.parts().character.set_visible(true);
    page.look_again();
    let started = std::time::Instant::now();
    while page.parts().character.get_visible() {
        assert!(started.elapsed() < Duration::from_secs(10));
        glib::MainContext::default().iteration(false);
    }
    assert_eq!(page.imp().user.get(), None);
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_row_stays_the_same_button_when_its_creator_arrives() {
    adw::init().unwrap();
    let page = Page::new(&gtk::Label::new(None), Rc::default());
    // Closed, the list is not a stop for Tab.
    assert!(!page.parts().result.can_focus());
    let game = Game { universe: 1, place: 10, name: "A game".into(), ..Default::default() };
    page.expand("a");
    assert!(page.parts().result.can_focus());
    page.show_games(std::slice::from_ref(&game), None);
    let row = page.imp().found.borrow()[0].0.clone();
    let before = row.child();
    page.complete(&[Game { creator: "Somebody".into(), ..game }]);
    assert!(row.parent().is_some(), "a click that began on it would be lost");
    assert_eq!(page.imp().found.borrow()[0].0, row);
    assert_ne!(row.child(), before);
}

/// A row that needs more than the window has makes the page wider than it,
/// and the number of players and the Join button go off the edge.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_found_game_fits_a_narrow_window() {
    adw::init().unwrap();
    let page = Page::new(&gtk::Label::new(None), Rc::default());
    let game = Game {
        creator: "A studio with rather a long name".into(),
        verified: true,
        liked: Some(100),
        players: Some(1_234_567),
        universe: 1,
        name: "A game with rather a long name as well".into(),
        ..Default::default()
    };
    page.imp().history.replace(vec![Played { universe: 1, seconds: 360_000, ..Default::default() }]);
    let row = page.about_game(&game);
    let needs = row.measure(gtk::Orientation::Horizontal, -1).0;
    assert!(needs <= 260, "{needs}");
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn the_focus_stays_on_the_games_in_a_window_made_smaller() {
    use cordial_shell::network;
    adw::init().unwrap();
    let page = Page::new(&gtk::Label::new(None), Rc::default());
    // The page is made smaller inside the window, for the compositor may not give
    // a window its size.
    gtk::Window::builder().child(&page).default_width(1024).default_height(800).build().present();
    let resize = |width: i32| {
        page.set_margin_end(1024 - width);
        let started = std::time::Instant::now();
        // And some more: GTK moves a lost focus in the frame after.
        while page.width() != width || started.elapsed() < Duration::from_millis(300) {
            assert!(started.elapsed() < Duration::from_secs(10));
            glib::MainContext::default().iteration(false);
        }
        assert_eq!(page.imp().pocket.get(), width < 700);
    };
    // A profile whose check fails, so nothing is asked for.
    let dir = tempfile::tempdir().unwrap();
    let refuses = network::NetworkConfig { mode: network::Mode::VpnRequired, check: vec!["false".into()] };
    network::save(dir.path(), &refuses).unwrap();
    let games = &page.parts().played;
    games.show(&[Played { universe: 1, place: 10, ..Default::default() }], dir.path());
    resize(1000);
    assert!(games.focus_first());
    resize(480);
    assert!(played::has_focus_inside(games.row()));
    resize(1000);
    assert!(played::has_focus_inside(games));
    // Nor does Play lose it to them.
    page.parts().go.grab_focus();
    resize(480);
    assert!(page.parts().go.is_focus());
}

fn settle() {
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(300) {
        glib::MainContext::default().iteration(false);
    }
}

/// A page with one game played, in a window with room for every layout. Nothing
/// is asked for the profile the game is from, whose check fails.
fn shown(layout: LauncherLayout) -> (Page, Rc<RefCell<ShellConfig>>, gtk::Window, tempfile::TempDir) {
    use cordial_shell::network;
    let config = Rc::new(RefCell::new(ShellConfig::default()));
    config.borrow_mut().launcher_layout = layout;
    config.borrow_mut().logo_3d = false;
    let page = Page::new(&gtk::Label::new(None), config.clone());
    page.describe();
    let dir = tempfile::tempdir().unwrap();
    let refuses = network::NetworkConfig { mode: network::Mode::VpnRequired, check: vec!["false".into()] };
    network::save(dir.path(), &refuses).unwrap();
    page.parts().played.show(&[Played { universe: 1, place: 10, ..Default::default() }], dir.path());
    let window = gtk::Window::builder().default_width(1024).default_height(754).child(&page).build();
    window.present();
    settle();
    (page, config, window, dir)
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn the_header_bar_is_white_only_while_the_picture_is_under_it() {
    adw::init().unwrap();
    let (page, _, window, _dir) = shown(LauncherLayout::Backdrop);
    assert_eq!(page.imp().other.get(), Some(LauncherLayout::Backdrop));
    // As with a banner up: the page stays under the header bar's own colour.
    assert!(!window.has_css_class("over-picture"));
    page.set_top(46);
    settle();
    assert!(window.has_css_class("over-picture"));
    page.set_top(0);
    assert!(!window.has_css_class("over-picture"));
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn the_open_bar_does_not_leave_the_chosen_game_to_be_read() {
    // To read back what a screen reader is told.
    use libadwaita::glib::translate::ToGlibPtr;
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("GTK_A11Y", "test") };
    adw::init().unwrap();
    let (page, _, _window, _dir) = shown(LauncherLayout::Sidebar);
    let about = &page.parts().played.others().about;
    let told = || {
        (
            gtk::test_accessible_has_relation(&page.parts().go, gtk::AccessibleRelation::DescribedBy),
            // Whether it is true: GTK sets the state itself as well, to false.
            // SAFETY: a boolean state takes one gboolean, and the answer is null
            // where the value is that one.
            unsafe {
                let about: *mut gtk::ffi::GtkAccessible = about.upcast_ref::<gtk::Accessible>().to_glib_none().0;
                gtk::ffi::gtk_test_accessible_check_state(about, gtk::ffi::GTK_ACCESSIBLE_STATE_HIDDEN, 1).is_null()
            },
        )
    };
    assert_eq!(told(), (true, false));
    page.expand("");
    assert_eq!(told(), (false, true));
    page.collapse();
    assert_eq!(told(), (true, false));
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_layout_is_taken_up_by_a_refresh_and_not_at_a_resize_before() {
    adw::init().unwrap();
    let (page, config, _window, _dir) = shown(LauncherLayout::Shelf);
    config.borrow_mut().launcher_layout = LauncherLayout::PlayerCard;
    page.queue_resize();
    settle();
    assert_eq!(page.imp().other.get(), None);
    page.describe();
    settle();
    assert_eq!(page.imp().other.get(), Some(LauncherLayout::PlayerCard));
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn choosing_another_profile_cancels_the_search_and_drops_its_rows() {
    adw::init().unwrap();
    let config = Rc::new(RefCell::new(ShellConfig::default()));
    config.borrow_mut().profile = "one".into();
    let page = Page::new(&gtk::Label::new(None), config.clone());
    page.expand("a");
    let (asker, edit) = (page.asker().unwrap(), page.imp().edit.get());
    page.add_row(&page.parts().rows, &gtk::Box::default(), Some("10".into()), "A game".into());
    // Said again for the same profile, as when a build is installed.
    page.describe();
    assert!(!asker.cancelled() && page.imp().found.borrow().len() == 1);
    config.borrow_mut().profile = "two".into();
    page.describe();
    assert!(asker.cancelled() && page.imp().found.borrow().is_empty());
    assert!(page.imp().edit.get() > edit, "an answer for the old profile would still be shown");
}

#[test]
fn a_refused_search_is_asked_once_more_and_only_for_what_is_still_typed() {
    let busy = Err(Failed::Busy(Duration::from_secs(5)));
    let run = |first: Result<Vec<Game>, Failed>, wanted| {
        let (asked, paused) = (Cell::new(0), Cell::new(Duration::ZERO));
        let ask = || {
            asked.set(asked.get() + 1);
            std::future::ready(first.clone())
        };
        let pause = |long| {
            paused.set(long);
            std::future::ready(())
        };
        let answer = glib::MainContext::new().block_on(patiently(ask, pause, || wanted));
        assert_eq!(answer, first);
        (asked.get(), paused.get().as_secs())
    };
    assert_eq!(run(busy.clone(), true), (2, 5));
    assert_eq!(run(busy, false), (1, 5));
    assert_eq!(run(Err(Failed::NoAnswer), true), (1, 0));
    assert_eq!(run(Ok(Vec::new()), true), (1, 0));
}

#[test]
fn a_link_is_never_searched_for() {
    for link in [
        "https://www.roblox.com/share?code=abc&type=Server",
        "roblox.com/games/920587237/x?privateServerLinkCode=a b",
        "join me: https://www.roblox.com/games/1818/x?privateServerLinkCode=1",
        "920587237/x?privateServerLinkCode=1",
        "ro.blox.com/Ebh5?pid=share",
        "share?code=abc&type=Server",
        "roblox-player:1+launchmode:play+gameinfo:secret and more",
        "31415926535897932384626433832795",
        "99999999999999999999",
        "code: 31415926535897932384626433832795",
        "3f2a9c0de4b85147a6d0c9e8f7b61a25",
        "3f2a9c0d-e4b8-5147-a6d0-c9e8f7b61a25",
        "discord.gg/x",
        "join discord.gg/x now",
    ] {
        assert!(is_link(link), "{link}");
    }
    for name in [
        "phantom forces",
        "Adopt Me!",
        "[UPD] Tower: Defence",
        "ドア",
        "Natural Disaster Survival 2",
        "99 Nights in the Forest",
        "1v1.LOL",
        "[UPD 24.5] 1/2 Tycoon",
        "supercalifragilisticexpialidocious",
    ] {
        assert!(!is_link(name), "{name}");
    }
}

#[test]
fn a_private_server_code_is_never_shown() {
    let shown = |text: &str| describe_join(text, &deep_link::from_pasted(text).unwrap());
    assert_eq!(
        shown("https://www.roblox.com/games/920587237/x?privateServerLinkCode=12345"),
        ("Place 920587237".into(), "Private server, from your link".into())
    );
    assert_eq!(shown("roblox.com/share?code=12345&type=Server"), ("Private server".into(), "From your link".into()));
    assert_eq!(shown("roblox.com/games/1818"), ("Place 1818".into(), "From your link".into()));
    assert_eq!(shown("1818"), ("Place 1818".into(), "From its ID".into()));
}

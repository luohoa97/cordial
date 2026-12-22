use cordial_host_core::title_bar::TitleBar;
use cordial_window::host_window::HostWindow;
use libadwaita::prelude::*;
use std::time::Duration;

#[test]
#[ignore = "requires a Wayland display and CORDIAL_TITLE_BAR=hidden"]
fn hidden_title_bar_only_changes_mapped_game_window() {
    // Given real launcher and game windows in a process launched with Hidden.
    libadwaita::init().unwrap();
    let choice = TitleBar::from_env();
    assert_eq!(choice, TitleBar::Hidden, "launch this test with CORDIAL_TITLE_BAR=hidden");
    let launcher_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let launcher = HostWindow::new("Cordial launcher fixture", 640, 480, &launcher_content);
    let game = HostWindow::with_canvas("Cordial game fixture", 640, 480);

    // When both windows are mapped normally, without asking for fullscreen.
    launcher.present();
    game.present();
    launcher.wait_until_mapped(Duration::from_secs(5)).unwrap();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();

    // Then Hidden removes only game chrome; launcher controls remain available.
    assert!(!launcher.window().is_fullscreen());
    assert!(!game.window().is_fullscreen());
    assert!(launcher.toolbar().reveals_top_bars());
    assert!(launcher.toolbar().top_bar_height() > 0);
    assert!(!game.toolbar().reveals_top_bars());
    assert_eq!(game.toolbar().top_bar_height(), 0);
    println!(
        "title-bar fixture: mode={choice:?}, launcher_top_bar_height={}, game_top_bar_height={}",
        launcher.toolbar().top_bar_height(),
        game.toolbar().top_bar_height()
    );
    launcher.window().close();
    game.window().close();
}

/// Run GTK's main loop for `ms`, which is how an animated reveal is let finish.
fn spin(ms: u64) {
    let end = std::time::Instant::now() + Duration::from_millis(ms);
    let ctx = libadwaita::glib::MainContext::default();
    while std::time::Instant::now() < end {
        ctx.iteration(false);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The live change of ADR-044: a window that is already up takes a different
/// title bar without being rebuilt. Launched with the default, so every
/// assertion below is about a change and not about the starting state.
#[test]
#[ignore = "requires a Wayland display; launch without CORDIAL_TITLE_BAR"]
fn the_title_bar_can_change_while_the_game_window_is_up() {
    libadwaita::init().unwrap();
    assert_eq!(TitleBar::from_env(), TitleBar::Default, "launch this test without CORDIAL_TITLE_BAR");
    let game = HostWindow::with_canvas("Cordial live title bar fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(400);

    // Starting point: the ordinary bar.
    assert!(game.toolbar().reveals_top_bars());
    let ordinary = game.toolbar().top_bar_height();
    assert!(ordinary > 0);
    assert_eq!(game.title_bar(), TitleBar::Default);

    // Hidden takes it away, and the space with it.
    game.set_title_bar(TitleBar::Hidden);
    spin(800);
    assert_eq!(game.title_bar(), TitleBar::Hidden);
    assert!(!game.toolbar().reveals_top_bars());
    assert_eq!(game.toolbar().top_bar_height(), 0);

    // Compact brings it back shorter than the ordinary one; the stylesheet is
    // what makes the difference, so this is the only place it is measured.
    game.set_title_bar(TitleBar::Compact);
    spin(800);
    assert!(game.toolbar().reveals_top_bars());
    let compact = game.toolbar().top_bar_height();
    assert_eq!(compact, 30, "the ordinary bar is {ordinary}");
    // Nothing is cut off, and the gaps around the button match: both have been
    // reported as the x looking off.
    let bar = find(game.toolbar().upcast_ref(), &|w| w.css_name() == "headerbar").unwrap();
    let close = close_button(&bar).expect("the compact bar has a close button");
    let b = close.compute_bounds(&bar).unwrap();
    let gaps = (b.y(), compact as f32 - b.y() - b.height(), bar.width() as f32 - b.x() - b.width());
    assert_eq!((b.height(), gaps), (24.0, (3.0, 3.0, 3.0)), "button height, gaps above, below and right");

    // Control: back to the default restores exactly the height it started at,
    // so the compact sheet was removed and not merely outvoted.
    game.set_title_bar(TitleBar::Default);
    spin(800);
    assert_eq!(game.toolbar().top_bar_height(), ordinary);
    println!("title-bar live: default={ordinary} hidden=0 compact={compact} default-again={ordinary}");
    game.window().close();
}

/// The window keeps one row the engine's rectangle does not cover exactly when
/// no header bar is showing (ADR-056). The content rectangle is what the engine
/// is sized from, so it is the thing to measure: with the bar up it is the
/// window less the bar, and with the bar gone it must be the window less one
/// row, not the whole window. Without that row a compositor that culls hidden
/// surfaces sends the GTK surface no frame callbacks, and the editor never
/// shows. Launched with the default title bar, so every assertion is about a
/// change.
#[test]
#[ignore = "requires a Wayland display; launch without CORDIAL_TITLE_BAR"]
fn the_window_keeps_one_row_the_engine_does_not_cover_when_no_bar_shows() {
    libadwaita::init().unwrap();
    assert_eq!(TitleBar::from_env(), TitleBar::Default, "launch this test without CORDIAL_TITLE_BAR");
    let game = HostWindow::with_canvas("Cordial visibility anchor fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(600);

    // With the bar up the bar itself is the uncovered part: nothing is added.
    let bar = game.toolbar().top_bar_height();
    assert!(bar > 0);
    let (_, _, _, h_bar) = game.content_rect().unwrap();
    assert_eq!(h_bar + bar, game.window().height(), "bar up: content plus bar is the window");

    // With it gone, one row is left over.
    game.set_title_bar(TitleBar::Hidden);
    spin(800);
    let (_, _, _, h_hidden) = game.content_rect().unwrap();
    assert_eq!(h_hidden + 1, game.window().height(), "bar hidden: content plus one row is the window");

    // And it goes again when the bar comes back, so the strip is not a
    // permanent loss in the ordinary window.
    game.set_title_bar(TitleBar::Default);
    spin(800);
    let (_, _, _, h_back) = game.content_rect().unwrap();
    assert_eq!(h_back + bar, game.window().height(), "bar back: the strip is gone");
    println!(
        "visibility anchor: bar {bar}, content {h_bar} / {h_hidden} / {h_back}, window {}",
        game.window().height()
    );
    game.window().close();
}

/// Where the compositor draws title bars, the game window lets it (ADR-074):
/// the window carries no bar of its own in any mode, Hidden asks the compositor
/// for none, and the row ADR-056 needs is there except under KWin's own bar. The
/// launcher keeps its own bar, which holds controls.
///
/// The window's height is the reading that says the *compositor* acted, and not
/// only that Cordial asked: KWin fits its bar inside the same frame, so the
/// surface grows by the bar when the bar goes. sway keeps its own on a tiled
/// window whatever the window asks for.
#[test]
#[ignore = "requires KWin or sway; launch without CORDIAL_TITLE_BAR"]
fn the_compositor_draws_the_game_windows_bar_where_it_can() {
    libadwaita::init().unwrap();
    assert_eq!(TitleBar::from_env(), TitleBar::Default, "launch this test without CORDIAL_TITLE_BAR");
    let launcher =
        HostWindow::new("Cordial launcher fixture", 640, 480, &gtk4::Box::new(gtk4::Orientation::Vertical, 0));
    let game = HostWindow::with_canvas("Cordial server-side bar fixture", 640, 480);
    launcher.present();
    game.present();
    launcher.wait_until_mapped(Duration::from_secs(5)).unwrap();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(600);

    assert!(!launcher.server_side() && launcher.toolbar().reveals_top_bars());
    assert!(game.server_side(), "this compositor does not offer to draw title bars");

    let offers = |global: &str| {
        let display = gtk4::gdk::Display::default().unwrap().downcast::<gdk4_wayland::WaylandDisplay>().unwrap();
        display.query_registry(global)
    };
    let kwin = offers("org_kde_kwin_server_decoration_palette_manager");
    let under_bar = if kwin { 0 } else { 1 };
    let canvas_fills = |when: &str, row: i32| {
        assert!(!game.toolbar().reveals_top_bars(), "{when}: no second bar inside the window");
        let (x, y, w, h) = game.content_rect().unwrap();
        assert_eq!((x, y), (0, 0), "{when}: the canvas starts at the surface's own corner");
        assert_eq!((w, h + row), (game.window().width(), game.window().height()), "{when}: uncovered rows");
        game.window().height()
    };
    let with_bar = canvas_fills("default", under_bar);

    game.set_title_bar(TitleBar::Hidden);
    spin(600);
    assert!(!game.window().is_decorated());
    let hidden = canvas_fills("hidden", 1);
    assert!(hidden > with_bar || !kwin, "the compositor took its bar away: {with_bar} then {hidden}");

    game.set_title_bar(TitleBar::Default);
    spin(600);
    assert_eq!(canvas_fills("default again", under_bar), with_bar);

    game.set_fullscreen(true);
    spin(800);
    assert!(game.window().is_fullscreen());
    canvas_fills("fullscreen", 1);
    game.set_fullscreen(false);
    spin(800);
    assert_eq!(canvas_fills("after fullscreen", under_bar), with_bar);

    // An `AdwDialog` has nowhere to float inside a plain window, so a web page
    // is a window of its own here. Its `closed` is what raises the canvas again
    // (`webview_dialog_closed`), so that has to fire in this form too.
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    let dialog = libadwaita::Dialog::builder().title("page").child(&gtk4::Label::new(Some("page"))).build();
    let seen = closed.clone();
    dialog.connect_closed(move |_| seen.set(true));
    dialog.present(Some(game.window()));
    spin(600);
    let own = dialog.root().and_downcast::<gtk4::Window>().expect("the dialog is in a window");
    assert!(&own != game.window() && own.is_mapped());
    assert_eq!(own.transient_for().as_ref(), Some(game.window()), "it stays above the game");
    dialog.close();
    spin(600);
    assert!(closed.get(), "closing it is still reported");

    println!("server-side bar: {} px, window {with_bar} / hidden {hidden}", hidden - with_bar);
    launcher.window().close();
    game.window().close();
}

/// A game window has one bar, and it is Cordial's or the desktop's. labwc set
/// to let clients decorate offers the protocol and prefers not to use it, and
/// the window came up with GTK's own bar, which the Title bar setting cannot
/// reach (ADR-074).
#[test]
#[ignore = "requires a Wayland display; launch without CORDIAL_TITLE_BAR"]
fn the_game_window_never_gets_gtks_own_bar() {
    libadwaita::init().unwrap();
    let game = HostWindow::with_canvas("Cordial one bar fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(300);
    assert_eq!(game.toolbar().reveals_top_bars(), !game.server_side());
    assert!(!(game.server_side() && game.window().has_css_class("csd")), "GTK drew its own bar");
    println!("bar drawn by: {}", if game.server_side() { "the compositor" } else { "Cordial" });
    game.window().close();
}

/// The first mapped descendant `want` accepts, or `w` itself.
fn find(w: &gtk4::Widget, want: &dyn Fn(&gtk4::Widget) -> bool) -> Option<gtk4::Widget> {
    if w.is_mapped() && want(w) {
        return Some(w.clone());
    }
    std::iter::successors(w.first_child(), |c| c.next_sibling()).find_map(|c| find(&c, want))
}

fn close_button(w: &gtk4::Widget) -> Option<gtk4::Widget> {
    find(w, &|w| w.is::<gtk4::Button>() && w.has_css_class("close"))
}

/// Hyprland offers to decorate and then draws no bar, so 0.36.2 left the game
/// with no close button there, whichever Title bar was chosen (ADR-074).
#[test]
#[ignore = "requires Hyprland; launch without CORDIAL_TITLE_BAR"]
fn hyprland_gets_cordials_bar() {
    libadwaita::init().unwrap();
    assert_eq!(TitleBar::from_env(), TitleBar::Default, "launch this test without CORDIAL_TITLE_BAR");
    let game = HostWindow::with_canvas("Cordial Hyprland bar fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(600);
    assert!(!game.server_side(), "Hyprland was left to draw a bar it does not have");
    assert!(game.toolbar().reveals_top_bars() && game.toolbar().top_bar_height() > 0);
    assert!(close_button(game.toolbar().upcast_ref()).is_some(), "the bar has no close button");
    println!("bar on Hyprland: {} px", game.toolbar().top_bar_height());
    game.window().close();
}

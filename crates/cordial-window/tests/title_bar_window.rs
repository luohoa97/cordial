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

/// Something that keeps GTK's clock ticking, as the wait for a text box or web page
/// does, gets the display's rate. On GTK 4.14 it once got thousands of empty frames a
/// second, and web pages stood still behind them.
#[test]
#[ignore = "requires a Wayland display; launch without CORDIAL_TITLE_BAR"]
fn a_clock_kept_ticking_does_not_run_away() {
    libadwaita::init().unwrap();
    let game = HostWindow::with_canvas("Cordial frame clock fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(600);

    let clock = game.window().frame_clock().unwrap();
    let before = clock.frame_counter();
    clock.begin_updating();
    let end = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < end {
        game.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    clock.end_updating();
    let frames = clock.frame_counter() - before;
    println!("frame clock: {frames} frames in a second");
    assert!((1..1000).contains(&frames), "{frames} frames in a second");
    game.window().close();
}

/// With no header bar the engine covers the whole window, except while GTK has to
/// paint: a compositor that culls hidden surfaces sends it no frame callbacks, and
/// the editor never shows (ADR-056). Launched with the default title bar, so every
/// assertion is about a change.
#[test]
#[ignore = "requires a Wayland display; launch without CORDIAL_TITLE_BAR"]
fn one_row_is_uncovered_while_gtk_paints_when_no_bar_shows() {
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
    assert_eq!(game.uncovered_rows(true), 0, "bar up: a text box takes no row off the game");

    // With it gone the game gets every row, and gives one back for a text box.
    game.set_title_bar(TitleBar::Hidden);
    spin(800);
    let (_, _, _, h_hidden) = game.content_rect().unwrap();
    assert_eq!(h_hidden, game.window().height(), "bar hidden: the content is the window");
    assert_eq!(game.uncovered_rows(false), 0, "a quiet window is covered");
    // And stays so: asking to hear of GTK's last frame must not cause another.
    let ticks = std::rc::Rc::new(std::cell::Cell::new(0));
    let clock = game.window().frame_clock().unwrap();
    let (flushed, painted) = (ticks.clone(), ticks.clone());
    let handlers = [
        clock.connect_flush_events(move |_| flushed.set(flushed.get() + 1)),
        clock.connect_after_paint(move |_| painted.set(painted.get() + 1)),
    ];
    spin(1000);
    assert_eq!((ticks.get(), game.uncovered_rows(false)), (0, 0), "GTK's clock is still, the window covered");
    handlers.into_iter().for_each(|h| clock.disconnect(h));
    assert_eq!(game.uncovered_rows(true), 1, "a text box uncovers a row");

    game.set_title_bar(TitleBar::Default);
    spin(800);
    assert_eq!(game.uncovered_rows(true), 0, "bar back: the row is the game's again");
    let (_, _, _, h_back) = game.content_rect().unwrap();
    assert_eq!(h_back + bar, game.window().height(), "bar back: the strip is gone");
    println!(
        "visibility anchor: bar {bar}, content {h_bar} / {h_hidden} / {h_back}, window {}",
        game.window().height()
    );
    game.window().close();
}

/// Every size the canvas takes is one the engine rebuilds its frame buffers for, so
/// the bar's room is given and taken in one step and not slid (#126).
#[test]
#[ignore = "requires a Wayland display; launch without CORDIAL_TITLE_BAR"]
fn the_bar_comes_and_goes_without_resizing_the_canvas_many_times() {
    libadwaita::init().unwrap();
    assert_eq!(TitleBar::from_env(), TitleBar::Default, "launch this test without CORDIAL_TITLE_BAR");
    let game = HostWindow::with_canvas("Cordial resize count fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    spin(600);
    let animations = || game.window().settings().is_gtk_enable_animations();
    let before = animations();

    let sizes = |change: &dyn Fn()| {
        let size = || game.content_rect().map(|(_, _, w, h)| (w, h)).unwrap();
        let mut seen = vec![size()];
        change();
        for _ in 0..200 {
            spin(4);
            if *seen.last().unwrap() != size() {
                seen.push(size());
            }
        }
        seen
    };
    // At most one size on the way: GTK may take the window's new size and the bar's
    // room in either order.
    for (what, change) in [
        ("fullscreen", &(|| game.set_fullscreen(true)) as &dyn Fn()),
        ("windowed", &|| game.set_fullscreen(false)),
        ("hidden", &|| game.set_title_bar(TitleBar::Hidden)),
        ("shown", &|| game.set_title_bar(TitleBar::Default)),
    ] {
        let seen = sizes(change);
        println!("{what}: {seen:?}");
        assert!((2..=3).contains(&seen.len()), "{what}: {seen:?}");
    }
    assert_eq!(animations(), before, "the desktop's own choice about animations is back");
    game.window().close();
}

/// Where the compositor draws title bars, the game window lets it (ADR-074): no
/// bar of its own, Hidden asks for none, and a text box uncovers the ADR-056 row
/// except under KWin's bar. The window height shows the *compositor* acted: KWin fits its
/// bar inside the frame, so the surface grows when the bar goes. sway keeps its
/// bar on a tiled window regardless.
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
        assert_eq!((w, h), (game.window().width(), game.window().height()), "{when}: the canvas fills it");
        assert_eq!(game.uncovered_rows(true), row, "{when}: rows a text box uncovers");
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

    // A web page floats inside this window as it does inside an `adw::Window`
    // (ADR-103), and its `closed` is what raises the canvas again.
    for fullscreen in [false, true] {
        game.set_fullscreen(fullscreen);
        spin(800);
        let closed = std::rc::Rc::new(std::cell::Cell::new(false));
        let button = gtk4::Button::with_label("page");
        let dialog = libadwaita::Dialog::builder().title("page").child(&button).build();
        dialog.set_content_width(300);
        dialog.set_content_height(200);
        let seen = closed.clone();
        dialog.connect_closed(move |_| seen.set(true));
        dialog.present(Some(game.toolbar()));
        spin(600);
        assert_eq!(
            dialog.root().and_downcast::<gtk4::Window>().as_ref(),
            Some(game.window()),
            "fullscreen {fullscreen}"
        );
        assert!(button.is_mapped() && button.width() > 0);
        let focus = gtk4::prelude::GtkWindowExt::focus(game.window()).expect("something has the focus");
        assert!(focus.is_ancestor(&dialog), "the keyboard is the page's");
        dialog.close();
        spin(600);
        assert!(closed.get(), "closing it is still reported");
        assert!(!button.is_mapped());
    }
    game.set_fullscreen(false);
    spin(800);
    assert_eq!(canvas_fills("after the pages", under_bar), with_bar);

    println!("server-side bar: {} px, window {with_bar} / hidden {hidden}", hidden - with_bar);
    launcher.window().close();
    game.window().close();
}

/// A game window has one bar, and it is Cordial's or the desktop's. labwc set
/// to let clients decorate offers the protocol and prefers not to use it, which
/// must not leave GTK's own bar: the Title bar setting cannot reach that
/// (ADR-074).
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

/// A window closed while the launch waits for it ends the wait, and says so.
#[test]
#[ignore = "requires a Wayland display"]
fn a_window_closed_while_it_opens_is_not_waited_for() {
    libadwaita::init().unwrap();
    let game = HostWindow::with_canvas("Cordial closed window fixture", 640, 480);
    game.present();
    game.wait_until_mapped(Duration::from_secs(5)).unwrap();
    assert!(!game.closed(), "an open window: {}", game.state());

    game.window().close();
    let asked = std::time::Instant::now();
    game.wait_until_mapped(Duration::from_secs(30)).unwrap_err();
    assert!(asked.elapsed() < Duration::from_secs(10), "it waited for a window that was gone");
    assert!(game.closed(), "a closed window: {}", game.state());
    assert!(game.wl_surface().is_none(), "a close is what takes the surface away");
}

/// However a web window with a window of its own goes, `closed` is sent once and the
/// engine's own close finds nothing left. In this file because release.yml runs it on
/// Ubuntu 24.04, whose libadwaita never sends `closed` for such a window (#795).
#[cfg(feature = "webview")]
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_closed_web_window_of_its_own_says_so_once() {
    libadwaita::init().unwrap();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    for how in ["its close button", "the engine", "being destroyed"] {
        // No room for a dialog in it, so the page gets a window of its own (ADR-103).
        let game = gtk4::Window::new();
        game.present();
        let dialog = cordial_window::webview::open(&game, &request).expect("the policy allows about:blank");
        let own = dialog.root().and_downcast::<gtk4::Window>().expect("a window");
        assert_ne!(own, game, "the page is in a window of its own");
        let times = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = times.clone();
        dialog.connect_closed(move |_| seen.set(seen.get() + 1));
        spin(500);
        assert_eq!(times.get(), 0);

        match how {
            "the engine" => assert!(cordial_window::webview::close_current()),
            "being destroyed" => own.destroy(),
            _ => own.close(),
        }
        drop(own);
        spin(500);
        assert_eq!(times.get(), 1, "closed by {how}");
        assert!(!cordial_window::webview::close_current(), "nothing is open after {how}");
        game.destroy();
    }
}

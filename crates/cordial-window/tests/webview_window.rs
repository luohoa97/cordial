//! Needs a display, so `tools/display-tests.sh` runs it.
#![cfg(feature = "webview")]

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::prelude::*;
use webkit6::prelude::*;

/// Run the main loop until `done`, or for `limit`.
fn run(limit: u64, done: impl Fn() -> bool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(limit);
    while !done() && std::time::Instant::now() < until {
        while glib::MainContext::default().iteration(false) {}
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A closed web window that is still alive keeps its web process, and the page
/// in it, running.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_closed_web_window_is_freed() {
    adw::init().unwrap();
    // A headless display may draw no frames, and a closing animation would then
    // never end.
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let request =
        cordial_window::webview::WindowRequest { url: "https://www.roblox.com/".into(), ..Default::default() };
    // Both kinds of host window: plain where the compositor draws the title bar,
    // libadwaita's where Cordial does.
    for window in [gtk4::Window::new(), adw::Window::new().upcast()] {
        window.present();
        let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows roblox.com");
        let toolbar = dialog.child().and_downcast::<adw::ToolbarView>().expect("toolbar");
        let view = toolbar.content().and_downcast::<webkit6::WebView>().expect("web view");
        // What is measured is the window's lifetime, not anything the page does.
        view.stop_loading();
        let (weak_dialog, weak_view) = (dialog.downgrade(), view.downgrade());
        drop((toolbar, view));
        run(1, || false);

        assert!(dialog.close(), "the close was refused");
        drop(dialog);
        // WebKit lets go of a view only once its own calls have been answered.
        let closed = std::time::Instant::now();
        run(15, || weak_dialog.upgrade().is_none() && weak_view.upgrade().is_none());

        let kind = window.type_();
        println!("{kind}: waited {:?}", closed.elapsed());
        assert!(weak_dialog.upgrade().is_none(), "the dialog outlived its close on a {kind}");
        assert!(weak_view.upgrade().is_none(), "the web view outlived its dialog on a {kind}");
        window.destroy();
    }
}

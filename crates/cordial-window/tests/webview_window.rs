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

/// What `script` answers in the page.
fn ask(page: &webkit6::WebView, script: &str) -> String {
    let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = answer.clone();
    page.evaluate_javascript(script, None, None, gtk4::gio::Cancellable::NONE, move |r| {
        *slot.borrow_mut() = Some(r.map_or_else(|e| e.to_string(), |v| v.to_str().to_string()));
    });
    run(10, || answer.borrow().is_some());
    let answer = answer.borrow_mut().take();
    answer.expect("the page never answered")
}

/// Keeps the text of every log line.
struct Lines(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for Lines {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message<'a>(&'a mut String);
        impl tracing::field::Visit for Message<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    *self.0 = format!("{value:?}");
                }
            }
        }
        let mut line = String::new();
        event.record(&mut Message(&mut line));
        self.0.lock().unwrap().push(line);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// WebKit's own setting for this prints nothing for a session kept in memory,
/// and said nothing about it.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_log_the_console_when_asked_to() {
    std::env::set_var("CORDIAL_WEBVIEW_CONSOLE_LOG", "1");
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    tracing::subscriber::set_global_default(Lines(lines.clone())).expect("the only subscriber");
    adw::init().unwrap();
    let window = gtk4::Window::new();
    window.present();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
    page_in(&dialog).load_html(
        r#"<meta http-equiv="Content-Security-Policy" content="img-src 'none'"><body>
        <script>console.log("first", { answer: 42 }); console.error("two\nlines"); Promise.reject(new Error("rejected"));</script>
        <script>missing();</script>
        <iframe srcdoc="<script>console.warn('from a frame')</script>"></iframe>
        <img src="https://www.roblox.com/x.png">"#,
        Some("https://www.roblox.com/"),
    );
    for wanted in [
        r#""log at www.roblox.com: first {\"answer\":42}""#,
        r#""error at www.roblox.com: two\nlines""#,
        r#""unhandled rejection at www.roblox.com: Error: rejected"#,
        r#""uncaught at www.roblox.com: ReferenceError"#,
        r#""warn at about:: from a frame""#,
        r#""refused by the page's policy at www.roblox.com: img-src https://www.roblox.com/x.png""#,
    ] {
        let said = || lines.lock().unwrap().iter().any(|line| line.contains(wanted));
        run(5, said);
        assert!(said(), "no {wanted} in {:#?}", lines.lock().unwrap());
    }
}

/// Close a web window, and fail if it or its page is still there afterwards.
fn close_and_expect_freed(dialog: adw::Dialog, what: &str) {
    let view = page_in(&dialog);
    // What is measured is the window's lifetime, not anything the page does.
    view.stop_loading();
    let (weak_dialog, weak_view) = (dialog.downgrade(), view.downgrade());
    drop(view);
    run(1, || false);

    assert!(dialog.close(), "the close of {what} was refused");
    drop(dialog);
    // WebKit lets go of a view only once its own calls have been answered.
    let closed = std::time::Instant::now();
    run(15, || weak_dialog.upgrade().is_none() && weak_view.upgrade().is_none());

    println!("{what}: waited {:?}", closed.elapsed());
    assert!(weak_dialog.upgrade().is_none(), "the dialog outlived its close: {what}");
    assert!(weak_view.upgrade().is_none(), "the web view outlived its dialog: {what}");
}

fn page_in(dialog: &adw::Dialog) -> webkit6::WebView {
    let toolbar = dialog.child().and_downcast::<adw::ToolbarView>().expect("toolbar");
    toolbar.content().and_downcast().expect("web view")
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
    // libadwaita's where Cordial does. Only the second draws the dialog inside
    // itself, and that is where one was kept.
    for window in [gtk4::Window::new(), adw::Window::new().upcast()] {
        window.set_default_size(1280, 720);
        window.present();
        let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows roblox.com");
        let page = page_in(&dialog);
        page.load_html("<p>size</p>", Some("https://www.roblox.com/"));
        run(10, || !page.is_loading());
        // The window the page is in: its own on a plain host, the host itself on
        // libadwaita's, which a small display may have shrunk.
        let (width, height) = if window.is::<adw::Window>() { window.default_size() } else { (900, 700) };
        let size = format!("{width}x{height}");
        assert_eq!(ask(&page, "outerWidth + 'x' + outerHeight"), size, "{}", window.type_().name());
        drop(page);
        if let Some(host) = window.downcast_ref::<adw::Window>() {
            // A window the page opens for itself is built separately.
            let page = page_in(&dialog);
            let settings = webkit6::prelude::WebViewExt::settings(&page).expect("settings");
            settings.set_javascript_can_open_windows_automatically(true);
            page.load_html("<p>opener</p>", Some("https://www.roblox.com/"));
            run(10, || !page.is_loading());
            ask(&page, "window.popup = window.open('https://www.roblox.com/'); ''");
            let popup = || host.visible_dialog().filter(|d| d != &dialog);
            run(10, || popup().is_some());
            let popup = popup().expect("the page's pop-up");
            assert_eq!(ask(&page, "String(popup.closed)"), "false");
            close_and_expect_freed(popup, "a pop-up");
            // Its view is disposed of rather than freed, which clears a weak
            // reference just the same. The page is what must be gone.
            run(5, || ask(&page, "String(popup.closed)") == "true");
            assert_eq!(ask(&page, "String(popup.closed)"), "true", "the pop-up's page outlived its window");
        }
        close_and_expect_freed(dialog, window.type_().name());
        window.destroy();
    }
}

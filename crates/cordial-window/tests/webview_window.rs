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

/// The engine acts on what the bridge brings it, and is told the address of the
/// page, not of whatever a frame in it holds.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_bridge_answers_the_page_and_no_frame_inside_it() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = commands.clone();
    cordial_window::webview::set_bridge_sink(move |command| sink.lock().unwrap().push(command.to_string()));

    let window = gtk4::Window::new();
    window.set_default_size(1280, 720);
    window.present();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
    let page = page_in(&dialog);
    // The sandboxed frame has an origin of its own, as a frame from another site has.
    page.load_html(
        r#"<body><script>
          const told = [];
          addEventListener("message", (e) => told.push(e.data));
          const inside = (name) => `<script>
            let sent = "";
            for (const handler of ["executeRoblox", "RobloxWKHybrid"]) {
              try {
                window.webkit.messageHandlers[handler].postMessage({ command: "{}", frame: "${name}" });
                sent += " " + handler;
              } catch (_) {}
            }
            const has = [typeof window.webkit, typeof window.__globalRobloxAndroidBridge__];
            parent.postMessage("${name}: " + has + sent, "*");
          <\/script>`;
          for (const [name, sandbox] of [["same origin"], ["other origin", "allow-scripts"]]) {
            const frame = document.createElement("iframe");
            if (sandbox) frame.sandbox = sandbox;
            frame.srcdoc = inside(name);
            document.body.append(frame);
          }
        </script>"#,
        Some("https://www.roblox.com/"),
    );
    run(10, || ask(&page, "String(told.length)") == "2");
    assert_eq!(
        ask(&page, "told.sort().join('; ')"),
        "other origin: undefined,undefined; same origin: undefined,undefined"
    );

    // Sent last, so that whatever a frame got through is already in the list.
    let call = r#"window.__globalRobloxAndroidBridge__.executeRoblox('{"from":"the page"}'); 'sent'"#;
    assert_eq!(ask(&page, call), "sent");
    run(5, || !commands.lock().unwrap().is_empty());
    assert_eq!(*commands.lock().unwrap(), [r#"{"from":"the page"}"#]);
    // A command that is not JSON is the page's error to see, not a silent loss.
    let malformed = "try { __globalRobloxAndroidBridge__.executeRoblox('no'); 'sent' } catch (_) { 'refused' }";
    assert_eq!(ask(&page, malformed), "refused");
}

//! Needs a display, so `tools/display-tests.sh` runs it.
#![cfg(feature = "webview")]
#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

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
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_WEBVIEW_CONSOLE_LOG", "1") };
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

/// WebKit alone goes by `LANG` here and would say `en-CA`.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_name_the_language_of_the_desktop() {
    for name in ["LC_ALL", "LC_MESSAGES"] {
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::remove_var(name) };
    }
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("LANG", "en_CA.UTF-8");
        std::env::set_var("LANGUAGE", "fr_CA:en_CA");
    }
    adw::init().unwrap();
    let window = gtk4::Window::new();
    window.present();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
    assert_eq!(ask(&page_in(&dialog), "navigator.language"), "fr-CA");
}

/// The second window of a run used to look blank where the desktop publishes no
/// font resolution, as on a headless display.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_closed_web_window_leaves_the_next_its_scale() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let window = gtk4::Window::new();
    window.set_default_size(1280, 720);
    window.present();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    let sizes = [(); 2].map(|()| {
        let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
        let page = page_in(&dialog);
        run(10, || !page.is_loading());
        // The scale is settled once the window is on a monitor.
        run(1, || false);
        let size = ask(&page, "devicePixelRatio + ' ' + innerWidth");
        drop(page);
        close_and_expect_freed(dialog, "a web window");
        size
    });
    assert_eq!(sizes[0], sizes[1]);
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
    // Every kind of host window: a bare one, the game's where the compositor draws
    // the title bar (ADR-103), and libadwaita's where Cordial does. The last two draw
    // the dialog inside themselves, and that is where one was kept.
    let content: gtk4::Widget = gtk4::Label::new(Some("game")).upcast();
    let roomy = gtk4::Window::new();
    roomy.set_child(Some(&cordial_window::host_window::with_room_for_dialogs(&content)));
    for (window, inside) in [(gtk4::Window::new(), false), (roomy, true), (adw::Window::new().upcast(), true)] {
        window.set_default_size(1280, 720);
        window.present();
        let parent = if content.is_ancestor(&window) { content.clone() } else { window.clone().upcast() };
        let dialog = cordial_window::webview::open(&parent, &request).expect("the policy allows roblox.com");
        assert_eq!(dialog.root().is_some_and(|root| root == *window.upcast_ref::<gtk4::Root>()), inside);
        let page = page_in(&dialog);
        page.load_html("<p>size</p>", Some("https://www.roblox.com/"));
        run(10, || !page.is_loading());
        // The window the page is in: its own over a bare one, else the host itself,
        // which a small display may have shrunk.
        let (width, height) = if inside { window.default_size() } else { (900, 700) };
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

/// The engine can close a page while its pop-up is up, and the game is then drawn
/// over anything left in the window.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_pop_ups_close_with_their_page() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    // Drawn inside the window, and as windows of their own.
    for host in [adw::Window::new().upcast(), gtk4::Window::new()] {
        host.present();
        let dialog = cordial_window::webview::open(&host, &request).expect("the policy allows about:blank");
        let page = page_in(&dialog);
        webkit6::prelude::WebViewExt::settings(&page).unwrap().set_javascript_can_open_windows_automatically(true);
        run(10, || !page.is_loading());
        let pages = || {
            let mut found = Vec::new();
            for window in gtk4::Window::list_toplevels() {
                find::<webkit6::WebView>(&window, &|page| page.is_mapped(), &mut found);
            }
            found.len()
        };
        ask(&page, "window.open('about:blank'); ''");
        run(10, || pages() == 2);
        assert_eq!(pages(), 2, "no pop-up over {}", host.type_().name());

        assert!(cordial_window::webview::close_current());
        run(10, || pages() == 0);
        assert_eq!(pages(), 0, "something was left open over {}", host.type_().name());
        host.destroy();
    }
}

/// Every `T` in `root` that is `wanted`.
fn find<T: IsA<gtk4::Widget>>(root: &gtk4::Widget, wanted: &dyn Fn(&T) -> bool, found: &mut Vec<T>) {
    if let Some(widget) = root.downcast_ref::<T>().filter(|w| wanted(w)) {
        found.push(widget.clone());
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        find(&widget, wanted, found);
        child = widget.next_sibling();
    }
}

/// How many windows say their page stopped working.
fn stopped() -> usize {
    let mut found = Vec::new();
    for window in gtk4::Window::list_toplevels() {
        find::<adw::StatusPage>(&window, &|page| page.title() == "This page stopped working", &mut found);
    }
    found.len()
}

fn press(dialog: &adw::Dialog, label: &str) {
    let mut found = Vec::new();
    find::<gtk4::Button>(dialog.upcast_ref(), &|b| b.label().as_deref() == Some(label), &mut found);
    found.first().expect(label).emit_clicked();
}

/// A page whose process ends leaves a message in its window, and is not loaded
/// again until asked.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_offer_a_reload_when_the_page_stops_working() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let window = gtk4::Window::new();
    window.set_default_size(1280, 720);
    window.present();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
    let page = page_in(&dialog);
    run(10, || !page.is_loading());
    page.load_uri("about:blank#kept");
    run(10, || !page.is_loading() && page.uri().as_deref() == Some("about:blank#kept"));
    let loads = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = loads.clone();
    page.connect_load_changed(move |_, event| {
        if event == webkit6::LoadEvent::Started {
            seen.set(seen.get() + 1);
        }
    });

    // Twice, since the page brought back can end too.
    for crash in 1..=2 {
        page.terminate_web_process();
        run(10, || stopped() == 1);
        assert_eq!(stopped(), 1, "no message after crash {crash}");
        assert!(page.root().is_none(), "the page can still be given input");
        run(1, || false);
        assert_eq!(loads.get(), crash - 1, "loaded again unasked");
        press(&dialog, "Reload");
        run(10, || loads.get() == crash && !page.is_loading());
        assert_eq!(stopped(), 0);
        assert!(page.root().is_some());
        assert_eq!(ask(&page, "location.href"), "about:blank#kept");
    }

    // A pop-up is a web view too, and shares its opener's process.
    ask(&page, "window.open('about:blank'); ''");
    run(10, || gtk4::Window::list_toplevels().len() == 3);
    run(1, || false);
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = closed.clone();
    dialog.connect_closed(move |_| seen.set(true));
    page.terminate_web_process();
    run(10, || stopped() == 2);
    assert_eq!(stopped(), 2, "the pop-up says nothing");

    press(&dialog, "Close");
    run(10, || closed.get());
    assert!(closed.get(), "the window did not close");
    assert!(!cordial_window::webview::close_current(), "it is still counted as open");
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
            // By the page's own two ways in. A frame of the page's origin is the
            // page to a browser, so only the others try the object above them.
            const command = '{"from":"${name}"}';
            const detail = JSON.stringify(["executeRoblox", command]);
            document.dispatchEvent(new CustomEvent("cordial-bridge", { cancelable: true, detail }));
            if (origin === "null") {
              try { top.__globalRobloxAndroidBridge__.executeRoblox(command); sent += " top"; } catch (_) {}
            }
            const has = [typeof window.webkit, typeof window.__globalRobloxAndroidBridge__];
            top.postMessage("${name}: " + has + sent, "*");
          <\/script>`;
          const blob = (text) => URL.createObjectURL(new Blob([text], { type: "text/html" }));
          // A frame of another origin, with a blob: frame of its own.
          const theirs = `<script>
            const frame = document.createElement("iframe");
            const text = ${JSON.stringify(inside("their blob")).replaceAll("</", "<\\/")};
            frame.src = URL.createObjectURL(new Blob([text], { type: "text/html" }));
            document.documentElement.append(frame);
          <\/script>`;
          for (const [attribute, value, sandbox] of [
            ["srcdoc", inside("same origin")],
            ["srcdoc", inside("other origin"), "allow-scripts"],
            ["srcdoc", theirs, "allow-scripts"],
            ["src", blob(inside("blob"))],
            ["src", "data:text/html," + encodeURIComponent(inside("data"))],
          ]) {
            const frame = document.createElement("iframe");
            if (sandbox) frame.sandbox = sandbox;
            frame[attribute] = value;
            document.body.append(frame);
          }
        </script>"#,
        Some("https://www.roblox.com/"),
    );
    run(10, || ask(&page, "String(told.length)") == "5");
    let none =
        ["blob", "data", "other origin", "same origin", "their blob"].map(|f| format!("{f}: undefined,undefined"));
    assert_eq!(ask(&page, "told.sort().join('; ')"), none.join("; "));

    // Sent last, so that whatever a frame got through is already in the list.
    let call = r#"window.__globalRobloxAndroidBridge__.executeRoblox('{"from":"the page"}'); 'sent'"#;
    assert_eq!(ask(&page, call), "sent");
    run(5, || !commands.lock().unwrap().is_empty());
    assert_eq!(*commands.lock().unwrap(), [r#"{"from":"the page"}"#]);
    // A command that is not JSON is the page's error to see, not a silent loss.
    let malformed = "try { __globalRobloxAndroidBridge__.executeRoblox('no'); 'sent' } catch (_) { 'refused' }";
    assert_eq!(ask(&page, malformed), "refused");
}

/// Open a web window on `window`, let `script` run in a roblox.com page in it,
/// close it, and return what the script answered. No network: the window opens
/// on `about:blank` and the page is supplied here.
fn visit(window: &gtk4::Window, login: Option<&str>, script: &str) -> String {
    let request = cordial_window::webview::WindowRequest {
        url: "about:blank".into(),
        roblox_session_cookie: login.map(str::to_string),
        ..Default::default()
    };
    let dialog = cordial_window::webview::open(window, &request).expect("the policy allows about:blank");
    let page = page_in(&dialog);
    run(10, || !page.is_loading());
    page.load_html("<p>visit</p>", Some("https://www.roblox.com/"));
    run(10, || !page.is_loading() && page.uri().as_deref() == Some("https://www.roblox.com/"));
    assert_eq!(ask(&page, "document.body.innerText"), "visit", "a later window must still show its page");
    let answer = ask(&page, script);
    // The jar hears of a cookie after the page does.
    run(1, || false);
    drop(page);
    close_and_expect_freed(dialog, "a visit");
    answer
}

/// Each window used to start as a visitor no page had met before.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_share_cookies_until_the_account_changes() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let window = gtk4::Window::new();
    window.set_default_size(1280, 720);
    window.present();
    const READ: &str = "document.cookie";
    let set =
        |cookie: &str| format!("document.cookie = '{cookie}; path=/; domain=.roblox.com; secure'; document.cookie");

    assert_eq!(visit(&window, None, &set("visitor=1")), "visitor=1");
    assert_eq!(visit(&window, None, READ), "visitor=1", "the second window is the same visitor");
    // The engine's login is `HttpOnly`, so the page does not list it.
    assert_eq!(visit(&window, Some("fake-a"), READ), "visitor=1", "and still is once signed in");
    cordial_window::webview::forget_cookies();
    assert_eq!(visit(&window, Some("fake-b"), READ), "", "another account starts afresh");

    // A page that signs in without the engine leaves a jar nobody can place.
    assert_eq!(visit(&window, None, &set("visitor=2")), "visitor=2");
    visit(&window, None, &set(".ROBLOSECURITY=fake-c"));
    assert_eq!(visit(&window, None, READ), "");
}

/// Another account can open a window while WebKit is still answering what the
/// last jar holds. WebKit crashes if that answer outlives the jar.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_cookies_can_be_forgotten_while_they_are_read() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let window = gtk4::Window::new();
    window.present();
    for _ in 0..10 {
        let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
        let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
        let session = page_in(&dialog).network_session().expect("a session");
        close_and_expect_freed(dialog, "a window");
        let changed = std::rc::Rc::new(std::cell::Cell::new(false));
        let jar = session.cookie_manager().expect("a cookie jar");
        let seen = changed.clone();
        jar.connect_changed(move |_| seen.set(true));
        let cookie = webkit6::soup::Cookie::new("visitor", "1", ".roblox.com", "/", -1);
        jar.add_cookie(&cookie, gtk4::gio::Cancellable::NONE, |_| ());
        drop(jar);
        while !changed.get() {
            glib::MainContext::default().iteration(true);
        }
        drop(session);
        cordial_window::webview::forget_cookies();
        run(1, || false);
    }
    // Also so that a session is left: without one, WebKit aborts in the test
    // harness's `exit`, which is not on GTK's thread. The client uses `_exit`.
    assert_eq!(visit(&window, None, "document.cookie"), "");
}

/// The same for a window closed the moment it opens, with its first cookies
/// still on their way.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_can_close_before_they_have_their_cookies() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    for wait in 0..20 {
        let window = gtk4::Window::new();
        window.present();
        let request = cordial_window::webview::WindowRequest {
            url: "about:blank".into(),
            roblox_session_cookie: Some("fake-login".into()),
            device_cookies: vec![("GuestData", "fake".into(), false)],
            theme: Some("dark"),
            ..Default::default()
        };
        let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
        for _ in 0..wait {
            glib::MainContext::default().iteration(false);
        }
        dialog.close();
        drop(dialog);
        window.destroy();
        cordial_window::webview::forget_cookies();
        run(1, || false);
        println!("closed after {wait} turns of the main loop");
    }

    // And one closed while its page loads, from a server that never answers.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let proxy = format!("http://{}", server.local_addr().unwrap());
    for wait in [0, 20, 100, 400] {
        let window = gtk4::Window::new();
        window.present();
        let mut request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
        let first = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
        let session = page_in(&first).network_session().expect("a session");
        let settings = webkit6::NetworkProxySettings::new(Some(&proxy), &[]);
        session.set_proxy_settings(webkit6::NetworkProxyMode::Custom, Some(&settings));
        drop(session);
        request.url = "https://www.roblox.com/".into();
        request.roblox_session_cookie = Some("fake-login".into());
        let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows roblox.com");
        let asked = std::cell::RefCell::new(None);
        run(10, || {
            asked.replace_with(|had| had.take().or_else(|| server.accept().ok()));
            asked.borrow().is_some()
        });
        assert!(asked.borrow().is_some(), "the page never asked the server");
        std::thread::sleep(std::time::Duration::from_millis(wait));
        assert!(page_in(&dialog).is_loading());
        first.close();
        dialog.close();
        drop((first, dialog));
        window.destroy();
        cordial_window::webview::forget_cookies();
        run(1, || false);
        println!("closed {wait} ms into a load");
    }
    // As in the test above.
    let window = gtk4::Window::new();
    window.present();
    assert_eq!(visit(&window, None, "document.cookie"), "");
}

/// What the runtime would have put in the secret store.
static SAVED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Between runs the jar is what the store kept of it, and the login is not in it.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_windows_keep_cookies_for_the_next_run_but_not_the_login() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let window = gtk4::Window::new();
    window.set_default_size(1280, 720);
    window.present();
    cordial_window::webview::keep_cookies_in(cordial_window::webview::CookieStore {
        load: || SAVED.lock().unwrap().clone(),
        save: |text| *SAVED.lock().unwrap() = Some(text.into()),
        forget: || *SAVED.lock().unwrap() = None,
    });
    const READ: &str = "document.cookie";
    const SET: &str = "for (const c of ['visitor=1; max-age=3600', 'until-closed=1', 'GuestData=page; max-age=3600']) \
        document.cookie = c + '; path=/; domain=.roblox.com; secure'; document.cookie";
    let saved = || SAVED.lock().unwrap().clone().unwrap_or_default();

    visit(&window, Some("fake-login"), SET);
    run(10, || saved().contains("visitor"));
    assert!(saved().contains("visitor"), "nothing was saved");
    for name in ["fake-login", "ROBLOSECURITY", "until-closed", "GuestData"] {
        assert!(!saved().contains(name), "{name} was saved");
    }
    // A new run starts without a jar.
    cordial_window::webview::forget_cookies();
    assert_eq!(visit(&window, Some("fake-login"), READ), "visitor=1");

    // A page that signs in by itself: nobody knows whose cookies these are now.
    // Its login comes from the server, since script may not replace the engine's.
    let request = cordial_window::webview::WindowRequest {
        url: "about:blank".into(),
        roblox_session_cookie: Some("fake-login".into()),
        ..Default::default()
    };
    let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
    let jar = page_in(&dialog).network_session().and_then(|s| s.cookie_manager()).expect("a cookie jar");
    let mut other = webkit6::soup::Cookie::new(".ROBLOSECURITY", "fake-other", ".roblox.com", "/", -1);
    other.set_http_only(true);
    jar.add_cookie(&other, gtk4::gio::Cancellable::NONE, |added| added.expect("the cookie is accepted"));
    run(5, || saved().is_empty());
    assert_eq!(saved(), "");
    // WebKit crashes when a jar outlives its session.
    drop(jar);
    close_and_expect_freed(dialog, "a window signed in by itself");
    assert_eq!(visit(&window, Some("fake-login"), READ), "");
}

/// Pages put what they build themselves into frames, by `blob:` and `data:`
/// address among others. The page itself may not go to one: there would be no
/// host to show for it.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn web_frames_may_show_what_a_page_built_and_the_page_itself_may_not() {
    adw::init().unwrap();
    gtk4::Settings::default().expect("settings").set_gtk_enable_animations(false);
    let window = gtk4::Window::new();
    window.set_default_size(1280, 720);
    window.present();
    let request = cordial_window::webview::WindowRequest { url: "about:blank".into(), ..Default::default() };
    let dialog = cordial_window::webview::open(&window, &request).expect("the policy allows about:blank");
    let page = page_in(&dialog);
    page.load_html(
        r#"<body><script>
          const told = [];
          addEventListener("message", (e) => told.push(e.data));
          const inside = (name) => `<script>top.postMessage("${name}", "*")<\/script>`;
          const blob = (text) => URL.createObjectURL(new Blob([text], { type: "text/html" }));
          const frame = (set) => { const f = document.createElement("iframe"); set(f); document.body.append(f); };
          frame((f) => (f.srcdoc = inside("srcdoc")));
          frame((f) => (f.src = blob(inside("blob"))));
          frame((f) => (f.src = "data:text/html," + encodeURIComponent(inside("data"))));
        </script>"#,
        Some("https://www.roblox.com/"),
    );
    run(10, || ask(&page, "String(told.length)") == "3");
    assert_eq!(ask(&page, "told.sort().join()"), "blob,data,srcdoc");

    for go in [
        "location.href = blob('<p>moved'); ''",
        "location.href = 'data:text/html,<p>moved'; ''",
        // A frame may ask for the page around it to go somewhere too.
        "frame((f) => (f.srcdoc = `<script>top.location = '${blob('<p>moved')}'<\\/script>`)); ''",
    ] {
        ask(&page, go);
        run(2, || page.uri().is_some_and(|uri| !uri.starts_with("https:")));
        assert_eq!(page.uri().as_deref(), Some("https://www.roblox.com/"), "after {go}");
        assert_eq!(ask(&page, "String(told.length)"), "3", "the page was replaced after {go}");
    }
}

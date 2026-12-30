use super::*;

/// Pins the promise the button makes, and the sentence that keeps
/// "download" from reading as "trust whatever arrives".
#[test]
fn the_screen_promises_a_download_and_says_what_is_checked() {
    assert!(ADVICE.contains("downloads Roblox for you"));
    assert!(ADVICE.contains("its own copy"));
    assert!(CHECKED.contains("signing certificate"));
    assert_eq!(FETCH, "Download Roblox");
}

/// Nothing on this screen sends the user to another program: Cordial gets
/// the build itself.
#[test]
fn the_screen_does_not_send_anybody_to_another_program() {
    for text in [ADVICE, CHECKED, FETCH] {
        assert!(!text.contains("Sober"), "{text}");
        assert!(!text.contains("flatpak"), "{text}");
    }
}

/// The Sober line says what is being offered, what it costs and what it
/// does not do -- and is the only text on this screen that names Sober.
#[test]
fn the_sober_offer_names_the_build_the_size_and_what_it_leaves_alone() {
    let found = cordial_update::provider::import::Found {
        dir: "/s".into(),
        archives: cordial_update::provider::Archives { base: "/s/base.apk".into(), split: "/s/split.apk".into() },
        version: "2.738.0.1397".into(),
        bytes: 150_608_780,
    };
    let line = sober_line(&found);
    assert!(line.contains("Sober's Roblox 2.738.0.1397"), "{line}");
    assert!(line.contains("150.6 MB"), "{line}");
    assert!(line.contains("does not change Sober's files"), "{line}");
    assert!(line.contains("does not follow its updates"), "{line}");
}

/// The Download button, wherever it is under `widget`.
fn find_button(widget: &gtk::Widget) -> Option<gtk::Button> {
    if let Some(button) = widget.downcast_ref::<gtk::Button>()
        && button.label().as_deref() == Some(FETCH)
    {
        return Some(button.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(found) = find_button(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

/// Closing the window stops the download, and one that finishes anyway does
/// not start the game. The job here never honours the cancel, which is what
/// a download that ends in the same moment looks like.
#[test]
#[ignore = "requires a GTK display"]
fn closing_the_window_stops_the_download_and_starts_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    static STOPPED: AtomicBool = AtomicBool::new(false);
    fn job() -> DownloadJob {
        Box::new(|_, cancel| {
            std::thread::sleep(Duration::from_millis(500));
            STOPPED.store(cancel.stopped(), Ordering::SeqCst);
            Ok("2.749.0.1427".into())
        })
    }
    let pump = |ms| {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            gtk::glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    adw::init().unwrap();
    for close in [false, true] {
        let started = std::rc::Rc::new(std::cell::Cell::new(false));
        let parent = gtk::Window::new();
        present_for(&parent, false, job, {
            let started = started.clone();
            move || {
                started.set(true);
                true
            }
        });
        let button = gtk::Window::list_toplevels().iter().find_map(find_button).unwrap();
        let window = button.root().and_downcast::<gtk::Window>().unwrap();
        button.emit_clicked();
        pump(100);
        if close {
            window.close();
        }
        pump(1500);
        assert_eq!(STOPPED.load(Ordering::SeqCst), close, "closed: {close}");
        assert_eq!(started.get(), !close, "closed: {close}");
        assert!(!window.is_visible());
    }
}

/// A copy that works and a game that then does not start leave the window
/// open, so both buttons have to work again.
#[test]
#[ignore = "requires a GTK display"]
fn a_copy_whose_launch_fails_gives_both_buttons_back() {
    adw::init().unwrap();
    let window = adw::Window::new();
    let (copy, fetch) = (gtk::Button::new(), gtk::Button::with_label(FETCH));
    let tried = std::rc::Rc::new(std::cell::Cell::new(false));
    let retry = {
        let tried = tried.clone();
        std::rc::Rc::new(move || {
            tried.set(true);
            false
        })
    };
    let screen = Screen { window: window.clone(), meter: Meter::new(), running: Default::default(), retry };
    wire_copy(&copy, gtk::Label::new(None), fetch.clone(), || Box::new(|_, _| Ok("2.749.0.1427".into())), screen);
    window.present();
    copy.emit_clicked();
    assert!(!copy.is_sensitive() && !fetch.is_sensitive(), "nothing else starts during the copy");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !tried.get() && std::time::Instant::now() < until {
        gtk::glib::MainContext::default().iteration(false);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(tried.get() && window.is_visible());
    assert!(copy.is_sensitive() && fetch.is_sensitive());
    assert_eq!(copy.label().as_deref(), Some("Copy Sober's build"));
    window.close();
}

/// Cancel stops the download and starts no other, even after an earlier
/// attempt failed by itself. The provider is a local listener named as the
/// proxy, so nothing leaves this machine. Run it alone: it sets
/// process-wide variables.
#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn cancel_on_the_first_run_screen_starts_no_second_download() {
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()));
        std::env::remove_var("NO_PROXY");
    }

    adw::init().unwrap();
    present(&gtk::Window::new(), || false);
    let button = gtk::Window::list_toplevels().iter().find_map(find_button).unwrap();

    // Pumps the main loop, keeping every connection open until told not to.
    let mut held: Vec<TcpStream> = Vec::new();
    let mut attempts = 0;
    let mut pump = |held: &mut Vec<TcpStream>, ms| {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            gtk::glib::MainContext::default().iteration(false);
            if let Ok((stream, _)) = proxy.accept() {
                held.push(stream);
                attempts += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        attempts
    };
    let mut seen = Vec::new();
    let mut note = |step: &str, attempts: i32| {
        let label = button.label().unwrap_or_default();
        let line = format!("{step}: {label:?} sensitive={} attempts={attempts}", button.is_sensitive());
        eprintln!("{line}");
        seen.push(line);
    };

    button.emit_clicked();
    note("download", pump(&mut held, 1000));
    button.emit_clicked();
    note("cancel", pump(&mut held, 1000));
    held.clear();
    note("unwound", pump(&mut held, 1000));
    button.emit_clicked();
    note("again", pump(&mut held, 1000));
    held.clear();
    note("failed by itself", pump(&mut held, 1000));
    button.emit_clicked();
    note("retry", pump(&mut held, 1000));
    button.emit_clicked();
    note("cancel", pump(&mut held, 1000));

    assert_eq!(
        seen,
        [
            r#"download: "Cancel" sensitive=true attempts=1"#,
            r#"cancel: "Stopping..." sensitive=false attempts=1"#,
            r#"unwound: "Download Roblox" sensitive=true attempts=1"#,
            r#"again: "Cancel" sensitive=true attempts=2"#,
            r#"failed by itself: "Download Roblox" sensitive=true attempts=2"#,
            r#"retry: "Cancel" sensitive=true attempts=3"#,
            r#"cancel: "Stopping..." sensitive=false attempts=3"#,
        ]
    );
}

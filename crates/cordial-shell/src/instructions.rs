//! What to do when there is no Roblox build to launch.
//!
//! Not an error dialog, because a fresh install with no build is the ordinary
//! first-run state and has a one-press way out: a status page with a Download
//! button. Cordial owns getting the build, so this does not send anybody to
//! install another program first.
//!
//! Where Sober's package directory holds a build Cordial's store does not, a
//! second control copies it in instead. Download stays the default because
//! Cordial keeps its own builds ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)).
//!
//! **It must not download on its own.** This is a few hundred megabytes and
//! somebody may be paying for it by the megabyte (`metered.rs`).

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::download_progress::Meter;
use crate::runtime_versions::{rosemary_download_job, DownloadJob};
use crate::updater;

/// What the screen says above the button.
///
/// Two sentences: what is missing, and that pressing the button fixes it.
const ADVICE: &str = "Cordial downloads Roblox for you and keeps its own copy.";

/// Said once, small, under the button. Where the build comes from is on the
/// Updates page in Settings for anybody who wants it; this is the sentence that
/// stops "download" reading as "trust whatever arrives".
const CHECKED: &str = "It checks Roblox's signing certificate before using it.";

/// The second action, offered only when Sober's package directory holds a build
/// the store does not. A copy, not a link: the bytes become Cordial's, Sober's
/// files are not touched, and its later updates are not followed.
/// ADR-054.
fn sober_line(found: &cordial_update::provider::import::Found) -> String {
    format!(
        "Sober's Roblox {} is on this computer. Copy it into Cordial instead of downloading \
         ({}; Cordial does not change Sober's files and does not follow its updates).",
        found.version,
        cordial_shell::profile::human_bytes(found.bytes)
    )
}

/// The one button.
const FETCH: &str = "Download Roblox";

/// Show the instructions, transient for `parent`.
///
/// `retry` is called when the user presses the button, and returns whether a
/// build was found and started. `true` closes this window; `false` leaves it up
/// with the advice still on screen, because the user has not finished following
/// it and taking the instructions away mid-task helps nobody.
pub fn present(parent: &impl IsA<gtk::Window>, retry: impl Fn() -> bool + 'static) {
    present_for(parent, false, download_job, retry)
}

/// The same screen for Cordial (rosemary): the macOS build instead of the
/// Android one, through the same widgets. Only the data underneath differs.
pub fn present_rosemary(parent: &impl IsA<gtk::Window>, retry: impl Fn() -> bool + 'static) {
    present_for(parent, true, rosemary_download_job, retry)
}

/// The mirror, newest first. A build already on this disk (Sober's) is no
/// longer taken silently: it is the second control on the screen, and a press
/// of Download always downloads (ADR-054).
pub(crate) fn download_job() -> DownloadJob {
    Box::new(|report, cancel| {
        cordial_update::provider::update_store(
            &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions),
            cancel,
            &mut |p| report(p),
        )
        .map_err(|e| e.to_string())
    })
}

/// What both buttons act on.
#[derive(Clone)]
struct Screen {
    window: adw::Window,
    meter: std::rc::Rc<Meter>,
    /// The token of the download or copy that is running, if one is.
    running: std::rc::Rc<std::cell::RefCell<Option<std::sync::Arc<cordial_update::provider::Cancel>>>>,
    /// Starts the game, unless the window has been closed.
    retry: std::rc::Rc<dyn Fn() -> bool>,
}

/// The Sober line and the button under it.
fn sober_widgets(body: &gtk::Box, found: &cordial_update::provider::import::Found) -> (gtk::Label, gtk::Button) {
    let line = gtk::Label::builder()
        .label(sober_line(found))
        .wrap(true)
        .max_width_chars(60)
        .justify(gtk::Justification::Center)
        .build();
    line.add_css_class("dim-label");
    line.add_css_class("caption");
    line.set_margin_top(12);
    body.append(&line);
    let button = gtk::Button::with_label("Copy Sober's build");
    button.add_css_class("pill");
    button.set_halign(gtk::Align::Center);
    body.append(&button);
    (line, button)
}

/// Download, or cancel the download: one button, and `running` says which.
fn wire_fetch(
    fetch: &gtk::Button,
    checked: gtk::Label,
    copy_button: gtk::glib::WeakRef<gtk::Button>,
    job: fn() -> DownloadJob,
    screen: Screen,
) {
    let Screen { window, meter, running, retry } = screen;
    fetch.connect_clicked(move |b| {
        if let Some(cancel) = running.borrow().as_ref() {
            cancel.stop();
            b.set_sensitive(false);
            b.set_label("Stopping...");
            return;
        }
        // The button stays and becomes Cancel, rather than vanishing. See
        // `updater.rs` for the same treatment and the reason: a few hundred
        // megabytes with no way to stop it is the deviation, not the swap.
        checked.set_visible(false);
        meter.start();
        let cancel = std::sync::Arc::new(cordial_update::provider::Cancel::new());
        *running.borrow_mut() = Some(cancel.clone());
        b.set_label("Cancel");
        b.remove_css_class("suggested-action");
        if let Some(copy) = copy_button.upgrade() {
            copy.set_sensitive(false);
        }

        let b = b.clone();
        let checked = checked.clone();
        let meter = meter.clone();
        let failed_meter = meter.clone();
        let to_close = window.clone();
        let retry = retry.clone();
        let running = running.clone();
        let copy_button = copy_button.clone();
        let job = job();
        updater::on_worker_reporting(
            move |report: &dyn Fn(cordial_update::provider::Progress)| job(report, &cancel),
            move |step| meter.step(&step),
            move |outcome| {
                running.borrow_mut().take();
                // Whatever happened, the button stops being Cancel.
                b.set_sensitive(true);
                b.set_label(FETCH);
                b.add_css_class("suggested-action");
                if let Some(copy) = copy_button.upgrade() {
                    copy.set_sensitive(true);
                }
                match outcome {
                    Ok(version) => {
                        failed_meter.finish(&version);
                        // **Both go at once.** The build is installed and the
                        // launcher can now find it, so leaving this window up for
                        // the user to dismiss is asking them to acknowledge a
                        // finished job. `retry` starts the client; if it somehow
                        // cannot, the window stays and the bar keeps saying what
                        // happened rather than vanishing into nothing.
                        if retry() {
                            to_close.close();
                        }
                    }
                    Err(why) => {
                        // A cancel is not a failure; see `updater.rs`.
                        if why == cordial_update::Unreachable::Cancelled.to_string() {
                            failed_meter.stopped();
                        } else {
                            failed_meter.failed(&why);
                        }
                        checked.set_visible(true);
                    }
                }
            },
        );
    });
}

/// Copy Sober's build into the store, behind the same bar as a download.
fn wire_copy(
    button: &gtk::Button,
    line: gtk::Label,
    found: cordial_update::provider::import::Found,
    fetch: gtk::Button,
    screen: Screen,
) {
    let Screen { window: to_close, meter, running: running_for_copy, retry } = screen;
    button.connect_clicked(move |b| {
        // Nothing else may start while the copy runs: both write the
        // store's one install directory, and the second would be refused
        // by its lock with a sentence about "another Cordial".
        b.set_sensitive(false);
        fetch.set_sensitive(false);
        line.set_visible(false);
        b.set_label("Copying...");
        meter.start();
        let cancel = std::sync::Arc::new(cordial_update::provider::Cancel::new());
        *running_for_copy.borrow_mut() = Some(cancel.clone());
        let running = running_for_copy.clone();
        let (b, fetch, line) = (b.clone(), fetch.clone(), line.clone());
        let (meter_step, meter_done) = (meter.clone(), meter.clone());
        let (to_close, retry, found) = (to_close.clone(), retry.clone(), found.clone());
        updater::on_worker_reporting(
            move |report: &dyn Fn(cordial_update::provider::Progress)| {
                cordial_update::provider::import_and_tidy(
                    &found,
                    cordial_update::store::Source::Sober,
                    &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions),
                    &cancel,
                    &mut |p| report(p),
                )
                .map_err(|e| e.to_string())
            },
            move |step| meter_step.step(&step),
            move |outcome| {
                running.borrow_mut().take();
                match outcome {
                    Ok(version) => {
                        meter_done.finish(&version);
                        if retry() {
                            to_close.close();
                        }
                    }
                    Err(why) => {
                        meter_done.failed(&why);
                        b.set_sensitive(true);
                        b.set_label("Copy Sober's build");
                        fetch.set_sensitive(true);
                        line.set_visible(true);
                    }
                }
            },
        );
    });
}

/// `job` makes what a press of Download runs. An argument so that a test can
/// finish a download without a network.
fn present_for(
    parent: &impl IsA<gtk::Window>,
    rosemary: bool,
    job: fn() -> DownloadJob,
    retry: impl Fn() -> bool + 'static,
) {
    let status = adw::StatusPage::builder()
        .icon_name("system-software-install-symbolic")
        .title(if rosemary { "No macOS Roblox build found" } else { "No Roblox build found" })
        .description(if rosemary {
            "Cordial (rosemary) runs Roblox's macOS build. Cordial downloads it and keeps its own copy."
        } else {
            ADVICE
        })
        .build();

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_halign(gtk::Align::Center);

    let fetch = gtk::Button::with_label(FETCH);
    fetch.add_css_class("suggested-action");
    fetch.add_css_class("pill");
    fetch.set_halign(gtk::Align::Center);
    body.append(&fetch);

    let checked = gtk::Label::builder().label(CHECKED).wrap(true).justify(gtk::Justification::Center).build();
    checked.add_css_class("dim-label");
    checked.add_css_class("caption");
    body.append(&checked);

    // Only when there is something to copy that the store does not already
    // hold. Looked for here, on the main thread, because it opens two archives
    // and reads one version string -- the same order of cost as the version
    // scan `diagnostics` already does when the launcher draws.
    let sober =
        if rosemary { None } else { cordial_update::provider::import::sober_offer(&cordial_update::store::list()) };
    let copy = sober.as_ref().map(|found| sober_widgets(&body, found));

    // The bar replaces the button in place rather than opening in front of it.
    // See `download_progress`: a second window for one action leaves two things
    // to dismiss and says nothing this space could not.
    let meter = Meter::new();
    meter.widget().set_width_request(320);
    body.append(meter.widget());

    status.set_child(Some(&body));

    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&status));

    let window = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Set up Roblox")
        .default_width(560)
        .default_height(if copy.is_some() { 660 } else { 520 })
        .content(&toolbar)
        .build();

    // **Closing this window is a no.** A download that outlived it used to
    // start the game by itself minutes later, over whatever the user had gone
    // on to do. Asked here rather than of the download, which can finish
    // between the close and the cancel being seen.
    let retry = {
        let window = window.clone();
        std::rc::Rc::new(move || window.is_visible() && retry())
    };
    // What a press, or closing the window, stops while a download or a copy
    // runs, and empty otherwise. One click handler reads it, because a second
    // handler for Cancel ran *after* this one: the press started another
    // download and then stopped the first.
    let running = std::rc::Rc::new(std::cell::RefCell::new(None::<std::sync::Arc<cordial_update::provider::Cancel>>));
    let screen = Screen { window: window.clone(), meter, running: running.clone(), retry };
    // Off while a download runs: a press then took the download's place in
    // `running`, and Cancel and closing the window no longer reached it.
    // Weak, because the copy's handler holds the download button.
    let copy_button = copy.as_ref().map(|(_, button)| button.downgrade()).unwrap_or_default();
    window.connect_close_request({
        let running = running.clone();
        move |_| {
            if let Some(cancel) = running.borrow().as_ref() {
                cancel.stop();
            }
            gtk::glib::Propagation::Proceed
        }
    });
    wire_fetch(&fetch, checked, copy_button, job, screen.clone());
    if let (Some((line, button)), Some(found)) = (copy, sober) {
        wire_copy(&button, line, found, fetch, screen);
    }

    crate::window::close_on_escape(&window);
    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **This test used to pin two `flatpak` commands and a note about any APK
    /// working.** It was the right test while this screen was instructions:
    /// the text was the only place a user was told how to get a build, and a
    /// reword that dropped half of it had to fail here rather than in front of
    /// somebody with nothing to launch.
    ///
    /// The screen is a button now, so what has to be pinned is different: the
    /// promise the button makes, and the sentence that keeps "download" from
    /// reading as "trust whatever arrives".
    #[test]
    fn the_screen_promises_a_download_and_says_what_is_checked() {
        assert!(ADVICE.contains("downloads Roblox for you"));
        assert!(ADVICE.contains("its own copy"));
        assert!(CHECKED.contains("signing certificate"));
        assert_eq!(FETCH, "Download Roblox");
    }

    /// Nothing on this screen sends the user to another program.
    ///
    /// Cordial owns getting the build, so an instruction to go and install
    /// something else first is work it is about to do anyway. Sober is still
    /// credited at length in the README; a first-run screen and an
    /// acknowledgement are different things, and this is the one that is a way
    /// out of a dead end.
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
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            if button.label().as_deref() == Some(FETCH) {
                return Some(button.clone());
            }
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

    /// Cancel stops the download and starts no other one, including after an
    /// earlier attempt failed by itself. The provider is a listener named as
    /// the proxy, so each download attempt is one connection and none leaves
    /// this machine. Run it alone: it sets process-wide variables.
    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn cancel_on_the_first_run_screen_starts_no_second_download() {
        use std::net::{TcpListener, TcpStream};
        use std::time::{Duration, Instant};

        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        std::env::set_var("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()));
        std::env::remove_var("NO_PROXY");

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
}

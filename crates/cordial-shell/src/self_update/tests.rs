use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

#[test]
fn a_restart_keeps_what_the_user_set_and_drops_what_apprun_did() {
    for name in ["WAYLAND_DISPLAY", "LANG", "LC_ALL", "XDG_CONFIG_HOME", "CORDIAL_LOG", "APPIMAGE_EXTRACT_AND_RUN"] {
        assert!(carried(name), "{name}");
    }
    for name in
        ["LD_LIBRARY_PATH", "APPDIR", "APPIMAGE", "XDG_DATA_DIRS", "CORDIAL_APPIMAGE_WRAPPED", "CORDIAL_NO_WEB_HELPERS"]
    {
        assert!(!carried(name), "{name}");
    }
}

#[test]
fn the_new_one_starts_only_when_the_old_one_has_gone() {
    let began = Instant::now();
    let mut old = Command::new("sleep").arg("1").spawn().unwrap();
    let mut new = Command::new("/bin/sh").args(["-c", WHEN_GONE, "sh", &old.id().to_string(), "true"]).spawn().unwrap();
    old.wait().unwrap();
    assert!(new.wait().unwrap().success());
    assert!(began.elapsed() >= Duration::from_secs(1));
}

/// Whether the button, or the label, called `text` is on show.
fn shows(at: &gtk::Widget, text: &str) -> bool {
    let here = at.downcast_ref::<gtk::Label>().is_some_and(|label| label.label().contains(text));
    let mut child = at.first_child();
    at.is_visible() && here
        || std::iter::from_fn(|| {
            let now = child.take()?;
            child = now.next_sibling();
            Some(now)
        })
        .any(|child| at.is_visible() && shows(&child, text))
}

#[test]
#[ignore = "requires a GTK display"]
fn the_button_says_how_the_update_went() {
    gtk::init().unwrap();
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let began = Instant::now();
        while !done() {
            assert!(began.elapsed() < Duration::from_secs(10), "{what}");
            glib::MainContext::default().iteration(false);
        }
    };
    let results = Arc::new(Mutex::new(vec![
        Ok(()),
        Err(Failure::Refused("unsigned".into())),
        Err(Failure::NoSpace),
        // Runs until it is stopped.
        Err(Failure::Cancelled),
    ]));
    let (opened, restarted) = (Rc::new(Cell::new(0)), Rc::new(RefCell::new(0)));
    let skip = gtk::Button::new();
    let actions = Actions {
        work: Arc::new(move |cancel, progress| {
            let result = results.lock().unwrap().pop().unwrap();
            progress(45_000_000, Some(90_000_000));
            while matches!(result, Err(Failure::Cancelled)) && !cancel.stopped() {
                std::thread::sleep(Duration::from_millis(10));
            }
            result
        }),
        open_page: Box::new({
            let opened = opened.clone();
            move |_| opened.set(opened.get() + 1)
        }),
        restart: Box::new({
            let restarted = restarted.clone();
            move || {
                *restarted.borrow_mut() += 1;
                false
            }
        }),
        playing: || false,
    };
    let root = offer(actions, &skip);
    let window = gtk::Window::builder().child(&root).build();
    window.present();
    let press = |text: &str| {
        let mut child = root.first_child();
        while let Some(now) = child {
            if let Some(button) = now.downcast_ref::<gtk::Button>().filter(|b| b.label().as_deref() == Some(text)) {
                assert!(button.is_visible(), "{text}");
                button.emit_clicked();
            }
            child = now.next_sibling();
        }
    };
    let root = root.upcast_ref::<gtk::Widget>();

    press("Update");
    until("progress", &|| shows(root, "50%"));
    assert!(!skip.is_visible());
    press("Cancel");
    until("stopping", &|| shows(root, "Update"));
    assert!(skip.is_visible() && !shows(root, "Nothing was changed") && opened.get() == 0);

    press("Update");
    until("no space", &|| shows(root, "not enough free space"));
    assert_eq!(opened.get(), 1);
    press("Update");
    until("a refusal", &|| shows(root, "could not be verified"));
    assert_eq!(opened.get(), 2);

    press("Update");
    until("success", &|| shows(root, "Restart Cordial"));
    assert!(!shows(root, "Cancel") && !skip.is_visible());
    press("Restart Cordial");
    until("no way to restart", &|| shows(root, "the next time you open Cordial"));
    assert_eq!((opened.get(), *restarted.borrow()), (2, 1));
}

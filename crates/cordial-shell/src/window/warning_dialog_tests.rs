use super::*;
use crate::{multi_instance_warning, root_warning};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    /// Closed before the dialog's first frames are drawn. An `AdwAlertDialog`
    /// closes itself and a handler closing it again then aborts: libadwaita
    /// ignores a second close only of a dialog that has been open.
    CloseUndrawn,
    Close,
    Escape,
    Cancel,
    Accept,
}

fn widgets(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = vec![root.clone()];
    let mut next = 0;
    while next < found.len() {
        let mut child = found[next].first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            found.push(widget);
        }
        next += 1;
    }
    found
}

fn button(dialog: &adw::Dialog, label: &str) -> gtk::Button {
    widgets(dialog.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no {label:?} button"))
}

/// Runs what the dialog bound to Escape, since no key can be sent here.
fn press_escape(dialog: &impl IsA<gtk::Widget>) {
    for widget in widgets(dialog.upcast_ref()) {
        let controllers = widget.observe_controllers();
        for controller in (0..controllers.n_items()).filter_map(|i| controllers.item(i)) {
            let Ok(shortcuts) = controller.downcast::<gtk::ShortcutController>() else { continue };
            for shortcut in (0..shortcuts.n_items()).filter_map(|i| shortcuts.item(i)) {
                let shortcut = shortcut.downcast::<gtk::Shortcut>().unwrap();
                if shortcut.trigger().is_some_and(|t| t.to_str() == "Escape") {
                    let action = shortcut.action().unwrap();
                    assert!(action.activate(gtk::ShortcutActionFlags::empty(), &widget, None));
                    return;
                }
            }
        }
    }
    panic!("nothing in the dialog is bound to Escape");
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        glib::MainContext::default().iteration(false);
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn check(ending: Ending, accept: &str, confirm: impl Fn(&gtk::Window, Box<dyn Fn()>)) {
    println!("{accept}: {ending:?}");
    // Given a warning over the launcher, shown the way `activate_roblox` does.
    let window = adw::Window::builder().default_width(900).default_height(700).build();
    let launches = Rc::new(Cell::new(0));
    window.present();
    confirm(window.upcast_ref(), {
        let launches = launches.clone();
        Box::new(move || launches.set(launches.get() + 1))
    });
    let dialog = window.visible_dialog().expect("the warning is up");
    if ending != Ending::CloseUndrawn {
        wait_until("the dialog to open", || button(&dialog, accept).is_mapped());
    }

    // When it is answered.
    match ending {
        Ending::CloseUndrawn | Ending::Close => window.close(),
        Ending::Escape => press_escape(&dialog),
        Ending::Cancel => button(&dialog, "Cancel").emit_clicked(),
        Ending::Accept => button(&dialog, accept).emit_clicked(),
    }

    // Then it goes away by itself, and only accepting launches.
    wait_until("the dialog to close", || dialog.parent().is_none());
    assert!(window.visible_dialog().is_none());
    assert_eq!(launches.get(), i32::from(ending == Ending::Accept), "{ending:?}");
    window.destroy();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn launch_warnings_close_once_however_they_are_answered() {
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    // Accepting the multi-instance warning saves this file.
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_SHELL_CONFIG", root.path().join("shell.json")) };
    for ending in [Ending::CloseUndrawn, Ending::Close, Ending::Escape, Ending::Cancel, Ending::Accept] {
        check(ending, "Launch Anyway", root_warning::confirm);
        check(ending, "Accept", |window, go| {
            let config = Rc::new(RefCell::new(ShellConfig::default()));
            multi_instance_warning::confirm(window, &config, go)
        });
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_SHELL_CONFIG") };
}

/// They are windows and not dialogs, so nothing closes them on Escape for free.
#[test]
#[ignore = "requires a GTK display; run alone"]
fn escape_closes_the_setup_crash_and_update_windows() {
    // The update window asks for the release notes as it opens.
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9") };
    adw::init().unwrap();
    let parent = gtk::Window::new();
    let config = || Rc::new(RefCell::new(crate::shell_config::ShellConfig::default()));
    let status: std::process::ExitStatus = std::os::unix::process::ExitStatusExt::from_raw(11);
    for title in ["Set up Roblox", "Roblox stopped", "Roblox build"] {
        match title {
            "Set up Roblox" => crate::instructions::present(&parent, || false),
            "Roblox stopped" => crate::crash::present(&parent, &status, "cordial-run", "", None, None, || {}),
            _ => crate::updater::present(&parent, config(), Rc::default(), gtk::Button::new(), Rc::default()),
        }
        let open = || {
            let mut all = gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Window>().ok());
            all.find(|w| w.is_visible() && w.title().as_deref() == Some(title))
        };
        press_escape(&open().unwrap_or_else(|| panic!("{title:?} did not open")));
        wait_until(title, || open().is_none());
    }
}

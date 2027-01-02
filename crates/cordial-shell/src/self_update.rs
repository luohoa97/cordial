//! What the new-release notice offers in an AppImage: replacing it, and starting the new one.
//! The checks are `cordial_update::self_update`'s. Nothing here runs before a click.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cordial_shell::i18n::tr;
use cordial_update::provider::{Cancel, Progress as Step};
use cordial_update::self_update::Failure;
use libadwaita::gio;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::download_progress::Meter;

/// Blocking: downloads, checks and replaces, saying how far it is.
pub type Work = Arc<dyn Fn(&Cancel, &mut dyn FnMut(u64, Option<u64>)) -> Result<(), Failure> + Send + Sync>;

/// What an offer does besides showing itself.
pub struct Actions {
    pub work: Work,
    /// The page to download from by hand, when `work` cannot finish.
    pub open_page: Box<dyn Fn(&gtk::Widget)>,
    /// Start the new file once this process has gone. False when that cannot be done here.
    pub restart: Box<dyn Fn() -> bool>,
    /// Whether a game is running, which a restart must not end.
    pub playing: fn() -> bool,
}

/// The Update button, and in its place the download and how it ended. `skip` is there only
/// while the button is.
pub fn offer(actions: Actions, skip: &gtk::Button) -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let note = gtk::Label::builder().wrap(true).max_width_chars(36).xalign(0.0).visible(false).build();
    let meter = Meter::new();
    meter.widget().set_width_request(260);
    let named = |name: &str, label: String| gtk::Button::builder().name(name).label(label).visible(false).build();
    let update = named("self_update", tr("Update"));
    update.set_visible(true);
    update.add_css_class("suggested-action");
    update.bind_property("visible", skip, "visible").build();
    let cancel = named("self_update_cancel", tr("Cancel"));
    let restart = named("self_update_restart", tr("Restart Cordial"));
    restart.add_css_class("suggested-action");
    root.append(&note);
    root.append(meter.widget());
    for button in [&update, &cancel, &restart] {
        root.append(button);
    }

    let stop: Arc<Mutex<Arc<Cancel>>> = Arc::default();
    cancel.connect_clicked({
        let stop = stop.clone();
        move |_| stop.lock().unwrap_or_else(|held| held.into_inner()).stop()
    });

    let Actions { work, open_page, restart: start_new, playing } = actions;
    let say = {
        let note = note.clone();
        move |text: &str| {
            note.set_label(text);
            note.set_visible(true);
        }
    };
    restart.connect_clicked({
        let say = say.clone();
        move |button| {
            if playing() || !start_new() {
                say(&tr("Updated. The new version starts the next time you open Cordial."));
                button.set_visible(false);
            } else if let Some(app) = gio::Application::default() {
                app.quit();
            }
        }
    });

    let open_page = std::rc::Rc::new(open_page);
    update.connect_clicked(move |update| {
        let asked = Arc::new(Cancel::new());
        *stop.lock().unwrap_or_else(|held| held.into_inner()) = asked.clone();
        update.set_visible(false);
        note.set_visible(false);
        cancel.set_visible(true);
        meter.start();

        let so_far: Arc<Mutex<Option<Step>>> = Arc::default();
        let shown = glib::timeout_add_local(Duration::from_millis(200), {
            let (meter, so_far) = (meter.clone(), so_far.clone());
            move || {
                if let Some(step) = so_far.lock().ok().and_then(|mut so_far| so_far.take()) {
                    meter.step(&step);
                }
                glib::ControlFlow::Continue
            }
        });
        let work = work.clone();
        let result = gio::spawn_blocking(move || {
            work(&asked, &mut |done, total| {
                if let Ok(mut so_far) = so_far.lock() {
                    *so_far = Some(Step::Fetching { file: String::new(), done, total });
                }
            })
        });
        let (update, cancel, restart, meter) = (update.clone(), cancel.clone(), restart.clone(), meter.clone());
        let (say, open_page) = (say.clone(), open_page.clone());
        glib::spawn_future_local(async move {
            let result = result.await.unwrap_or_else(|_| Err(Failure::Refused("the update stopped by itself".into())));
            shown.remove();
            meter.stopped();
            meter.widget().set_visible(false);
            cancel.set_visible(false);
            // Closed by a click elsewhere meanwhile, perhaps, and this is the answer to theirs.
            if let Some(popover) = update.ancestor(gtk::Popover::static_type()).and_downcast::<gtk::Popover>() {
                popover.popup();
            }
            match result {
                Ok(()) if playing() => say(&tr("Updated. The new version starts the next time you open Cordial.")),
                Ok(()) => {
                    say(&tr("Updated. Restart Cordial to use the new version."));
                    restart.set_visible(true);
                }
                Err(why) => {
                    update.set_visible(true);
                    if matches!(why, Failure::Cancelled) {
                        return;
                    }
                    tracing::warn!(target: "update", "the AppImage was not updated: {why}");
                    say(&explained(&why));
                    open_page(update.upcast_ref());
                }
            }
        });
    });
    root
}

fn explained(why: &Failure) -> String {
    let why = match why {
        Failure::Refused(_) => tr(
            "The new version could not be verified as Cordial's own, so it was not installed. Be careful with a copy from the release page too.",
        ),
        Failure::NotWritable(_) => tr("Cordial cannot replace the AppImage where it is."),
        Failure::NoSpace => tr("There is not enough free space beside the AppImage."),
        Failure::Moved => tr("The AppImage was moved or replaced after Cordial started."),
        Failure::NotYet => tr("This version has no AppImage for your computer yet. Try again later."),
        Failure::Busy => tr("Another Cordial is already updating this AppImage."),
        Failure::Net(_) | Failure::Cancelled => tr("The download did not finish."),
    };
    format!("{why}\n{}", tr("Nothing was changed."))
}

/// Waits for process `$1` to go, for up to half a minute, then becomes `$2`.
const WHEN_GONE: &str =
    r#"n=0; while kill -0 "$1" 2>/dev/null && [ $n -lt 300 ]; do n=$((n+1)); sleep 0.1; done; exec "$2""#;

/// Have the user's systemd start `appimage` once this process has gone. Not a child of this one:
/// `AppRun` runs Cordial inside bubblewrap, whose children cannot gain privileges, and an AppImage
/// needs the setuid `fusermount` to mount itself.
pub fn start_after_exit(appimage: &Path) -> bool {
    let mut command = Command::new("systemd-run");
    // A service otherwise ends everything it started when its first process does.
    command.args(["--user", "--collect", "--quiet", "--property=KillMode=process"]);
    for name in std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()).filter(|name| carried(name)) {
        command.arg(format!("--setenv={name}"));
    }
    command.args(["--", "/bin/sh", "-c", WHEN_GONE, "sh", &std::process::id().to_string()]).arg(appimage);
    // The bundled libraries are not the host's systemd's.
    command.env_remove("LD_LIBRARY_PATH");
    match command.status() {
        Ok(status) if status.success() => true,
        other => {
            tracing::warn!(target: "update", "could not have the new version started: {other:?}");
            false
        }
    }
}

/// Whether the new Cordial should have variable `name` from this one: what the user or the session
/// set, and nothing `AppRun` did.
fn carried(name: &str) -> bool {
    const THEIRS: [&str; 7] = [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "DBUS_SESSION_BUS_ADDRESS",
        "LANG",
        "LANGUAGE",
        "APPIMAGE_EXTRACT_AND_RUN",
    ];
    const APPRUN: [&str; 3] = ["XDG_DATA_DIRS", "CORDIAL_APPIMAGE_WRAPPED", "CORDIAL_NO_WEB_HELPERS"];
    !APPRUN.contains(&name)
        && (THEIRS.contains(&name) || ["XDG_", "LC_", "CORDIAL_"].iter().any(|prefix| name.starts_with(prefix)))
}

#[cfg(test)]
mod tests;

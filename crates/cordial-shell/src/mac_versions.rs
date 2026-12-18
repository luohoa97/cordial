//! The macOS section of the Version page: the Player builds Cordial (rosemary)
//! can run (ADR-066).
//!
//! Only the current build can be downloaded, because Roblox hides older ones
//! from `DeployHistory.txt`; so rolling back means keeping what was fetched. The
//! download goes through `cordial_update::mac::install::install_player`, which
//! checks Apple's signature chain before anything is kept, and is driven off the
//! main thread with the same progress bar the Android downloads use.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use cordial_update::mac::{self, install};
use cordial_update::provider::{Cancel, Progress};

use crate::download_progress::Meter;

/// The group, or `None` when Cordial (rosemary) cannot be launched here, so the
/// page never offers builds nothing could run.
pub fn build_group() -> Option<adw::PreferencesGroup> {
    if !crate::launch::rosemary_launchable() {
        return None;
    }
    let group = adw::PreferencesGroup::builder()
        .title("macOS (Cordial rosemary)")
        .description(
            "Builds of Roblox's macOS client for Cordial (rosemary). Roblox only serves the current one, \
             so keep a build you want to go back to. Each is signature-checked before it is kept.",
        )
        .build();
    let meter = Meter::new();
    meter.widget().set_margin_top(12);
    meter.widget().set_margin_bottom(12);
    group.add(meter.widget());
    let rows = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    rows.add_css_class("boxed-list");
    group.add(&rows);

    let state = Rc::new(State { rows, meter, busy: RefCell::new(None) });
    refill(&state);
    Some(group)
}

struct State {
    rows: gtk::ListBox,
    meter: Rc<Meter>,
    busy: RefCell<Option<Arc<Cancel>>>,
}

fn refill(state: &Rc<State>) {
    while let Some(child) = state.rows.first_child() {
        state.rows.remove(&child);
    }
    let root = cordial_update::store::macos_root();
    let kept = install::kept(&root);
    for upload in kept.iter().rev() {
        let row = adw::ActionRow::builder().title(upload.as_str()).build();
        if kept.last() == Some(upload) {
            row.set_subtitle("Used when you press Play");
        }
        state.rows.append(&row);
    }

    let download = adw::ActionRow::builder()
        .title("Download the current macOS build")
        .subtitle(if kept.is_empty() {
            "Nothing is kept yet; Play with Cordial (rosemary) needs one."
        } else {
            "Keeps another build beside these."
        })
        .build();
    let busy = state.busy.borrow().is_some();
    let button = gtk::Button::builder()
        .label(if busy { "Stop" } else { "Download" })
        .valign(gtk::Align::Center)
        .build();
    let weak = Rc::downgrade(state);
    button.connect_clicked(move |_| {
        let Some(state) = weak.upgrade() else { return };
        if let Some(cancel) = state.busy.borrow().as_ref() {
            cancel.stop();
            return;
        }
        start(&state);
    });
    download.add_suffix(&button);
    state.rows.append(&download);
}

fn start(state: &Rc<State>) {
    let cancel = Arc::new(Cancel::new());
    *state.busy.borrow_mut() = Some(cancel.clone());
    state.meter.start();
    refill(state);

    let (meter, finished, weak) = (state.meter.clone(), state.meter.clone(), Rc::downgrade(state));
    crate::updater::on_worker_reporting(
        move |report: &dyn Fn(Progress)| -> Result<String, String> {
            report(Progress::Asking { provider: "roblox" });
            let version = mac::latest_player().map_err(|e| e.to_string())?;
            let root = cordial_update::store::macos_root();
            install::install_player(&root, &version, &cancel, &mut |done, total| {
                report(Progress::Fetching { file: "RobloxPlayer.zip".into(), done, total })
            })
            .map(|installed| installed.upload)
            .map_err(|e| e.to_string())
        },
        move |step| meter.step(&step),
        move |outcome: Result<String, String>| {
            match outcome {
                Ok(upload) => finished.finish(&upload),
                Err(why) => finished.failed(&why),
            }
            if let Some(state) = weak.upgrade() {
                *state.busy.borrow_mut() = None;
                refill(&state);
            }
        },
    );
}

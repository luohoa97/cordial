//! The Version page: which runtime Play starts, the builds kept for each
//! (`crate::roblox_versions`) and how they are updated (`crate::updater`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::ShellConfig;
use cordial_shell::i18n::{noop, tr};

use super::{apply_runtime_support, next_launch, translated};

pub(super) fn build_page(
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesPage {
    let runtime = runtime_group(&config, &config_path);
    let updates = crate::updater::build_update_group(config.clone(), config_path.clone());
    let path = (*config_path).clone();
    crate::roblox_versions::build_version_page(parent, config, path, runtime.as_ref(), &updates)
}

/// Listed only when there is a choice to make, so no row offers a runtime Play
/// would refuse. Applied at the next Play; an unknown value falls back to
/// Android.
fn runtime_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> Option<adw::PreferencesGroup> {
    let rosemary_unavailable = crate::launch::rosemary_unavailable_reason();
    if !(crate::launch::rosemary_launchable() || rosemary_unavailable.is_some() || cordial_shell::vr::HOST_SUPPORTED) {
        return None;
    }
    // Untitled: the group below is "Runtimes", and the row says what it is.
    let runtime_group = adw::PreferencesGroup::new();
    // (stored value, label), in combo order. Android is stored as nothing.
    // A runtime is listed only when it can run here.
    let mut choices: Vec<(Option<&'static str>, &'static str)> = vec![(None, "Android")];
    if crate::launch::rosemary_launchable() {
        choices.push((Some("rosemary"), noop("Rosemary (experimental)")));
    }
    if cordial_shell::vr::HOST_SUPPORTED {
        choices.push((Some(crate::runtime_versions::ANDROID_VR_ID), "Android VR"));
    }
    let runtime_model = translated(&choices.iter().map(|(_, label)| *label).collect::<Vec<_>>());
    let stored = config.borrow().game_runtime.clone();
    let selected = choices.iter().position(|(value, _)| *value == stored.as_deref()).unwrap_or(0) as u32;
    // What Cordial (rosemary) cannot do is said where it is chosen: it declares
    // every live setting unsupported (ADR-066).
    const ROSEMARY_LIMITS: &str = noop("Experimental, and off unless you choose it. Settings Rosemary cannot use yet are greyed out with the reason. Shaders, plugins and quit when you leave a game apply to it.");
    const VR_NOTE: &str = noop("Play starts Roblox's Quest build in an OpenXR session. Import that build below first. Text entry, haptics and leaving a game are not finished; use an alt account.");
    let subtitle_for = |value: Option<&str>| match value {
        Some("rosemary") => tr(ROSEMARY_LIMITS),
        Some(_) => tr(VR_NOTE),
        None => String::new(),
    };
    let runtime_row = adw::ComboRow::builder()
        .name("game_runtime")
        .title(tr("Game runtime"))
        .subtitle(subtitle_for(choices.get(selected as usize).and_then(|c| c.0)))
        .model(&runtime_model)
        .selected(selected)
        .build();
    next_launch(&runtime_row);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        runtime_row.connect_selected_notify(move |row| {
            let value = choices.get(row.selected() as usize).and_then(|c| c.0);
            row.set_subtitle(&subtitle_for(value));
            next_launch(row);
            if let Some(dialog) = row.ancestor(adw::PreferencesDialog::static_type()) {
                apply_runtime_support(&dialog, value);
            }
            config.borrow_mut().game_runtime = value.map(str::to_string);
            if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
                tracing::warn!(target: "settings", "could not save the runtime choice: {e}");
            }
        });
    }
    runtime_group.add(&runtime_row);
    // Listed but not selectable, with the reason, for a runtime the user can do
    // nothing about. The combo cannot grey one entry, so it is a row of its
    // own.
    if let Some(reason) = &rosemary_unavailable {
        runtime_group.add(
            &adw::ActionRow::builder()
                .title(tr("Rosemary (experimental)"))
                .subtitle(reason.as_str())
                .sensitive(false)
                .build(),
        );
    }
    Some(runtime_group)
}

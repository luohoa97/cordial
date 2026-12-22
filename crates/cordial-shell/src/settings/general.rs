//! The General page, including the appearance groups that used to be a page of their own.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::{AppearanceScheme, ShellConfig, ThrottleWhen};

use super::{apply_runtime_support, detail, next_launch, persist, NEXT_LAUNCH};

/// "Appearance" — Cordial's own theme preference, independent of anything
/// else on the desktop. `AppearanceScheme::apply` is what makes this take
/// effect immediately; this function only wires the row to it and to disk.
/// Appearance's two groups, added to a page somebody else owns.
///
/// **This was its own tab and did not deserve one.** Reported as "why are there
/// so many tabs": Settings had seven, and two of them held two groups between
/// them. A preferences window is a place people arrive at knowing what they
/// want to change and leave again; a tab per group makes them hunt through
/// seven pages to find the one row they came for.
pub(super) fn add_appearance_groups(
    page: &adw::PreferencesPage,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) {
    // Cloned up front: the theme row's closure below takes ownership of both,
    // and the title bar row further down needs them too.
    let config_for_bar = config.clone();
    let config_path_for_bar = config_path.clone();

    // No group description. What used to be here explained that this is
    // Cordial's own preference rather than the desktop's, that System reads
    // `org.freedesktop.appearance` and updates live, that it falls back to dark
    // when nothing answers the portal, and that Light and Dark stay put
    // regardless. All of that is true and none of it is why anyone opened this
    // page: they came to change the theme. The one consequence a user can act
    // on -- that System tracks the desktop -- is on the row below, and the rest
    // is here, next to the code, which is where this project keeps its
    // reasoning.
    let group = adw::PreferencesGroup::builder().title("Theme").build();

    // Order has to match AppearanceScheme::index/from_index.
    let model = gtk::StringList::new(&["Light", "Dark", "System"]);
    let row = adw::ComboRow::builder()
        .name("appearance")
        .title("Theme")
        .subtitle("System follows the desktop.")
        .model(&model)
        .selected(config.borrow().appearance.index())
        .build();

    row.connect_selected_notify(move |row| {
        let scheme = AppearanceScheme::from_index(row.selected());
        scheme.apply();
        config.borrow_mut().appearance = scheme;
        if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
            tracing::warn!(target: "settings", "could not save {}: {e}", config_path.display());
        }
    });

    group.add(&row);
    page.add(&group);

    // ---- which runtime Play starts (ADR-066) --------------------------------
    //
    // Listed only when Cordial (rosemary) can actually be launched: its runtime
    // next to the shell and a Rosemary on PATH or in CORDIAL_ROSEMARY. A row that
    // offered a runtime Play would then refuse is worse than no row. The stored
    // value is applied at the next Play, and anything unknown falls back to Android.
    let rosemary_unavailable = crate::launch::rosemary_unavailable_reason();
    if crate::launch::rosemary_launchable() || rosemary_unavailable.is_some() || cordial_shell::vr::HOST_SUPPORTED {
        let runtime_group = adw::PreferencesGroup::builder().title("Runtime").build();
        // (stored value, label), in combo order. Android is stored as nothing.
        // A runtime is listed only when it can run here.
        let mut choices: Vec<(Option<&'static str>, &'static str)> = vec![(None, "Cordial (android)")];
        if crate::launch::rosemary_launchable() {
            choices.push((Some("rosemary"), "Cordial (rosemary, experimental)"));
        }
        if cordial_shell::vr::HOST_SUPPORTED {
            choices.push((Some(crate::runtime_versions::ANDROID_VR_ID), "Cordial (android VR)"));
        }
        let runtime_model = gtk::StringList::new(&choices.iter().map(|(_, label)| *label).collect::<Vec<_>>());
        let stored = config_for_bar.borrow().game_runtime.clone();
        let selected = choices.iter().position(|(value, _)| *value == stored.as_deref()).unwrap_or(0) as u32;
        // What Cordial (rosemary) does not do yet, said where the choice is made
        // rather than row by row: the runtime declares every live setting
        // unsupported (ADR-066), so a row left unlabelled would save a value
        // and change nothing, which is a stub that reports success.
        const APPLIES_NEXT_PLAY: &str = "Applies the next time you press Play.";
        const ROSEMARY_LIMITS: &str = "Experimental, and off unless you choose it. Applies the next time you press Play. Settings Cordial (rosemary) cannot use yet are greyed out below with the reason. MangoHUD, shaders, plugins and quit when you leave a game apply to it.";
        const VR_NOTE: &str = "Play starts Roblox's Quest build in an OpenXR session. Import the build on the Version page first. Text entry, haptics and leaving a game are not finished; use an alt account.";
        let subtitle_for = |value: Option<&str>| match value {
            Some("rosemary") => ROSEMARY_LIMITS,
            Some(_) => VR_NOTE,
            None => APPLIES_NEXT_PLAY,
        };
        let runtime_row = adw::ComboRow::builder()
            .name("game_runtime")
            .title("Game runtime")
            .subtitle(subtitle_for(choices.get(selected as usize).and_then(|c| c.0)))
            .model(&runtime_model)
            .selected(selected)
            .build();
        runtime_row.set_subtitle_lines(6);
        {
            let config = config_for_bar.clone();
            let config_path = config_path_for_bar.clone();
            runtime_row.connect_selected_notify(move |row| {
                let value = choices.get(row.selected() as usize).and_then(|c| c.0);
                row.set_subtitle(subtitle_for(value));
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
        // Listed but not selectable: a runtime that is missing for a reason
        // the user can do nothing about is said so, rather than left out and
        // asked about in Discord. The combo cannot grey one entry, so it is a
        // row of its own.
        if let Some(reason) = &rosemary_unavailable {
            runtime_group.add(
                &adw::ActionRow::builder()
                    .title("Cordial (rosemary, experimental)")
                    .subtitle(reason.as_str())
                    .sensitive(false)
                    .build(),
            );
        }
        page.add(&runtime_group);
    }

    // ---- the game window's chrome ------------------------------------------
    //
    // Named choices avoid clipped controls from arbitrary pixel heights.
    // Hidden removes chrome without asking the compositor for fullscreen.
    let window_group = adw::PreferencesGroup::builder().title("Game window").build();
    // Order has to match TitleBar::index/from_index.
    let bar_model = gtk::StringList::new(crate::shell_config::TitleBar::LABELS);
    let bar_row = adw::ComboRow::builder()
        .name("title_bar")
        .title("Title bar")
        .model(&bar_model)
        .selected(config_for_bar.borrow().title_bar.index())
        .build();
    {
        let config = config_for_bar.clone();
        let config_path = config_path_for_bar.clone();
        bar_row.connect_selected_notify(move |row| {
            let choice = crate::shell_config::TitleBar::from_index(row.selected());
            config.borrow_mut().title_bar = choice;
            // Reported rather than swallowed, and the row is not put back:
            // unlike a switch, a combo that snapped back would hide which value
            // is actually stored. Saying so is the honest half.
            if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
                tracing::warn!(target: "settings", "could not save the title bar choice: {e}");
            }
        });
    }
    bar_row.set_subtitle("Hidden removes the title bar without fullscreen.");
    bar_row.add_suffix(&detail(
        "Hidden also removes the window controls. Use your desktop's window shortcuts to move or close the game. Where your desktop draws the title bar, as KDE Plasma does, Compact is the same as Default.",
    ));
    window_group.add(&bar_row);
    page.add(&window_group);
}

/// "Performance" — the two host-side switches, which are not engine flags.
///
/// Separate from the Graphics group above because they are a different kind of
/// thing: the renderer preference is written into `flags.json` and read by the
/// engine, whereas these two are environment the shell sets on the client
/// process and neither of them is Roblox's business.
///
/// **The MangoHUD row is insensitive when MangoHUD is not installed, and says
/// so.** That is the whole reason this function is longer than it looks like it
/// should be. `MANGOHUD=1` with no layer installed is not an error — the client
/// starts, nothing appears, and nothing anywhere says why — so a switch offered
/// unconditionally would be a control that reports success and does not act.
/// The plugins page in this same window exists in its current form because that
/// exact defect shipped here twice.
/// "Session" — what Cordial does with the client, as opposed to how it runs.
///
/// **One row, and it is in its own group rather than under Performance
/// because it is not one.** It was, briefly, and the correction is the reason
/// this group exists: Performance is GameMode, the background throttle and
/// MangoHUD -- how hard the machine is driven. When to stop is a preference
/// about behaviour, and filing it under Performance would have somebody
/// looking for it in the wrong place and finding the wrong things while they
/// looked.
///
/// A group of one is thin and is the honest shape today. What belongs beside
/// it later is the rest of "what happens around a session" rather than
/// anything about frames.
fn build_session_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Session").build();

    let close_on_leave = adw::SwitchRow::builder()
        .name("close_on_leave")
        .title("Quit when you leave a game")
        // Says which moment it acts on, because the obvious worry is that it
        // fires on a network blip. It does not -- the engine's own "returned
        // to the home screen" is a different log line from any disconnect, and
        // a teleport between places is a disconnect.
        .subtitle("Leaving a server or being disconnected mid-game does not count.")
        .active(config.borrow().close_on_leave)
        .build();
    close_on_leave.set_subtitle_lines(2);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        close_on_leave.connect_active_notify(move |row| {
            config.borrow_mut().close_on_leave = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&close_on_leave);

    // **In Session rather than anywhere else**, because it is about what
    // happens when a launch arrives rather than about graphics or plugins.
    let ticket = adw::SwitchRow::builder()
        .name("carry_launch_ticket")
        .title("Forward browser sign-in tickets to the engine")
        // The row says what it does; the two reasons it is off by default are
        // behind the detail button, and both still have to be somewhere. It
        // moves a credential, which is why somebody might say no, and it is
        // unverified, which is why it might do nothing. A row that promised
        // the feature and silently failed would be the stub-that-lies shape in
        // an interface.
        .subtitle("For manual browser launches; engine support is unverified.")
        .active(config.borrow().carry_launch_ticket)
        .build();
    ticket.set_subtitle_lines(2);
    ticket.add_suffix(&detail(
        "Roblox puts a one-time sign-in ticket in a play link, and this passes it \
         through to the engine.\n\nOff by default for two separate reasons: it moves a \
         credential, and it is not yet confirmed that this engine accepts one, so it \
         may simply do nothing.\n\nAutomatic account matching uses the ticket separately \
         and removes it before launch. Set CORDIAL_BROWSER_ACCOUNT_ROUTING=0 to disable \
         automatic matching.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        ticket.connect_active_notify(move |row| {
            config.borrow_mut().carry_launch_ticket = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&ticket);
    group
}

/// "Launch command" -- a program to start the client behind and extra
/// environment variables (issue #259). Text rows that save on Enter or the apply
/// button, and only when the text passes `launch_wrapper`'s rules, so the file
/// never holds something the next Play would refuse. Applies to every runtime
/// (ADR-071); the group description says what will actually be started.
fn build_launch_command_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Launch command").build();
    let wrapper = adw::EntryRow::builder()
        .name("launch_wrapper")
        .title("Launch wrapper, for example prime-run or gamemoderun")
        .text(config.borrow().launch_wrapper.as_str())
        .show_apply_button(true)
        .build();
    let env = adw::EntryRow::builder()
        .name("launch_env")
        .title("Environment variables, NAME=value separated by spaces")
        .text(config.borrow().launch_env.as_str())
        .show_apply_button(true)
        .build();
    group.add(&wrapper);
    group.add(&env);

    // What Play would start with the text as it is now, or why it would refuse.
    // GameMode is already requested by the client itself, so it needs no wrapper.
    let describe = |wrapper_text: &str, env_text: &str| -> Result<String, String> {
        let extras = crate::launch_wrapper::resolve(&ShellConfig {
            launch_wrapper: wrapper_text.to_string(),
            launch_env: env_text.to_string(),
            ..ShellConfig::default()
        })?;
        let vars: String = extras.env.iter().map(|(k, _)| format!("{k}=… ")).collect();
        Ok(format!("Will run: {vars}{}cordial-run … {NEXT_LAUNCH}", extras.prefix()))
    };
    let show = {
        let group = group.downgrade();
        move |result: &Result<String, String>| {
            if let Some(group) = group.upgrade() {
                group.set_description(Some(&glib::markup_escape_text(match result {
                    Ok(t) | Err(t) => t,
                })));
            }
        }
    };
    show(&describe(&config.borrow().launch_wrapper, &config.borrow().launch_env));

    let save = Rc::new(
        move |config: &Rc<RefCell<ShellConfig>>,
              config_path: &Rc<PathBuf>,
              wrapper: &adw::EntryRow,
              env: &adw::EntryRow| {
            let (w, e) = (wrapper.text().trim().to_string(), env.text().trim().to_string());
            let result = describe(&w, &e);
            show(&result);
            for row in [wrapper, env] {
                if result.is_err() {
                    row.add_css_class("error")
                } else {
                    row.remove_css_class("error")
                }
            }
            if result.is_ok() {
                {
                    let mut c = config.borrow_mut();
                    c.launch_wrapper = w;
                    c.launch_env = e;
                }
                persist(config, config_path);
            }
        },
    );
    for row in [&wrapper, &env] {
        let (config, config_path, save, wrapper, env) =
            (config.clone(), config_path.clone(), save.clone(), wrapper.clone(), env.clone());
        // `apply` is the button that appears once the text changed, and Enter.
        row.connect_apply(move |_| save(&config, &config_path, &wrapper, &env));
    }
    group
}

fn build_performance_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    // No group description here: Graphics, the first group
    // on this same page, already says "takes effect the next time you press
    // Roblox", and this page has no search (search_enabled(false)), so every
    // reader meets that sentence before reaching this one. Saying it a third
    // time in a row is the exact restated-boilerplate the Appearance group's
    // own history argues against.
    let group = adw::PreferencesGroup::builder().title("Performance").build();

    let gamemode = adw::SwitchRow::builder()
        .name("gamemode")
        .title("Feral GameMode")
        // The caveat stays and the inventory goes. Which four knobs gamemoded
        // turns is its business; that the switch silently does nothing without
        // it installed is the surprise, and a switch that hides that is the
        // "stub that returns success" shape in an interface.
        .subtitle("Performance governor and no screensaver while you play. Needs gamemoded installed.")
        .active(config.borrow().gamemode)
        .build();
    gamemode.set_subtitle_lines(2);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        gamemode.connect_active_notify(move |row| {
            config.borrow_mut().gamemode = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&gamemode);

    // Order has to match ThrottleWhen::index/from_index.
    let throttle_model =
        gtk::StringList::new(&["When the window is not visible", "When the window is not focused", "Never"]);
    let throttle = adw::ComboRow::builder()
        .name("throttle")
        .title("Slow the game down in the background")
        // Six sentences became one, and the one that survived is the
        // misleading-if-omitted half: **Roblox is told the window lost focus
        // whichever option is chosen**, so "Never" does not mean the engine
        // never learns it is in the background. Someone who read only a tidy
        // label would pick Never expecting that and be wrong. The rest -- that
        // the three options trade battery against a second-monitor window
        // staying live, and why "not visible" is the default -- is a design
        // rationale, and the option names carry enough of it to choose by.
        .subtitle("Roblox is told when the window loses focus either way; this is only what Cordial does about it.")
        .model(&throttle_model)
        .selected(config.borrow().throttle.index())
        .build();
    throttle.set_subtitle_lines(3);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        throttle.connect_selected_notify(move |row| {
            config.borrow_mut().throttle = ThrottleWhen::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&throttle);

    // Order has to match PointerAcceleration::index/from_index.
    //
    // Two options rather than three, and the missing one is "never". While the
    // cursor is unlocked Cordial is handed an absolute position the compositor
    // has already accelerated, so there is no unaccelerated absolute to fall
    // back to and the desktop's setting applies regardless. A "never" entry
    // would be a menu item that silently does nothing, which is the interface
    // shape of a stub that returns success. Naming the default after what
    // actually happens -- the cursor follows the system, the camera does not --
    // says the true thing in the same space.
    let accel_model = gtk::StringList::new(&["Only the cursor", "Cursor and camera"]);
    let accel = adw::ComboRow::builder()
        .name("pointer_acceleration")
        .title("Use system mouse acceleration settings")
        // The half that is misleading if omitted: this is not an "add
        // acceleration" switch. It decides whether the desktop's own pointer
        // profile reaches the camera, so somebody who has already turned
        // acceleration off system-wide will find it changes only speed. Said
        // here because the obvious reading of the title is that turning it on
        // introduces acceleration from nowhere.
        .subtitle("Cursor and camera by default. Choose Only the cursor for raw camera movement.")
        .model(&accel_model)
        .selected(config.borrow().pointer_acceleration.index())
        .build();
    accel.set_subtitle_lines(2);
    accel.add_suffix(&detail(
        "This is not an \"add acceleration\" switch. It decides whether your desktop's \
         own pointer profile reaches the camera as well as the cursor.\n\nSo if you have \
         already turned acceleration off system-wide, choosing both changes only speed.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        accel.connect_selected_notify(move |row| {
            config.borrow_mut().pointer_acceleration =
                crate::shell_config::PointerAcceleration::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&accel);

    let layer = crate::launch::mangohud_layer();
    let mangohud = adw::SwitchRow::builder()
        .name("mangohud")
        .title("MangoHUD overlay")
        .subtitle(match &layer {
            Some(_) => "Frame rate, frame times and CPU/GPU load, drawn over the game.".to_string(),
            // Named as the reason the switch is dead, with the fix. A row that
            // was simply greyed out would leave somebody toggling it and
            // wondering what they had done wrong.
            //
            // **The one row whose explanation cannot move into a `detail`
            // popover**, because the row is insensitive and a button inside an
            // insensitive row cannot be pressed. So the hint was shortened
            // instead -- see `launch::mangohud_install_hint`, which used to run
            // to four lines and was reported truncated mid-sentence, which is
            // the worst of both.
            None => format!(
                "Not available: MangoHUD's Vulkan layer is not installed.\n{}",
                crate::launch::mangohud_install_hint()
            ),
        })
        // A stale `true` in shell.json must not read as on when the layer has
        // since been uninstalled, because at launch it would not be on.
        .active(config.borrow().mangohud && layer.is_some())
        .sensitive(layer.is_some())
        .build();
    mangohud.set_subtitle_lines(3);
    // Only when the row is offering the switch; the other subtitle is an
    // explanation of why it is dead, and "applies at next launch" to a switch
    // that cannot be pressed is noise.
    if layer.is_some() {
        next_launch(&mangohud);
    }
    // Only when it is there to describe: see `detail`, and the comment above.
    if let Some(path) = &layer {
        mangohud.add_suffix(&detail(&format!(
            "Drawn by MangoHUD's Vulkan layer, which this machine has at\n{}\n\nWhat the \
             overlay shows and where it sits is MangoHUD's own configuration, not \
             Cordial's.",
            path.display()
        )));
    }
    {
        let config = config.clone();
        let config_path = config_path.clone();
        mangohud.connect_active_notify(move |row| {
            config.borrow_mut().mangohud = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&mangohud);

    // Same shape as the MangoHUD row immediately above, for the same reason:
    // an implicit Vulkan layer Cordial does not implement, so the switch is
    // only offered when the layer is actually there. See
    // `launch::vkbasalt_layer` and ADR-041.
    let vkbasalt_layer = crate::launch::vkbasalt_layer();
    let vkbasalt = adw::SwitchRow::builder()
        .name("vkbasalt")
        .title("Shaders (vkBasalt)")
        .subtitle(match &vkbasalt_layer {
            Some(_) => "Sharpening and anti-aliasing, drawn over the game by vkBasalt's Vulkan layer.".to_string(),
            // Same reason the MangoHUD row below states its own dead-switch
            // wording inline rather than in a `detail` popover: a button
            // inside an insensitive row cannot be pressed.
            None => format!(
                "Not available: vkBasalt's Vulkan layer is not installed.\n{}",
                crate::launch::vkbasalt_install_hint()
            ),
        })
        // A stale `true` in shell.json must not read as on once the layer has
        // been uninstalled, because at launch it would not be.
        .active(config.borrow().vkbasalt && vkbasalt_layer.is_some())
        .sensitive(vkbasalt_layer.is_some())
        .build();
    vkbasalt.set_subtitle_lines(3);
    if vkbasalt_layer.is_some() {
        next_launch(&vkbasalt);
    }
    if let Some(path) = &vkbasalt_layer {
        let profile = config.borrow().profile.clone();
        let config_note = match crate::launch::vkbasalt_config_path(&profile) {
            Ok(p) => format!(
                "Its own settings live at\n{}\nwritten the first time this switch is turned on, \
                 and never overwritten once it exists.",
                p.display()
            ),
            Err(e) => format!("Its config could not be located: {e}"),
        };
        vkbasalt.add_suffix(&detail(&format!(
            "Drawn by vkBasalt's Vulkan layer, which this machine has at\n{}\n\n{}\n\nThe \
             effects, sharpening strength and toggle key are vkBasalt's own configuration, \
             not Cordial's.",
            path.display(),
            config_note
        )));
    }
    {
        let config = config.clone();
        let config_path = config_path.clone();
        vkbasalt.connect_active_notify(move |row| {
            config.borrow_mut().vkbasalt = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&vkbasalt);

    group
}

/// "General" — ordinary client settings.
///
/// Resolution and monitor placement are genuine `cordial-run` options and are
/// still not offered here: `CORDIAL_MONITOR` and `CORDIAL_FULLSCREEN` are read
/// only by the X11 backend and do nothing on the Wayland one the launcher asks
/// for, so a row for either would be a control that changes nothing — which is
/// exactly what the Renderer row turned out to be until this change.
/// "Running now": what the game that is open says about how it takes these
/// settings.
///
/// **The runtime's word, not this window's.** The rows below say "Applies at
/// next launch" from a table the shell keeps; this group reads the declaration
/// the running runtime sent in `settings.get` (ADR-044, ADR-055), so a runtime
/// that takes a setting differently is described as it is. Hidden when nothing
/// is running, which is every time the window is opened before a game is
/// started, and refreshed while it is open because a game can start or exit
/// under it.
fn add_running_group(page: &adw::PreferencesPage) {
    let row = adw::ActionRow::builder().build();
    let group = adw::PreferencesGroup::builder().title("Running now").visible(false).build();
    group.add(&row);
    page.add(&group);
    let refresh = {
        let (group, row) = (group.downgrade(), row.downgrade());
        move || {
            let (Some(group), Some(row)) = (group.upgrade(), row.upgrade()) else { return glib::ControlFlow::Break };
            match crate::live::running_summary() {
                Some(r) => {
                    row.set_title(&glib::markup_escape_text(&r.title));
                    row.set_subtitle(&glib::markup_escape_text(&r.detail));
                    group.set_visible(true);
                }
                None => group.set_visible(false),
            }
            glib::ControlFlow::Continue
        }
    };
    refresh();
    glib::timeout_add_seconds_local(2, refresh);
}

pub(super) fn build_general_page(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("General")
        .name("general")
        .icon_name("preferences-other-symbolic")
        .build();
    add_running_group(&page);

    let group = adw::PreferencesGroup::builder()
        .title("Graphics")
        // "The choice is settled before Roblox loads its renderer" is why it
        // needs a relaunch; the user only needs the "needs a relaunch".
        // Says it for the rows that need it: the renderer, the graphics
        // optimisation and frame pacing are settled before the engine draws
        // anything. Controllers is not among them -- it takes effect while a
        // game is running (ADR-044) -- so the sentence names what it covers
        // instead of claiming the whole group.
        .description("The renderer, optimisation mode and frame pacing apply at next launch.")
        .build();

    // **Not backed by `FStringDebugGraphicsPreferredBackend` any more.** That
    // flag was measured on 2026-08-03 and changes nothing: deliberate rubbish,
    // five GLES spellings and the "confirmed" `"Vulkan"` all produced the same
    // `pack vulkan_mobile`, because Vulkan is what the engine takes regardless.
    // The row it backed looked like a setting and was one only by coincidence.
    //
    // What decides the backend is whether Cordial offers a Vulkan loader at all,
    // since `libroblox.so` links none and `dlopen`s it. So this writes
    // `shell.json` and `launch.rs` passes `CORDIAL_GRAPHICS`; the runtime's
    // `graphics` module has the full measurement.
    let model = gtk::StringList::new(&["Automatic", "Vulkan", "OpenGL ES"]);
    let selected = match config.borrow().graphics.as_str() {
        "vulkan" => 1,
        "gles" => 2,
        _ => 0,
    };
    let row = adw::ComboRow::builder()
        .name("graphics")
        .title("Renderer")
        // The per-option mechanics (Vulkan keeps the engine's own GLES3
        // fallback; OpenGL ES withholds the Vulkan loader and has no fallback
        // of its own; Automatic is the only value a plugin may override,
        // because an absent `CORDIAL_GRAPHICS` is what leaves it room) are in
        // `launch.rs` beside the code that sends them. What a user needs is
        // which one to leave it on.
        .subtitle("Automatic lets Roblox choose, and is the only setting a plugin may override.")
        .model(&model)
        .selected(selected)
        .build();
    row.set_subtitle_lines(2);

    {
        let config = config.clone();
        let config_path = config_path.clone();
        row.connect_selected_notify(move |row| {
            let value = match row.selected() {
                1 => "vulkan",
                2 => "gles",
                _ => "automatic",
            };
            config.borrow_mut().graphics = value.to_string();
            persist(&config, &config_path);
        });
    }

    group.add(&row);

    // Order has to match GraphicsOptimization::index/from_index.
    //
    // Five entries rather than a device dropdown beside a CPU dropdown. The
    // reasoning is in `GraphicsOptimization`'s own doc: they are two
    // parameters and one question, and a cross product of them would be six
    // rows for combinations nobody has measured. Each label here names what it
    // actually sets.
    // **Short enough that the row can show which one is selected.** These read
    // "Windows PC, more CPU cores" and the row rendered "Windows PC, more..."
    // -- the ellipsis landing exactly on the word that distinguishes the three
    // Windows PC entries from each other, so the control could not be read at
    // a glance and the two core-count variants were indistinguishable.
    // Reported alongside the same fault on Frame pacing.
    //
    // The device and the core count are two facts, so they are separated by a
    // dash rather than run together into a sentence: the eye can find "more
    // cores" at the end of a short label in a way it cannot find "more CPU
    // cores" at the end of a long one.
    let optimisation_model = gtk::StringList::new(&[
        "Windows PC",
        "Roblox app",
        "Android tablet",
        "Windows PC - more cores",
        "Windows PC - fewer cores",
    ]);
    let optimisation = adw::ComboRow::builder()
        .name("graphics_optimization_mode")
        .title("Graphics optimisation")
        // **The honest half, and the half that would be misleading if left
        // out.** It would be easy to write this row as though picking a
        // different device made Roblox draw less, and nothing has shown that.
        // What is established is what each identity makes roblox.com serve
        // (`native/init_params.cpp`'s `device_identity`) and that `isTablet` is
        // a field the engine reads; the step from there to a frame rate is an
        // inference, and a settings page is the last place it should be stated
        // as fact.
        // Trimmed to three lines from five, for the same reason as the labels:
        // a subtitle long enough to squeeze the value out of the row is not
        // helping anybody read the row. The parts kept are the two that change
        // what somebody picks -- that Android tablet has been reported to
        // break things, and that none of this has been measured to change the
        // frame rate. The rest, including which identity roblox.com serves
        // what to, is in `GraphicsOptimization`'s own doc beside the code.
        .subtitle("What Cordial tells Roblox it is, and how many cores the engine may use.")
        .model(&optimisation_model)
        .selected(config.borrow().graphics_optimization_mode.index())
        .build();
    optimisation.set_subtitle_lines(2);
    optimisation.add_suffix(&detail(
        "Android tablet claims a mobile screen, and has been reported to break some \
         features.\n\nNone of these has been measured to change the frame rate. What is \
         established is what each identity makes roblox.com serve, which is a different \
         thing from how fast the client draws.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        optimisation.connect_selected_notify(move |row| {
            config.borrow_mut().graphics_optimization_mode =
                crate::shell_config::GraphicsOptimization::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&optimisation);

    // Order has to match PresentMode::index/from_index.
    //
    // **Automatic is last, not first, and that is the opposite of the Renderer
    // row above.** There it is first because it is the recommended value; here
    // the recommended value is FIFO, and putting the one that means "no
    // opinion" at the top of a list whose whole point is a power default would
    // invite people to leave it there. It stays on the list because an absent
    // `CORDIAL_PRESENT_MODE` is the only state in which a plugin's
    // `CordialPresentMode` counts, and removing the row's only route to that
    // state would silently retire a capability ADR-020 documents.
    // **Short enough to read in the row, which the first draft was not.**
    // An `AdwComboRow` puts the selected value in whatever space the title and
    // subtitle leave and ellipsises it: "Uncapped, no tearing (Mailbox)" came
    // out as "Uncapped, no tearing (..." with the one word that distinguishes
    // it cut off. Reported with a screenshot. These are the names the request
    // used, they fit, and what each means is one line below instead of five
    // squeezed into the row.
    //
    // Mailbox first, because it is the default and the recommended value, and
    // the Renderer row above puts its own default first for that reason. FIFO
    // was briefly the default and briefly first; it is neither now, and the
    // subtitle names the cost rather than leaving somebody to find it the way
    // the first reporter did.
    let present_model = gtk::StringList::new(&["Mailbox", "FIFO", "Immediate", "Automatic"]);
    let present = adw::ComboRow::builder()
        .name("present_mode")
        .title("Frame pacing")
        // What a user can act on, in the order they need it: what the default
        // does, what changing it costs, and the one caveat that would
        // otherwise read as a bug. The mechanics -- that this is
        // `VkSwapchainCreateInfoKHR::presentMode`, that FIFO is the only mode
        // the specification guarantees, that a mode the driver does not
        // advertise leaves the engine's own choice standing -- are in
        // `shell_config::PresentMode` and in the runtime beside the code.
        .subtitle(
            "Mailbox is responsive and costs battery. FIFO matches your display and saves power, \
             at the cost of a floatier mouse.",
        )
        .model(&present_model)
        .selected(config.borrow().present_mode.index())
        .build();
    present.set_subtitle_lines(2);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        present.connect_selected_notify(move |row| {
            config.borrow_mut().present_mode = crate::shell_config::PresentMode::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&present);

    // A switch rather than a combo, because it is one question with two
    // answers, and it lives beside Frame pacing rather than under Performance
    // because it decides what Cordial tells the engine about the machine --
    // the same kind of thing as the Renderer row -- and not how hard the
    // machine is driven.
    let gamepad = adw::SwitchRow::builder()
        .name("gamepad")
        .title("Controllers")
        // **The caveat is on the row because it is the reason somebody would
        // turn this off.** The buttons work; the glyphs Roblox draws may name
        // the wrong brand, because which integer selects which brand is still
        // unestablished (Sober #584 and #1810 are the same symptom on the
        // neighbouring runtime). Somebody who would rather have no controller
        // than the wrong buttons drawn should be able to see that here rather
        // than discover it in a game.
        .subtitle("Roblox may draw the wrong brand of button glyphs; the buttons work.")
        .active(config.borrow().gamepad)
        .build();
    gamepad.set_subtitle_lines(2);
    gamepad.add_suffix(&detail(
        "Which integer selects which brand of glyph is still unestablished, so a \
         controller can end up drawn as the wrong one. The buttons themselves are \
         mapped correctly.\n\nTurn this off if you would rather have no controller than \
         the wrong buttons drawn, or if a device that is not a controller is being \
         detected as one.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        gamepad.connect_active_notify(move |row| {
            config.borrow_mut().gamepad = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&gamepad);

    // Three positions side by side rather than a menu, because the choices have
    // an order and the middle one is the default. Linked toggle buttons and not
    // an `AdwToggleGroup`: that one needs libadwaita 1.7 and Cordial builds
    // against 1.5.
    let touchscreen = adw::ActionRow::builder()
        .name("touchscreen")
        .title("Report touchscreen")
        .subtitle("Automatic: not beside a keyboard and mouse.")
        .build();
    touchscreen.set_subtitle_lines(2);
    next_launch(&touchscreen);
    let positions = gtk::Box::builder().css_classes(["linked"]).valign(gtk::Align::Center).build();
    let mut first: Option<gtk::ToggleButton> = None;
    for (choice, label) in crate::shell_config::Touchscreen::ALL {
        let button = gtk::ToggleButton::builder().label(label).active(config.borrow().touchscreen == choice).build();
        button.set_group(first.as_ref());
        first.get_or_insert_with(|| button.clone());
        let config = config.clone();
        let config_path = config_path.clone();
        button.connect_toggled(move |button| {
            if button.is_active() {
                config.borrow_mut().touchscreen = choice;
                persist(&config, &config_path);
            }
        });
        positions.append(&button);
    }
    touchscreen.add_suffix(&positions);
    touchscreen.add_suffix(&detail(
        "Some games show their phone layout when they know there is a touchscreen, even \
         while you play with a keyboard and mouse. Others need to know, or they show no \
         thumbstick when you play with your fingers.\n\nChoose Always to play by touch on a \
         laptop. Taps reach the game with every choice.",
    ));
    group.add(&touchscreen);

    page.add(&group);
    page.add(&build_performance_group(config.clone(), config_path.clone()));
    page.add(&build_session_group(config.clone(), config_path.clone()));
    page.add(&build_launch_command_group(config, config_path));
    page
}

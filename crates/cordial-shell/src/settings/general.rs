//! The General page, including the appearance groups that used to be a page of their own.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::{AppearanceScheme, LauncherLayout, ShellConfig, ThrottleWhen};
use cordial_shell::gpu;
use cordial_shell::vulkan_probe::{self, Device, Kind};

use super::{apply_runtime_support, detail, next_launch, persist, save_combo, save_switch, NEXT_LAUNCH};

/// "Appearance", Cordial's own theme preference (`AppearanceScheme::apply` acts
/// at once). Two groups added to a page somebody else owns rather than a tab of
/// their own.
pub(super) fn add_appearance_groups(
    page: &adw::PreferencesPage,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) {
    page.add(&theme_group(&config, &config_path));
    if let Some(group) = runtime_group(&config, &config_path) {
        page.add(&group);
    }
    page.add(&window_group(&config, &config_path));
}

fn theme_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    // No group description: the one thing a user can act on, that System tracks
    // the desktop, is on the row below.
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

    // Applied by its own handler, so nothing restyles while the config is borrowed.
    row.connect_selected_notify(|row| AppearanceScheme::from_index(row.selected()).apply());
    save_combo(&row, config, config_path, |c, i| c.appearance = AppearanceScheme::from_index(i));

    group.add(&row);

    let names = LauncherLayout::ALL.map(|(_, name)| name);
    let chosen = config.borrow().launcher_layout;
    let layout = adw::ComboRow::builder()
        .name("launcher_layout")
        .title("Launcher layout")
        .subtitle("How the launcher's window is arranged. A small window always has one column.")
        .model(&gtk::StringList::new(&names))
        .selected(LauncherLayout::ALL.iter().position(|(which, _)| *which == chosen).unwrap_or(0) as u32)
        .build();
    layout.add_suffix(&detail(
        "Shelf: the logo, with the games you played along the bottom.\n\n\
         Sidebar: your games in a list, and the one you choose large. Play joins that game.\n\n\
         Backdrop: the last game you played fills the window. Play joins it again.\n\n\
         Player card: your character and your time played, beside your games.\n\n\
         In Sidebar and Backdrop, Home opens Roblox without a game. Both look like Shelf until you have \
         played one. The change shows when you close Settings.",
    ));
    save_combo(&layout, config, config_path, |c, i| {
        if let Some((which, _)) = LauncherLayout::ALL.get(i as usize) {
            c.launcher_layout = *which;
        }
    });
    group.add(&layout);

    let logo = adw::SwitchRow::builder()
        .name("logo_3d")
        .title("3D logo")
        .subtitle("The launcher's logo is solid, and your Roblox character sits on it.")
        .active(config.borrow().logo_3d)
        .build();
    logo.add_suffix(&detail(
        "Needs a signed-in profile. The launcher asks Roblox for your character with your saved login and keeps a copy.\n\n\
         The logo stays flat on a slow graphics card, in power saver mode, and when your desktop's animations are \
         off.\n\n\
         On Frostbite days (21 to 25 December and 1 April) it has winter colours and snow, and your character \
         rides in a sleigh on it.\n\n\
         In the other launcher layouts your character stands beside your games. Without 3D they have Roblox's \
         picture of it.",
    ));
    save_switch(&logo, config, config_path, |c, on| c.logo_3d = on);
    group.add(&logo);
    group
}

/// Listed only when there is a choice to make, so no row offers a runtime Play
/// would refuse. Applied at the next Play; an unknown value falls back to
/// Android.
fn runtime_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> Option<adw::PreferencesGroup> {
    let rosemary_unavailable = crate::launch::rosemary_unavailable_reason();
    if !(crate::launch::rosemary_launchable() || rosemary_unavailable.is_some() || cordial_shell::vr::HOST_SUPPORTED) {
        return None;
    }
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
    let stored = config.borrow().game_runtime.clone();
    let selected = choices.iter().position(|(value, _)| *value == stored.as_deref()).unwrap_or(0) as u32;
    // What Cordial (rosemary) cannot do is said where it is chosen: it declares
    // every live setting unsupported (ADR-066).
    const APPLIES_NEXT_PLAY: &str = "Applies the next time you press Play.";
    const ROSEMARY_LIMITS: &str = "Experimental, and off unless you choose it. Applies the next time you press Play. Settings Cordial (rosemary) cannot use yet are greyed out below with the reason. Shaders, plugins and quit when you leave a game apply to it.";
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
    {
        let config = config.clone();
        let config_path = config_path.clone();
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
    // Listed but not selectable, with the reason, for a runtime the user can do
    // nothing about. The combo cannot grey one entry, so it is a row of its
    // own.
    if let Some(reason) = &rosemary_unavailable {
        runtime_group.add(
            &adw::ActionRow::builder()
                .title("Cordial (rosemary, experimental)")
                .subtitle(reason.as_str())
                .sensitive(false)
                .build(),
        );
    }
    Some(runtime_group)
}

/// Named choices avoid clipped controls from arbitrary pixel heights.
/// Hidden removes chrome without asking the compositor for fullscreen.
fn window_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    let window_group = adw::PreferencesGroup::builder().title("Game window").build();
    // Order has to match TitleBar::index/from_index.
    let bar_model = gtk::StringList::new(crate::shell_config::TitleBar::LABELS);
    let bar_row = adw::ComboRow::builder()
        .name("title_bar")
        .title("Title bar")
        .model(&bar_model)
        .selected(config.borrow().title_bar.index())
        .build();
    {
        let config = config.clone();
        let config_path = config_path.clone();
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
    window_group
}

/// "Session" — what Cordial does with the client, as opposed to how it runs.
/// Its own group, because when to stop is not a Performance setting.
fn build_session_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Session").build();

    let close_on_leave = adw::SwitchRow::builder()
        .name("close_on_leave")
        .title("Quit when you leave a game")
        // The obvious worry is that it fires on a network blip; returning home
        // and disconnecting are different engine log lines.
        .subtitle("Leaving a server or being disconnected mid-game does not count.")
        .active(config.borrow().close_on_leave)
        .build();
    save_switch(&close_on_leave, &config, &config_path, |c, on| c.close_on_leave = on);
    group.add(&close_on_leave);

    // **In Session rather than anywhere else**, because it is about what
    // happens when a launch arrives rather than about graphics or plugins.
    let ticket = adw::SwitchRow::builder()
        .name("carry_launch_ticket")
        .title("Forward browser sign-in tickets to the engine")
        // Off by default: it moves a credential and engine support is
        // unverified. The row must not promise what may do nothing.
        .subtitle("For manual browser launches; engine support is unverified.")
        .active(config.borrow().carry_launch_ticket)
        .build();
    ticket.add_suffix(&detail(
        "Roblox puts a one-time sign-in ticket in a play link, and this passes it \
         through to the engine.\n\nOff by default for two separate reasons: it moves a \
         credential, and it is not yet confirmed that this engine accepts one, so it \
         may simply do nothing.\n\nAutomatic account matching uses the ticket separately \
         and removes it before launch. Set CORDIAL_BROWSER_ACCOUNT_ROUTING=0 to disable \
         automatic matching.",
    ));
    save_switch(&ticket, &config, &config_path, |c, on| c.carry_launch_ticket = on);
    group.add(&ticket);
    group
}

/// "Launch command": a wrapper program and extra environment variables (issue
/// #259), for every runtime (ADR-071). Saved on Enter or apply, and only when
/// `launch_wrapper` accepts it, so the file never holds what Play would refuse.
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

fn mangohud_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    let layer = crate::launch::mangohud_layer();
    let mangohud = adw::SwitchRow::builder()
        .name("mangohud")
        .title("MangoHUD overlay")
        .subtitle(match &layer {
            Some(_) => "Frame rate, frame times and CPU/GPU load, drawn over the game.".to_string(),
            // The dead switch names its reason and fix, in the subtitle because
            // a `detail` button in an insensitive row cannot be pressed. Keep
            // the hint short (`launch::mangohud_install_hint`).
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
    save_switch(&mangohud, config, config_path, |c, on| c.mangohud = on);
    mangohud
}

/// As the MangoHUD row: an implicit Vulkan layer, offered only when present
/// (`launch::vkbasalt_layer`, ADR-041).
fn vkbasalt_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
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
    save_switch(&vkbasalt, config, config_path, |c, on| c.vkbasalt = on);
    vkbasalt
}

/// "Performance": host-side switches, environment on the client rather than
/// engine flags. The MangoHUD row is insensitive without the layer, since
/// `MANGOHUD=1` would silently do nothing.
fn build_performance_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    // No group description: Graphics, above on this page, already says when
    // changes apply.
    let group = adw::PreferencesGroup::builder().title("Performance").build();

    let gamemode = adw::SwitchRow::builder()
        .name("gamemode")
        .title("Feral GameMode")
        // Say it needs gamemoded: without it the switch silently does nothing.
        .subtitle("Performance governor and no screensaver while Roblox is running. Needs gamemoded installed.")
        .active(config.borrow().gamemode)
        .build();
    save_switch(&gamemode, &config, &config_path, |c, on| c.gamemode = on);
    group.add(&gamemode);

    // Order has to match ThrottleWhen::index/from_index.
    let throttle_model =
        gtk::StringList::new(&["When the window is not visible", "When the window is not focused", "Never"]);
    let throttle = adw::ComboRow::builder()
        .name("throttle")
        .title("Slow the game down in the background")
        // Says the part a reader would get wrong: Roblox is told about lost
        // focus whichever option is chosen, "Never" included.
        .subtitle("Roblox is told when the window loses focus either way; this is only what Cordial does about it.")
        .model(&throttle_model)
        .selected(config.borrow().throttle.index())
        .build();
    save_combo(&throttle, &config, &config_path, |c, i| c.throttle = ThrottleWhen::from_index(i));
    group.add(&throttle);

    // Order has to match PointerAcceleration::index/from_index. No "never": an
    // unlocked cursor gets an absolute position the compositor already
    // accelerated, so the desktop's setting applies regardless.
    let accel_model = gtk::StringList::new(&["Only the cursor", "Cursor and camera"]);
    let accel = adw::ComboRow::builder()
        .name("pointer_acceleration")
        .title("Use system mouse acceleration settings")
        // This does not add acceleration: it decides whether the desktop's
        // pointer profile reaches the camera.
        .subtitle("Cursor and camera by default. Choose Only the cursor for raw camera movement.")
        .model(&accel_model)
        .selected(config.borrow().pointer_acceleration.index())
        .build();
    accel.add_suffix(&detail(
        "This is not an \"add acceleration\" switch. It decides whether your desktop's \
         own pointer profile reaches the camera as well as the cursor.\n\nSo if you have \
         already turned acceleration off system-wide, choosing both changes only speed.",
    ));
    save_combo(&accel, &config, &config_path, |c, i| {
        c.pointer_acceleration = crate::shell_config::PointerAcceleration::from_index(i)
    });
    group.add(&accel);

    group.add(&sound_delay_row(&config, &config_path));
    group.add(&mangohud_row(&config, &config_path));
    group.add(&vkbasalt_row(&config, &config_path));

    group
}

fn sound_delay_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    use crate::shell_config::SoundDelay;
    let current = config.borrow().sound_delay;
    let row = adw::ComboRow::builder()
        .name("sound_delay")
        .title("Sound delay")
        .subtitle("Low and Lowest make sounds arrive sooner, but may crackle on a slower PC.")
        .model(&gtk::StringList::new(&SoundDelay::ALL.map(|(_, label)| label)))
        .selected(SoundDelay::ALL.iter().position(|(choice, _)| *choice == current).unwrap_or(0) as u32)
        .build();
    next_launch(&row);
    row.add_suffix(&detail(
        "Normal leaves it to your sound server. Low and Lowest ask it for shorter blocks of \
         sound. If sound crackles, go back to Normal.\n\nYour sound server has the last word: \
         if it is set up with a longer minimum, every choice sounds the same.",
    ));
    save_combo(&row, config, config_path, |c, i| c.sound_delay = SoundDelay::ALL[i as usize].0);
    row
}

/// "Running now": what the open game declared in `settings.get` (ADR-044,
/// ADR-055), not the shell's table. Hidden when nothing runs and refreshed
/// while open.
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

/// Three linked toggle buttons, since the choices are ordered; `AdwToggleGroup`
/// needs libadwaita 1.7 and Cordial builds against 1.5.
fn touchscreen_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ActionRow {
    let touchscreen = adw::ActionRow::builder()
        .name("touchscreen")
        .title("Report touchscreen")
        .subtitle("Automatic: not beside a keyboard and mouse.")
        .build();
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
    touchscreen
}

/// "Graphics card" (#536, ADR-093). Hidden until the machine turns out to have
/// more than one. Their names come from Vulkan, asked off the GTK thread because
/// starting it can wake a sleeping card, and only where sysfs lists a second one.
fn gpu_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .name("gpu")
        .title("Graphics card")
        .subtitle("Automatic leaves it to your system.")
        .visible(false)
        .build();
    next_launch(&row);
    row.add_suffix(&detail(
        "Roblox is shown only the card you choose. A variable you set yourself, such as DRI_PRIME or \
         __NV_PRIME_RENDER_OFFLOAD, wins over this. If the card is gone, Automatic is used.\n\nVR uses \
         the card your headset's software picks.",
    ));
    if gpu::cards().len() > 1 {
        let (row, config, config_path) = (row.clone(), config.clone(), config_path.clone());
        glib::spawn_future_local(async move {
            let limit = std::time::Duration::from_secs(10);
            match gtk::gio::spawn_blocking(move || vulkan_probe::probe(limit)).await {
                Ok(Ok(devices)) => offer_cards(&row, &devices, &config, &config_path),
                Ok(Err(e)) => tracing::warn!(target: "settings", "could not list the graphics cards: {e:?}"),
                Err(_) => tracing::warn!(target: "settings", "could not list the graphics cards"),
            }
        });
    }
    row
}

/// Fill the row and show it, if `devices` holds more than one real card. A
/// software renderer is not one, and Roblox refuses it.
fn offer_cards(row: &adw::ComboRow, devices: &[Device], config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) {
    let id = |d: &Device| gpu::id(d.vendor_id, d.device_id, d.pci.as_deref());
    // Two drivers for one card (RADV beside AMDVLK) list it twice, at one
    // address.
    let mut cards: Vec<&Device> = Vec::new();
    for d in devices.iter().filter(|d| d.kind != Kind::Cpu) {
        if d.pci.is_none() || !cards.iter().any(|c| id(c) == id(d)) {
            cards.push(d);
        }
    }
    if cards.len() < 2 {
        return;
    }
    let mut ids = vec![None];
    let mut names = vec!["Automatic".to_string()];
    for card in &cards {
        ids.push(Some(id(card)));
        let twin = cards.iter().filter(|other| other.name == card.name).count() > 1;
        names.push(match &card.pci {
            Some(pci) if twin => format!("{} ({pci})", card.name),
            _ => card.name.clone(),
        });
    }
    let chosen = config.borrow().gpu.clone();
    let listed = cards.iter().map(|c| (c.vendor_id, c.device_id, c.pci.as_deref()));
    let selected = match &chosen {
        None => 0,
        Some(choice) => gpu::pick(choice, listed).map_or_else(
            // Kept as an entry of its own, so that opening Settings while a card
            // is unplugged does not forget it.
            || {
                ids.push(chosen.clone());
                names.push("Your chosen card (not found)".to_string());
                ids.len() - 1
            },
            |i| i + 1,
        ),
    };
    row.set_model(Some(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>())));
    row.set_selected(selected as u32);
    save_combo(row, config, config_path, move |c, i| c.gpu = ids.get(i as usize).cloned().flatten());
    row.set_visible(true);
}

fn build_graphics_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Graphics")
        // Names the rows that need a relaunch, as Controllers applies to a
        // running game (ADR-044).
        .description("The renderer, optimisation mode and frame pacing apply at next launch.")
        .build();

    // The backend is decided by whether Cordial offers a Vulkan loader, which
    // `libroblox.so` `dlopen`s; `FStringDebugGraphicsPreferredBackend` changes
    // nothing. So this writes `shell.json` and `launch.rs` passes
    // `CORDIAL_GRAPHICS` (`cordial_runtime::graphics`).
    let model = gtk::StringList::new(&["Automatic", "Vulkan", "OpenGL ES"]);
    let selected = match config.borrow().graphics.as_str() {
        "vulkan" => 1,
        "gles" => 2,
        _ => 0,
    };
    let row = adw::ComboRow::builder()
        .name("graphics")
        .title("Renderer")
        // Per-option mechanics are in `cordial_runtime::graphics`; the user needs
        // to know which to leave it on.
        .subtitle("Automatic lets Roblox choose, and is the only setting a plugin may override.")
        .model(&model)
        .selected(selected)
        .build();

    save_combo(&row, config, config_path, |c, i| {
        let value = match i {
            1 => "vulkan",
            2 => "gles",
            _ => "automatic",
        };
        c.graphics = value.to_string();
    });

    group.add(&row);
    group.add(&gpu_row(config, config_path));

    // Order has to match GraphicsOptimization::index/from_index. Keep labels
    // short, or an ellipsis hides what tells the Roblox app entries apart.
    let optimisation_model = gtk::StringList::new(&[
        "Roblox app",
        "Windows PC",
        "Android tablet",
        "Roblox app - more cores",
        "Roblox app - fewer cores",
    ]);
    let optimisation = adw::ComboRow::builder()
        .name("graphics_optimization_mode")
        .title("Graphics optimisation")
        // Must not suggest that a different identity makes Roblox draw less:
        // nothing has shown that (`native/init_params.cpp`'s `device_identity`).
        // The subtitle stays short so it does not squeeze the value out.
        .subtitle("What Cordial tells Roblox it is, and how many cores the engine may use.")
        .model(&optimisation_model)
        .selected(config.borrow().graphics_optimization_mode.index())
        .build();
    optimisation.add_suffix(&detail(
        "Android tablet claims a mobile screen, and has been reported to break some \
         features.\n\nNone of these has been measured to change the frame rate. What is \
         established is what each identity makes roblox.com serve, which is a different \
         thing from how fast the client draws.",
    ));
    save_combo(&optimisation, config, config_path, |c, i| {
        c.graphics_optimization_mode = crate::shell_config::GraphicsOptimization::from_index(i)
    });
    group.add(&optimisation);

    let scales = crate::shell_config::RENDER_SCALES;
    let labels = scales.map(|percent| format!("{percent}%"));
    let render_scale = adw::ComboRow::builder()
        .name("render_scale")
        .title("Render scale")
        .subtitle("Lower is faster, higher is sharper.")
        .model(&gtk::StringList::new(&labels.each_ref().map(String::as_str)))
        .selected(scales.iter().position(|p| *p == config.borrow().render_scale).unwrap_or(2) as u32)
        .build();
    render_scale.set_subtitle_lines(2);
    next_launch(&render_scale);
    render_scale.add_suffix(&detail(
        "100% draws the game at your screen's own resolution. 50% draws a quarter of the \
         pixels and 200% four times as many, which needs a fast graphics card and a lot of \
         its memory. Buttons and text keep their size.\n\nOnce this and your screen's scale \
         multiply to 200% or more, Roblox draws the 3D world with 80% of the pixels.\n\n\
         This works on Wayland. On X11 it does nothing.",
    ));
    save_combo(&render_scale, config, config_path, move |c, i| c.render_scale = scales[i as usize]);
    group.add(&render_scale);

    // Order has to match PresentMode::index/from_index. Automatic stays listed,
    // being the one state in which a plugin's `CordialPresentMode` counts
    // (ADR-020). Keep labels short or the row ellipsises them.
    let present_model = gtk::StringList::new(&["Mailbox", "FIFO", "Immediate", "Automatic"]);
    let present = adw::ComboRow::builder()
        .name("present_mode")
        .title("Frame pacing")
        // The default, what changing it costs and the one caveat; mechanics are
        // in `shell_config::PresentMode`.
        .subtitle(
            "Mailbox is responsive and costs battery. FIFO matches your display and saves power, \
             at the cost of a floatier mouse. Immediate does not wait for the screen, so it can tear.",
        )
        .model(&present_model)
        .selected(config.borrow().present_mode.index())
        .build();
    save_combo(&present, config, config_path, |c, i| c.present_mode = crate::shell_config::PresentMode::from_index(i));
    group.add(&present);
    let greyed = {
        let config = config.clone();
        move || crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary")
    };
    group.add(&super::frame_rate::build_row(cordial_shell::profile::dir(&config.borrow().profile).ok(), greyed));

    // Beside Frame pacing rather than under Performance: it decides what
    // Cordial tells the engine about the machine.
    let gamepad = adw::SwitchRow::builder()
        .name("gamepad")
        .title("Controllers")
        // The caveat is why somebody would turn this off: which integer selects
        // which glyph brand is unestablished (Sober #584, #1810).
        .subtitle("Roblox may draw the wrong brand of button glyphs; the buttons work.")
        .active(config.borrow().gamepad)
        .build();
    gamepad.add_suffix(&detail(
        "Which integer selects which brand of glyph is still unestablished, so a \
         controller can end up drawn as the wrong one. The buttons themselves are \
         mapped correctly.\n\nTurn this off if you would rather have no controller than \
         the wrong buttons drawn, or if a device that is not a controller is being \
         detected as one.",
    ));
    save_switch(&gamepad, config, config_path, |c, on| c.gamepad = on);
    group.add(&gamepad);

    group.add(&touchscreen_row(config, config_path));
    group
}

/// "General". No resolution or monitor rows: `CORDIAL_MONITOR` and
/// `CORDIAL_FULLSCREEN` are read only by the X11 backend.
pub(super) fn build_general_page(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("General")
        .name("general")
        .icon_name("preferences-other-symbolic")
        .build();
    add_running_group(&page);

    page.add(&build_graphics_group(&config, &config_path));
    page.add(&build_performance_group(config.clone(), config_path.clone()));
    page.add(&build_session_group(config.clone(), config_path.clone()));
    page.add(&build_launch_command_group(config, config_path));
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(vendor_id: u32, kind: Kind, name: &str, pci: &str) -> Device {
        Device {
            vendor_id,
            device_id: 1,
            kind,
            name: name.into(),
            driver_name: None,
            driver_info: None,
            driver_version: 0,
            api_version: 0,
            pci: (!pci.is_empty()).then(|| pci.into()),
        }
    }

    fn entries(row: &adw::ComboRow) -> Vec<String> {
        let model = row.model().and_downcast::<gtk::StringList>().expect("a list of names");
        (0..model.n_items()).filter_map(|i| model.string(i)).map(Into::into).collect()
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn the_graphics_card_row_shows_only_with_a_second_card_and_saves_the_choice() {
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = Rc::new(dir.path().join("shell.json"));
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        let row = || adw::ComboRow::builder().visible(false).build();
        let amd = card(0x1002, Kind::Discrete, "RX", "0000:03:00.0");
        let software = card(0x10005, Kind::Cpu, "llvmpipe", "");

        let one = row();
        offer_cards(&one, &[amd.clone(), amd.clone(), software.clone()], &config, &path);
        assert!(
            !one.is_visible() && one.model().is_none(),
            "neither a second driver for one card nor a software renderer is a second card"
        );

        let two = row();
        let intel = card(0x8086, Kind::Integrated, "UHD", "0000:00:02.0");
        offer_cards(&two, &[intel.clone(), amd.clone(), software], &config, &path);
        assert!(two.is_visible());
        assert_eq!(entries(&two), ["Automatic", "UHD", "RX"]);
        assert_eq!((two.selected(), config.borrow().gpu.as_deref()), (0, None));
        two.set_selected(2);
        assert_eq!(config.borrow().gpu.as_deref(), Some("1002:0001@0000:03:00.0"));
        assert_eq!(crate::shell_config::load(&path).gpu.as_deref(), Some("1002:0001@0000:03:00.0"));
        two.set_selected(0);
        assert_eq!(config.borrow().gpu, None);

        // Two of one model are told apart by their address, and a chosen card
        // that is not there stays chosen.
        config.borrow_mut().gpu = Some("10de:0001@0000:09:00.0".into());
        let twins = row();
        let second = card(0x1002, Kind::Discrete, "RX", "0000:04:00.0");
        offer_cards(&twins, &[amd, second], &config, &path);
        assert_eq!(
            entries(&twins),
            ["Automatic", "RX (0000:03:00.0)", "RX (0000:04:00.0)", "Your chosen card (not found)"]
        );
        assert_eq!((twins.selected(), config.borrow().gpu.as_deref()), (3, Some("10de:0001@0000:09:00.0")));
    }
}

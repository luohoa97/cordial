//! The General page.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::{AppearanceScheme, LauncherLayout, ShellConfig, ThrottleWhen};
use cordial_shell::i18n::{fill, noop, tr};

use super::{detail, next_launch, persist, save_combo, save_switch, translated, NEXT_LAUNCH};

// The labels of `TitleBar::LABELS`, which are in a crate without translations.
const _: [&str; 3] = [noop("Default"), noop("Compact"), noop("Hidden")];

/// Without a played game Sidebar and Backdrop fall back to Shelf
/// (`landing::others::at`), so choosing one would look like a dead setting.
fn layout_subtitle(profile_dir: Option<&Path>) -> &'static str {
    let games = profile_dir.and_then(|dir| cordial_shell::play_history::load(dir).ok());
    if games.is_some_and(|games| !games.is_empty()) {
        noop("How the launcher's window is arranged. A small window always has one column.")
    } else {
        noop("Sidebar and Backdrop look like Shelf until you have played a game on this profile.")
    }
}

/// Has the launcher behind Settings take up its new look now.
fn refresh_launcher(row: &impl IsA<gtk::Widget>) {
    // Refused only where Settings is shown without a launcher, as tests do.
    let _ = row.activate_action("win.refresh-launcher", None);
}

/// "Appearance": the launcher's look and the game window's title bar.
fn appearance_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    // No group description: the one thing a user can act on, that System tracks
    // the desktop, is on the row below.
    let group = adw::PreferencesGroup::builder().title(tr("Appearance")).build();

    // Order has to match AppearanceScheme::index/from_index.
    let model = translated(&[noop("Light"), noop("Dark"), noop("System")]);
    let row = adw::ComboRow::builder()
        .name("appearance")
        .title(tr("Theme"))
        .subtitle(tr("System follows the desktop."))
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
        .title(tr("Launcher layout"))
        .subtitle(tr(layout_subtitle(cordial_shell::profile::dir(&config.borrow().profile).ok().as_deref())))
        .model(&translated(&names))
        .selected(LauncherLayout::ALL.iter().position(|(which, _)| *which == chosen).unwrap_or(0) as u32)
        .build();
    layout.add_suffix(&detail(&tr("Shelf: the logo, with the games you played along the bottom.\n\n\
         Sidebar: your games in a list, and the one you choose large. Play joins that game.\n\n\
         Backdrop: the last game you played fills the window. Play joins it again.\n\n\
         Player card: your character and your time played, beside your games.\n\n\
         In Sidebar and Backdrop, Home opens Roblox without a game.")));
    save_combo(&layout, config, config_path, |c, i| {
        if let Some((which, _)) = LauncherLayout::ALL.get(i as usize) {
            c.launcher_layout = *which;
        }
    });
    // After the save above, which the launcher reads.
    layout.connect_selected_notify(refresh_launcher);
    group.add(&layout);

    let logo = adw::SwitchRow::builder()
        .name("logo_3d")
        .title(tr("3D logo"))
        .subtitle(tr("The launcher's logo is solid, and your Roblox character sits on it."))
        .active(config.borrow().logo_3d)
        .build();
    logo.add_suffix(&detail(
        &tr("Needs a signed-in profile. The launcher asks Roblox for your character with your saved login and keeps a copy.\n\n\
         The logo stays flat on a slow graphics card, in power saver mode, and when your desktop's animations are \
         off.\n\n\
         On Frostbite days (21 to 25 December and 1 April) it has winter colours and snow, and your character \
         rides in a sleigh on it.\n\n\
         In the other launcher layouts your character stands beside your games. Without 3D they have Roblox's \
         picture of it."),
    ));
    save_switch(&logo, config, config_path, |c, on| c.logo_3d = on);
    logo.connect_active_notify(refresh_launcher);
    group.add(&logo);
    group.add(&title_bar_row(config, config_path));
    group
}

/// Named choices avoid clipped controls from arbitrary pixel heights.
/// Hidden removes chrome without asking the compositor for fullscreen.
fn title_bar_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    // Order has to match TitleBar::index/from_index.
    let bar_model = translated(crate::shell_config::TitleBar::LABELS);
    let bar_row = adw::ComboRow::builder()
        .name("title_bar")
        .title(tr("Title bar"))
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
    bar_row.set_subtitle(&tr("Hidden removes the title bar without fullscreen."));
    bar_row.add_suffix(&detail(
        &tr("Hidden also removes the window controls. Use your desktop's window shortcuts to move or close the game. Where your desktop draws the title bar, as KDE Plasma does, Compact is the same as Default."),
    ));
    bar_row
}

/// "Session": what Cordial does with the running client.
fn session_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(tr("Session")).build();

    let close_on_leave = adw::SwitchRow::builder()
        .name("close_on_leave")
        .title(tr("Quit when you leave a game"))
        // The obvious worry is that it fires on a network blip; returning home
        // and disconnecting are different engine log lines.
        .subtitle(tr("Closes Roblox when you go back to its home screen. Being disconnected does not count."))
        .active(config.borrow().close_on_leave)
        .build();
    save_switch(&close_on_leave, config, config_path, |c, on| c.close_on_leave = on);
    group.add(&close_on_leave);
    group.add(&throttle_row(config, config_path));
    group.add(&gamemode_row(config, config_path));

    group
}

/// "Advanced": a wrapper program and extra environment variables (issue #259),
/// for every runtime (ADR-071), and the reported device. Not folded into one
/// row, because the dialog's search does not look inside one. Text is saved on Enter or apply, and only when
/// `launch_wrapper` accepts it, so the file never holds what Play would refuse.
fn advanced_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(tr("Advanced")).build();
    let wrapper = adw::EntryRow::builder()
        .name("launch_wrapper")
        .title(tr("Launch wrapper, for example prime-run or gamemoderun"))
        .text(config.borrow().launch_wrapper.as_str())
        .show_apply_button(true)
        .build();
    let env = adw::EntryRow::builder()
        .name("launch_env")
        .title(tr("Environment variables, NAME=value separated by spaces"))
        .text(config.borrow().launch_env.as_str())
        .show_apply_button(true)
        .build();
    group.add(&wrapper);
    group.add(&env);
    group.add(&device_row(&config, &config_path));

    // What Play would start with the text as it is now, or why it would refuse.
    // GameMode is already requested by the client itself, so it needs no wrapper.
    let describe = |wrapper_text: &str, env_text: &str| -> Result<String, String> {
        let extras = crate::launch_wrapper::resolve(&ShellConfig {
            launch_wrapper: wrapper_text.to_string(),
            launch_env: env_text.to_string(),
            ..ShellConfig::default()
        })?;
        let vars: String = extras.env.iter().map(|(k, _)| format!("{k}=… ")).collect();
        let command = format!("{vars}{}cordial-run …", extras.prefix());
        Ok(format!("{} {}", fill(&tr("Will run: {command}"), &[("command", &command)]), tr(NEXT_LAUNCH)))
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

fn throttle_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    // Order has to match ThrottleWhen::index/from_index.
    let throttle_model = translated(&[noop("When hidden"), noop("When not focused"), noop("Never")]);
    let throttle = adw::ComboRow::builder()
        .name("throttle")
        .title(tr("Slow down in the background"))
        .subtitle(tr("Saves power. A slowed game draws about one frame a second."))
        .model(&throttle_model)
        .selected(config.borrow().throttle.index())
        .build();
    // The part a reader would get wrong: Roblox is told about lost focus
    // whichever option is chosen, "Never" included.
    throttle.add_suffix(&detail(&tr(
        "Hidden means minimised, on another workspace or fully covered.\n\nRoblox is told when the window \
         loses focus with every choice, Never included, so a game can still react to that.",
    )));
    save_combo(&throttle, config, config_path, |c, i| c.throttle = ThrottleWhen::from_index(i));
    throttle
}

/// Asks gamemoded for performance, and greys itself where there is none to ask.
fn gamemode_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .name("gamemode")
        .title(tr("Feral GameMode"))
        .subtitle(tr("Asks for full CPU speed while Roblox runs."))
        .active(config.borrow().gamemode)
        .build();
    {
        let (config, config_path) = (config.clone(), config_path.clone());
        row.connect_active_notify(move |row| {
            // `no_gamemode` turns it off to read as off, which is nobody's choice.
            if row.is_sensitive() {
                config.borrow_mut().gamemode = row.is_active();
                persist(&config, &config_path);
            }
        });
    }
    // Off the GTK thread: it asks the session bus. One it cannot tell about is
    // left usable.
    let probed = row.clone();
    glib::spawn_future_local(async move {
        let installed = gtk::gio::spawn_blocking(cordial_shell::doctor::gamemode_installed).await;
        if installed.ok().flatten() == Some(false) {
            no_gamemode(&probed);
        }
    });
    row
}

fn no_gamemode(row: &adw::SwitchRow) {
    row.set_sensitive(false);
    row.set_active(false);
    row.set_subtitle(&format!(
        "{}\n{}",
        tr("Not available: GameMode is not installed."),
        crate::launch::gamemode_install_hint()
    ));
}

/// "Input and sound".
fn input_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(tr("Input and sound")).build();
    group.add(&raw_mouse_row(config, config_path));
    group.add(&gamepad_row(config, config_path));
    group.add(&touchscreen_row(config, config_path));
    group.add(&sound_delay_row(config, config_path));
    group
}

/// The camera only: an unlocked cursor gets an absolute position the compositor
/// already accelerated, so there is no "no acceleration at all" to offer.
fn raw_mouse_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    use crate::shell_config::PointerAcceleration;
    let raw = adw::SwitchRow::builder()
        .name("pointer_acceleration")
        .title(tr("Raw mouse input"))
        .subtitle(tr("Turns the camera without your desktop's mouse acceleration and speed."))
        .active(config.borrow().pointer_acceleration == PointerAcceleration::UnlockedCursor)
        .build();
    raw.add_suffix(&detail(&tr(
        "Cordial adds no acceleration of its own. Off, the camera follows your desktop's mouse \
         settings.\n\nThe cursor follows them either way. To have no acceleration there, turn it \
         off in your desktop's mouse settings.",
    )));
    save_switch(&raw, config, config_path, |c, on| {
        c.pointer_acceleration = if on { PointerAcceleration::UnlockedCursor } else { PointerAcceleration::Always }
    });
    raw
}

fn gamepad_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    let gamepad = adw::SwitchRow::builder()
        .name("gamepad")
        .title(tr("Controllers"))
        // Which integer selects any other brand of glyph is unestablished
        // (Sober #584, #1810).
        .subtitle(tr("Use connected controllers. Games show PlayStation or Xbox button prompts."))
        .active(config.borrow().gamepad)
        .build();
    gamepad.add_suffix(&detail(&tr(
        "PlayStation controllers get PlayStation prompts and all others get Xbox ones. On a \
         Switch controller, go by the button's position and not its letter.\n\nTurn this off if \
         something that is not a controller is taken for one.",
    )));
    save_switch(&gamepad, config, config_path, |c, on| c.gamepad = on);
    gamepad
}

fn sound_delay_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    use crate::shell_config::SoundDelay;
    let current = config.borrow().sound_delay;
    let row = adw::ComboRow::builder()
        .name("sound_delay")
        .title(tr("Audio latency"))
        .subtitle(tr("Low and Lowest make sounds arrive sooner, but may crackle on a slower PC."))
        .model(&translated(&SoundDelay::ALL.map(|(_, label)| label)))
        .selected(SoundDelay::ALL.iter().position(|(choice, _)| *choice == current).unwrap_or(0) as u32)
        .build();
    next_launch(&row);
    row.add_suffix(&detail(&tr("Normal leaves it to your sound server. Low and Lowest ask it for shorter blocks of \
         sound. If sound crackles, go back to Normal.\n\nYour sound server has the last word: \
         if it is set up with a longer minimum, every choice sounds the same.")));
    save_combo(&row, config, config_path, |c, i| c.sound_delay = SoundDelay::ALL[i as usize].0);
    row
}

fn device_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    // Order has to match GraphicsOptimization::index/from_index.
    let device_model = translated(&[noop("Roblox app"), noop("Windows PC"), noop("Android tablet")]);
    let device = adw::ComboRow::builder()
        .name("graphics_optimization_mode")
        .title(tr("Reported device"))
        // Must not suggest that a different identity makes Roblox draw less:
        // nothing has shown that (`native/init_params.cpp`'s `device_identity`).
        .subtitle(tr("What Cordial tells Roblox it is running on."))
        .model(&device_model)
        .selected(config.borrow().graphics_optimization_mode.index())
        .build();
    next_launch(&device);
    device.add_suffix(&detail(&tr("Android tablet claims a mobile screen, and has been reported to break some \
         features.\n\nNone of these has been measured to change the frame rate.")));
    save_combo(&device, config, config_path, |c, i| {
        c.graphics_optimization_mode = crate::shell_config::GraphicsOptimization::from_index(i)
    });
    device
}

/// What the open game declared in `settings.get` (ADR-044,
/// ADR-055), not the shell's table. Hidden when nothing runs and refreshed
/// while open.
fn add_running_group(page: &adw::PreferencesPage) {
    let game = adw::ExpanderRow::builder().title(tr("Game running")).build();
    // A "live" dot, in the theme's success colour.
    let dot = gtk::Image::builder().icon_name("media-record-symbolic").css_classes(["success"]).build();
    game.add_prefix(&dot);
    // `.property` is libadwaita's small heading over a value.
    let lists = [noop("Applies now"), noop("Applies at next launch"), noop("Not used by this runtime")].map(|title| {
        let row = adw::ActionRow::builder().title(tr(title)).css_classes(["property"]).build();
        game.add_row(&row);
        row
    });
    let group = adw::PreferencesGroup::builder().visible(false).build();
    group.add(&game);
    page.add(&group);
    let refresh = {
        let group = group.downgrade();
        move || {
            let Some(group) = group.upgrade() else { return glib::ControlFlow::Break };
            let running = crate::live_settings::running_summary();
            group.set_visible(running.is_some());
            if let Some(r) = running {
                game.set_subtitle(&glib::markup_escape_text(&r.notice.unwrap_or(r.version)));
                for (row, names) in lists.iter().zip([r.now, r.later, r.unused]) {
                    row.set_visible(names.is_some());
                    row.set_subtitle(&glib::markup_escape_text(&names.unwrap_or_default()));
                }
            }
            glib::ControlFlow::Continue
        }
    };
    refresh();
    glib::timeout_add_seconds_local(2, refresh);
}

fn touchscreen_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    use crate::shell_config::Touchscreen;
    let current = config.borrow().touchscreen;
    let row = adw::ComboRow::builder()
        .name("touchscreen")
        .title(tr("Touchscreen"))
        .subtitle(tr("Whether games are told there is one. Automatic says no beside a keyboard and mouse."))
        .model(&translated(&Touchscreen::ALL.map(|(_, label)| label)))
        .selected(Touchscreen::ALL.iter().position(|(choice, _)| *choice == current).unwrap_or(0) as u32)
        .build();
    next_launch(&row);
    row.add_suffix(&detail(&tr("Some games show their phone layout when they know there is a touchscreen, even \
         while you play with a keyboard and mouse. Others need to know, or they show no \
         thumbstick when you play with your fingers.\n\nChoose Always to play by touch on a \
         laptop. Taps reach the game with every choice.")));
    save_combo(&row, config, config_path, |c, i| c.touchscreen = Touchscreen::ALL[i as usize].0);
    row
}

/// The daily usage count (ADR-100) and log reports (ADR-101), last on the page.
fn usage_count_group(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let counted = crate::usage::counted_here();
    let row = adw::SwitchRow::builder()
        .name("usage_count")
        .title(tr("Anonymous usage count"))
        .subtitle(tr("One message a day, to count Cordial's users."))
        .active(counted && config.borrow().usage_count)
        .build();
    if counted {
        row.add_suffix(&detail(&tr(
            "Sends Cordial's version and basic system details to Aptabase, which also sees your region. Never your \
             account or games.",
        )));
        save_switch(&row, config, config_path, |config, on| config.usage_count = on);
    } else {
        row.set_sensitive(false);
        row.set_subtitle(&tr("Never sent here: this copy runs from a checkout, or DO_NOT_TRACK is set."));
    }
    group.add(&row);

    group.add(&send_logs_row(config, config_path));
    group
}

/// The switch for log reports (ADR-101), here and on the crash page. Turning it
/// on makes the session it is turned on in the first one sent, crash and all.
pub(crate) fn send_logs_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    let counted = crate::usage::counted_here();
    let row = adw::SwitchRow::builder()
        .name("send_logs")
        .title(tr("Send crash and performance reports"))
        .subtitle(tr("Helps find and fix crashes and slowdowns."))
        .active(counted && config.borrow().send_logs)
        .build();
    if counted {
        row.add_suffix(&detail(&tr(
            "At most 11 short reports a day go to Aptabase when Cordial starts: crashes, freezes, failed starts, \
             warnings, performance, and your system and graphics card. Your account, the games you play and what you type are \
             left out.\n\nA copy of the last \
             report is kept in Cordial's state folder as last-log-report.txt.",
        )));
        save_switch(&row, config, config_path, |config, on| {
            config.send_logs = on;
            crate::log_report::note(on);
        });
    } else {
        row.set_sensitive(false);
        row.set_subtitle(&tr("Never sent here: this copy runs from a checkout, or DO_NOT_TRACK is set."));
    }
    row
}

/// "General": what most people come to change, with the rest folded away last.
pub(super) fn build_general_page(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr("General"))
        .name("general")
        .icon_name("preferences-other-symbolic")
        .build();
    add_running_group(&page);

    page.add(&appearance_group(&config, &config_path));
    page.add(&input_group(&config, &config_path));
    page.add(&session_group(&config, &config_path));
    page.add(&advanced_group(config.clone(), config_path.clone()));
    page.add(&usage_count_group(&config, &config_path));
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_row_says_when_a_layout_would_look_like_shelf() {
        let dir = tempfile::tempdir().unwrap();
        assert!(layout_subtitle(None).contains("look like Shelf"));
        assert!(layout_subtitle(Some(dir.path())).contains("look like Shelf"));
        let game = r#"[{"universe": 1, "place": 2, "name": "A", "creator": "B", "last_played": 3, "seconds": 4}]"#;
        std::fs::write(cordial_shell::play_history::path_in(dir.path()), game).unwrap();
        assert!(!layout_subtitle(Some(dir.path())).contains("look like Shelf"));
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn a_greyed_gamemode_row_reads_off_and_saves_nothing() {
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = Rc::new(dir.path().join("shell.json"));
        let config = Rc::new(RefCell::new(ShellConfig { gamemode: true, ..ShellConfig::default() }));

        let row = gamemode_row(&config, &path);
        assert!(row.is_active());
        no_gamemode(&row);
        assert!(!row.is_active() && !row.is_sensitive());
        assert!(config.borrow().gamemode, "what the owner chose is kept");
        assert!(!path.exists(), "greying wrote shell.json");
        assert!(row.subtitle().unwrap().starts_with("Not available"));
    }
}

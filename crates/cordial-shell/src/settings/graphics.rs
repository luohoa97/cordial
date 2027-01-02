//! The Graphics page: how the game is drawn, and what is drawn over it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::ShellConfig;
use cordial_shell::gpu;
use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::vulkan_probe::{self, Device, Kind};

use super::{detail, next_launch, save_combo, save_switch, translated};

/// "Graphics". No resolution or monitor rows: `CORDIAL_MONITOR` and
/// `CORDIAL_FULLSCREEN` are read only by the X11 backend.
pub(super) fn build_graphics_page(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr("Graphics"))
        .name("graphics")
        .icon_name("video-display-symbolic")
        .build();
    page.add(&super::restart_card());

    // No group title, which would only repeat the page's.
    let group = adw::PreferencesGroup::new();
    let greyed = {
        let config = config.clone();
        move || crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary")
    };
    group.add(&super::frame_rate::build_row(cordial_shell::profile::dir(&config.borrow().profile).ok(), greyed));
    group.add(&frame_spacing_row(&config, &config_path));
    group.add(&render_scale_row(&config, &config_path));
    group.add(&present_mode_row(&config, &config_path));
    group.add(&renderer_row(&config, &config_path));
    group.add(&gpu_row(&config, &config_path));
    page.add(&group);

    let overlays = adw::PreferencesGroup::builder().title(tr("Overlays")).build();
    overlays.add(&mangohud_row(&config, &config_path));
    overlays.add(&vkbasalt_row(&config, &config_path));
    page.add(&overlays);
    page
}

fn frame_spacing_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .name("frame_spacing")
        .title(tr("Smooth Frames (frame spacing)"))
        .subtitle(tr("Evens out frames. Can add about 2 ms of input delay at 60 fps."))
        .active(config.borrow().frame_spacing)
        .build();
    next_launch(&row);
    save_switch(&row, config, config_path, |c, on| c.frame_spacing = on);
    row
}

fn render_scale_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    let scales = crate::shell_config::RENDER_SCALES;
    let labels = scales.map(|percent| format!("{percent}%"));
    let render_scale = adw::ComboRow::builder()
        .name("render_scale")
        .title(tr("Render scale"))
        .subtitle(tr("Lower is faster, higher is sharper."))
        .model(&gtk::StringList::new(&labels.each_ref().map(String::as_str)))
        .selected(scales.iter().position(|p| *p == config.borrow().render_scale).unwrap_or(2) as u32)
        .build();
    render_scale.set_subtitle_lines(2);
    next_launch(&render_scale);
    render_scale.add_suffix(&detail(&tr(
        "100% draws the game at your screen's own resolution. 50% draws a quarter of the \
         pixels and 200% four times as many, which needs a fast graphics card and a lot of \
         its memory. Buttons and text keep their size.\n\nOnce this and your screen's scale \
         multiply to 200% or more, Roblox draws the 3D world with 80% of the pixels.\n\n\
         This works on Wayland. On X11 it does nothing.",
    )));
    save_combo(&render_scale, config, config_path, move |c, i| c.render_scale = scales[i as usize]);
    render_scale
}

fn present_mode_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    // Order has to match PresentMode::index/from_index. Automatic is the one
    // state in which a plugin's `CordialPresentMode` counts (ADR-020). Keep
    // labels short or the row ellipsises them.
    let present_model = translated(&[noop("Automatic"), noop("FIFO (saves power)"), noop("Immediate (can tear)")]);
    let present = adw::ComboRow::builder()
        .name("present_mode")
        .title(tr("Frame pacing"))
        // What changing it costs; mechanics are in `shell_config::PresentMode`.
        .subtitle(tr("Automatic keeps the mouse responsive. FIFO can feel floatier."))
        .model(&present_model)
        .selected(config.borrow().present_mode.index())
        .build();
    next_launch(&present);
    save_combo(&present, config, config_path, |c, i| c.present_mode = crate::shell_config::PresentMode::from_index(i));
    present
}

fn renderer_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    // The backend is decided by whether Cordial offers a Vulkan loader, which
    // `libroblox.so` `dlopen`s; `FStringDebugGraphicsPreferredBackend` changes
    // nothing. So this writes `shell.json` and `launch.rs` passes
    // `CORDIAL_GRAPHICS` (`cordial_runtime::graphics`).
    let model = translated(&[noop("Automatic"), "Vulkan", "OpenGL ES"]);
    let selected = match config.borrow().graphics.as_str() {
        "vulkan" => 1,
        "gles" => 2,
        _ => 0,
    };
    let row = adw::ComboRow::builder()
        .name("graphics")
        .title(tr("Renderer"))
        // Per-option mechanics are in `cordial_runtime::graphics`; the user needs
        // to know which to leave it on.
        .subtitle(tr("Automatic lets Roblox choose."))
        .model(&model)
        .selected(selected)
        .build();
    next_launch(&row);

    save_combo(&row, config, config_path, |c, i| {
        let value = match i {
            1 => "vulkan",
            2 => "gles",
            _ => "automatic",
        };
        c.graphics = value.to_string();
    });
    row
}

/// "Graphics card" (#536, ADR-093). Hidden until the machine turns out to have
/// more than one. Their names come from Vulkan, asked off the GTK thread because
/// starting it can wake a sleeping card, and only where sysfs lists a second one.
fn gpu_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .name("gpu")
        .title(tr("Graphics card"))
        .subtitle(tr("Automatic leaves it to your system."))
        .visible(false)
        .build();
    next_launch(&row);
    row.add_suffix(&detail(&tr(
        "Roblox is shown only the card you choose. A variable you set yourself, such as DRI_PRIME or \
         __NV_PRIME_RENDER_OFFLOAD, wins over this. If the card is gone, Automatic is used.\n\nVR uses \
         the card your headset's software picks.",
    )));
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
    let mut names = vec![tr("Automatic")];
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
                names.push(tr("Your chosen card (not found)"));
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

fn mangohud_row(config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) -> adw::SwitchRow {
    let layer = crate::launch::mangohud_layer();
    let mangohud = adw::SwitchRow::builder()
        .name("mangohud")
        .title(tr("MangoHUD overlay"))
        .subtitle(match &layer {
            Some(_) => tr("Frame rate, frame times and CPU/GPU load, drawn over the game."),
            // The dead switch names its reason and fix, in the subtitle because
            // a `detail` button in an insensitive row cannot be pressed. Keep
            // the hint short (`launch::mangohud_install_hint`).
            None => format!(
                "{}\n{}",
                tr("Not available: MangoHUD's Vulkan layer is not installed."),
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
        mangohud.add_suffix(&detail(&fill(
            &tr("Drawn by MangoHUD's Vulkan layer, which this machine has at\n{path}\n\nWhat the \
                 overlay shows and where it sits is MangoHUD's own configuration, not \
                 Cordial's."),
            &[("path", &path.display())],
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
        .title(tr("Shaders (vkBasalt)"))
        .subtitle(match &vkbasalt_layer {
            Some(_) => tr("Sharpening and anti-aliasing, drawn over the game by vkBasalt's Vulkan layer."),
            // Same reason the MangoHUD row below states its own dead-switch
            // wording inline rather than in a `detail` popover: a button
            // inside an insensitive row cannot be pressed.
            None => format!(
                "{}\n{}",
                tr("Not available: vkBasalt's Vulkan layer is not installed."),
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
            Ok(p) => fill(
                &tr("Its own settings live at\n{path}\nwritten the first time this switch is turned on, \
                     and never overwritten once it exists."),
                &[("path", &p.display())],
            ),
            Err(e) => fill(&tr("Its config could not be located: {why}"), &[("why", &e)]),
        };
        vkbasalt.add_suffix(&detail(&fill(
            &tr("Drawn by vkBasalt's Vulkan layer, which this machine has at\n{path}\n\n{settings}\n\nThe \
                 effects, sharpening strength and toggle key are vkBasalt's own configuration, \
                 not Cordial's."),
            &[("path", &path.display()), ("settings", &config_note)],
        )));
    }
    save_switch(&vkbasalt, config, config_path, |c, on| c.vkbasalt = on);
    vkbasalt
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

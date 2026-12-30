//! Getting plugins, on the Plugins page: from a file or a marketplace, and the consent asked on the way in.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use cordial_plugins::consent;
use cordial_plugins::enablement;
use cordial_plugins::grants;
use cordial_plugins::manifest::{self, Plugin};
use cordial_plugins::marketplace;
use cordial_plugins::registry::Entry;
use cordial_plugins::resolve;
use cordial_plugins::sign;
use cordial_plugins::source::LocalFileSource;
use cordial_plugins::unpack;

use crate::settings::{choose_file, detail, persist, suffix_button};
use crate::shell_config::ShellConfig;

use super::{build_plugin_row, display_name, govern, Tier};

/// "Install a plugin": a `.tar.zst` from disk, unpacked as hardened as an index
/// install (ADR-014). `parent` is a `GtkWindow` for the file dialog; the rows
/// need the `AdwPreferencesDialog`, which is not one.
fn build_install_group(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    root: &Path,
    profile_dir: Option<PathBuf>,
    installed_group: &adw::PreferencesGroup,
) -> adw::PreferencesGroup {
    let row_dialog = dialog.clone();
    let group = adw::PreferencesGroup::builder()
        .title("Install from a file")
        .description("Installing a plugin does not allow it to do anything. You choose that afterwards.")
        .build();

    // Its subtitle names files, plugins and errors.
    let row = adw::ActionRow::builder().title("Plugin archive (.tar.zst)").use_markup(false).build();
    let button = suffix_button(&row, "Choose file…");

    let window = parent.as_ref().clone();
    let root = root.to_path_buf();
    let installed_group = installed_group.clone();
    let row_for_status = row.clone();
    button.connect_clicked(move |_| {
        let picker_window = window.clone();
        let window = window.clone();
        let root = root.clone();
        let profile_dir = profile_dir.clone();
        let installed_group = installed_group.clone();
        let row = row_for_status.clone();
        let row_dialog = row_dialog.clone();
        choose_file(&picker_window, "Choose a plugin archive (.tar.zst)", false, move |path| {
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    row.set_subtitle(&format!("Could not read {}: {e}", path.display()));
                    return;
                }
            };
            match unpack::install_local(&bytes, &root) {
                Ok((plugin, _dir)) => {
                    // ADR-021: a plugin with nothing to run and nothing to
                    // reach installs without a prompt, or prompts stop meaning
                    // anything.
                    match consent::verdict(&plugin) {
                        consent::Verdict::Silent => {
                            row.set_subtitle(&format!(
                                "Installed {}. It contains no code and asks for no permissions.",
                                display_name(&plugin)
                            ));
                        }
                        consent::Verdict::Ask(prompt) => {
                            let dialog = adw::AlertDialog::builder()
                                .heading(prompt.heading())
                                .body(consent_body(&prompt))
                                .build();
                            dialog.add_response("skip", "Not now");
                            dialog.add_response("allow", "Allow");
                            dialog.set_response_appearance("allow", adw::ResponseAppearance::Suggested);
                            // The safe answer is default and close action, so
                            // Escape grants nothing (ADR-003).
                            dialog.set_default_response(Some("skip"));
                            dialog.set_close_response("skip");

                            let profile_for_dialog = profile_dir.clone();
                            let id = plugin.manifest.id.clone();
                            let requested: Vec<_> = plugin.requested.iter().copied().collect();
                            let row_for_dialog = row.clone();
                            let name = display_name(&plugin);
                            dialog.connect_response(None, move |_, response| {
                                if response == "allow" {
                                    if let Some(profile_dir) = profile_for_dialog.as_ref() {
                                        let path = grants::path_in(profile_dir);
                                        for cap in &requested {
                                            if let Err(e) = grants::set(&path, &id, *cap, true) {
                                                tracing::warn!(
                                                    target: "plugins",
                                                    "could not record {id}'s {} grant: {e}",
                                                    cap.name()
                                                );
                                            }
                                        }
                                    }
                                    row_for_dialog.set_subtitle(&format!(
                                        "Installed {name} and allowed what it asked for. It is \
                                         switched off until you turn it on."
                                    ));
                                } else {
                                    row_for_dialog.set_subtitle(&format!(
                                        "Installed {name}. It was allowed nothing; choose what \
                                         it may do on the Plugins page."
                                    ));
                                }
                            });
                            dialog.present(Some(&window));
                        }
                    }
                    park_new_plugin_disabled(profile_dir.as_ref(), &plugin);
                    let new_row = build_plugin_row(
                        &row_dialog,
                        &plugin,
                        profile_dir.as_ref(),
                        &root,
                        &installed_group,
                        Tier::User,
                        None,
                    );
                    installed_group.add(&new_row);
                }
                Err(e) => row.set_subtitle(&format!("Could not install {}: {e}", path.display())),
            }
        });
    });

    group.add(&row);
    group
}

/// The confirmation text for a marketplace install: every step, dependencies
/// included, and what each would be granted. The plan is resolved again after
/// the user agrees (ADR-014), not held across the modal dialog.
fn plan_confirmation_text(plan: &resolve::Plan<'_>) -> String {
    let mut out = String::new();
    for step in &plan.steps {
        out.push_str(&format!("{} {}\n", step.id, step.version));
        if step.capabilities.is_empty() {
            out.push_str("    Asks for no permissions.\n");
        }
        // Sentences (`Capability::consequence`), not wire names, which
        // everybody answers yes to (ADR-021).
        for cap in &step.capabilities {
            out.push_str("    • ");
            out.push_str(cap.consequence());
            out.push('\n');
        }
        if let Some(ways) = consent::outbound(step.capabilities.iter().copied()) {
            out.push_str("    ");
            out.push_str(&ways);
            out.push('\n');
        }
        out.push('\n');
    }
    format!(
        "Installing this grants each plugin below exactly what is listed, in this profile only. \
         Nothing is granted anywhere else, and nothing is granted at all if you cancel. Anything \
         new with code in it starts switched off.\n\n{}",
        out.trim_end()
    )
}

/// The install prompt's body: what the plugin will be able to do and that it
/// starts switched off. Pure, to be testable.
fn consent_body(prompt: &consent::Prompt) -> String {
    let mut out = String::new();
    for effect in &prompt.effects {
        out.push_str("• ");
        out.push_str(effect.description);
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    if let Some(ways) = prompt.outbound() {
        out.push_str(&ways);
        out.push_str("\n\n");
    }
    out.push_str(prompt.footer());
    out
}

/// A freshly installed plugin with code starts switched off: consent and
/// enablement are two acts, and absence means enabled. Data-only plugins have
/// nothing to start and stay on.
fn park_new_plugin_disabled(profile_dir: Option<&PathBuf>, plugin: &Plugin) {
    if !consent::starts_disabled(plugin) {
        return;
    }
    let Some(profile_dir) = profile_dir else { return };
    if let Err(e) = enablement::set_enabled(profile_dir, &plugin.manifest.id, false) {
        tracing::warn!(target: "plugins", "could not park {} as disabled: {e}", plugin.manifest.id);
    }
}

/// Run `install`, which unpacks `ids` into `root`, with the new ones switched off
/// from before they are there: a running client starts whatever it finds switched
/// on, and an install that fails later may have unpacked some. A plugin that was
/// there already is only being updated and stays as it is. So does a new one with
/// no code.
fn install_switched_off<T, E: std::fmt::Display>(
    profile_dir: &Path,
    root: &Path,
    ids: &[&str],
    install: impl FnOnce() -> Result<T, E>,
) -> Result<T, String> {
    let there: Vec<String> = manifest::discover(root).into_iter().map(|p| p.manifest.id).collect();
    let is_new = |id: &str| !there.iter().any(|t| t == id) && enablement::is_enabled(profile_dir, id);
    let parked: Vec<&str> = ids.iter().copied().filter(|id| is_new(id)).collect();
    for id in &parked {
        enablement::set_enabled(profile_dir, id, false).map_err(|e| format!("could not switch {id} off: {e}"))?;
    }
    let done = install();
    let unpacked = manifest::discover(root);
    for id in parked {
        if unpacked.iter().any(|p| p.manifest.id == id && consent::starts_disabled(p)) {
            continue;
        }
        if let Err(e) = enablement::set_enabled(profile_dir, id, true) {
            tracing::warn!(target: "plugins", "{id} stays switched off: {e}");
        }
    }
    done.map_err(|e| e.to_string())
}

/// One marketplace entry with its Install button: resolve, show the plan, grant
/// what was shown, fetch and unpack (ADR-014). The source is rebuilt inside the
/// click handler, to avoid carrying a borrow of the index into the callback.
// The row needs each of these, and no existing struct groups them.
#[allow(clippy::too_many_arguments)]
fn build_marketplace_entry_row(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    opened: &Rc<marketplace::Opened>,
    entry: &Entry,
    index_dir: &Path,
    root: &Path,
    profile_dir: Option<&PathBuf>,
    installed_group: &adw::PreferencesGroup,
) -> adw::ActionRow {
    let row_dialog = dialog.clone();
    let title = if entry.name.is_empty() { entry.id.clone() } else { entry.name.clone() };
    let requests = if entry.capabilities.is_empty() {
        "Requests no capabilities".to_string()
    } else {
        format!("Requests: {}", entry.capabilities.iter().map(|c| c.name()).collect::<Vec<_>>().join(", "))
    };
    let deps = if entry.dependencies.is_empty() {
        String::new()
    } else {
        format!("\nDepends on: {}", entry.dependencies.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", "))
    };
    let row = adw::ActionRow::builder()
        .title(format!("{title} {}", entry.version))
        .subtitle(format!("{requests}{deps}"))
        // The title is the registry's, and errors are written under it.
        .use_markup(false)
        .build();

    let install = suffix_button(&row, "Install");

    if !opened.verified {
        // The refusal `marketplace::install` itself makes, said up front
        // rather than only after a click: a button that looks live and then
        // reports a refusal is the small lie AGENTS.md keeps finding here.
        install.set_sensitive(false);
        install
            .set_tooltip_text(Some("Refused: this index's signature has not been checked against a configured key."));
        return row;
    }
    let Some(profile_dir) = profile_dir.cloned() else {
        install.set_sensitive(false);
        install.set_tooltip_text(Some("No profile to grant against."));
        return row;
    };

    let window = parent.as_ref().clone();
    let opened = opened.clone();
    let entry_id = entry.id.clone();
    let entry_version = entry.version.clone();
    let index_dir = index_dir.to_path_buf();
    let root = root.to_path_buf();
    let installed_group = installed_group.clone();
    let row_for_status = row.clone();
    install.connect_clicked(move |button| {
        // Exactly the version on the row, as `^` could choose a newer one that
        // was not shown.
        let wanted = vec![manifest::Dependency::new(&entry_id, &format!("={entry_version}")).unwrap()];

        let body = match resolve::resolve(&opened.index, &wanted) {
            Ok(plan) => plan_confirmation_text(&plan),
            Err(e) => {
                row_for_status.set_subtitle(&format!("Cannot resolve: {e}"));
                return;
            }
        };

        let dialog =
            adw::AlertDialog::builder().heading(format!("Install {entry_id} {entry_version}?")).body(body).build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("install", "Install and approve");
        dialog.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let opened = opened.clone();
        let wanted = wanted.clone();
        let entry_id = entry_id.clone();
        let index_dir = index_dir.clone();
        let root = root.clone();
        let profile_dir = profile_dir.clone();
        let installed_group = installed_group.clone();
        let window = window.clone();
        let row_for_status = row_for_status.clone();
        let button = button.clone();
        let row_dialog = row_dialog.clone();
        // The closure consumes its copy, and `present` below still needs one.
        let present_parent = window.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "install" {
                // Resolved again now that the user agreed; see
                // `plan_confirmation_text`.
                match resolve::resolve(&opened.index, &wanted) {
                    Ok(plan) => {
                        let grants_path = grants::path_in(&profile_dir);
                        for step in &plan.steps {
                            for cap in &step.capabilities {
                                if let Err(e) = grants::set(&grants_path, &step.id, *cap, true) {
                                    tracing::warn!(
                                        target: "plugins",
                                        "could not record {}'s {} grant: {e}",
                                        step.id,
                                        cap.name()
                                    );
                                }
                            }
                        }
                        let granted = grants::load(&grants_path);
                        let source = LocalFileSource::new(&index_dir);
                        let ids: Vec<&str> = plan.steps.iter().map(|step| step.id.as_str()).collect();
                        let installed = install_switched_off(&profile_dir, &root, &ids, || {
                            marketplace::install(&source, &opened, &wanted, &granted, &root)
                        });
                        match installed {
                            Ok(dirs) if dirs.is_empty() => {
                                row_for_status
                                    .set_subtitle(&format!("{entry_id} is already installed at this version."));
                            }
                            Ok(dirs) => {
                                for dir in &dirs {
                                    let Ok(text) = std::fs::read_to_string(dir.join("plugin.json")) else {
                                        continue;
                                    };
                                    let Ok(plugin) = manifest::parse(&text, dir) else { continue };
                                    let new_row = build_plugin_row(
                                        &row_dialog,
                                        &plugin,
                                        Some(&profile_dir),
                                        &root,
                                        &installed_group,
                                        Tier::User,
                                        None,
                                    );
                                    installed_group.add(&new_row);
                                }
                                button.set_sensitive(false);
                                button.set_label("Installed");
                            }
                            Err(e) => {
                                tracing::warn!(target: "plugins", "marketplace install of {entry_id} failed: {e}");
                                row_for_status.set_subtitle(&format!("Install failed: {e}"));
                            }
                        }
                    }
                    Err(e) => row_for_status.set_subtitle(&format!("Cannot resolve: {e}")),
                }
            }
        });
        dialog.present(Some(&present_parent));
    });

    row
}

/// "Marketplace": browse and install from an index source (ADR-014). No index
/// or key is configured by default: the user supplies a directory with
/// `index.json`, `index.json.minisig` and `archives/`, and Install stays
/// refused until a key verifies. Two groups, so rebuilding the listing keeps
/// what was typed.
fn build_marketplace_groups(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    root: &Path,
    profile_dir: Option<PathBuf>,
    installed_group: &adw::PreferencesGroup,
) -> (adw::PreferencesGroup, adw::PreferencesGroup) {
    let row_dialog = dialog.clone();
    // Collapsed: most people have no index to point it at.
    let config_group = adw::PreferencesGroup::new();
    let marketplace_row = adw::ExpanderRow::builder()
        .title("Marketplace")
        .subtitle("Browse plugins from an index folder you have.")
        .build();
    marketplace_row.add_suffix(&detail(
        "Cordial comes with no marketplace. Point this at a folder holding an index.json to browse \
         one. Without a key you can look but not install.",
    ));
    config_group.add(&marketplace_row);

    let dir_row = adw::ActionRow::builder()
        .title("Index directory")
        .subtitle(
            config
                .borrow()
                .marketplace_index_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Not set".to_string()),
        )
        .use_markup(false)
        .build();
    let choose = suffix_button(&dir_row, "Choose…");
    marketplace_row.add_row(&dir_row);
    {
        let window = parent.as_ref().clone();
        let config = config.clone();
        let config_path = config_path.clone();
        let dir_row = dir_row.clone();
        choose.connect_clicked(move |_| {
            let config = config.clone();
            let config_path = config_path.clone();
            let dir_row = dir_row.clone();
            choose_file(&window, "Choose an index directory", true, move |path| {
                dir_row.set_subtitle(&path.display().to_string());
                config.borrow_mut().marketplace_index_dir = Some(path);
                persist(&config, &config_path);
            });
        });
    }

    let key_row = adw::EntryRow::builder().title("Trusted public key (minisign, base64)").build();
    key_row.set_text(&config.borrow().marketplace_public_key.clone().unwrap_or_default());
    marketplace_row.add_row(&key_row);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        key_row.connect_changed(move |row| {
            let text = row.text().to_string();
            config.borrow_mut().marketplace_public_key = if text.trim().is_empty() { None } else { Some(text) };
            persist(&config, &config_path);
        });
    }

    let status_row = adw::ActionRow::builder()
        .title("Nothing checked yet")
        .subtitle("Press \"Check for plugins\" to fetch the index.")
        // Where a refused key or index says why, naming files.
        .use_markup(false)
        .build();
    let check = suffix_button(&status_row, "Check for plugins");
    marketplace_row.add_row(&status_row);

    let listing_group = adw::PreferencesGroup::builder()
        .title("Available")
        .description("What your index lists.")
        .visible(false)
        .build();
    let listing_rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));

    {
        let window = parent.as_ref().clone();
        let config = config.clone();
        let root = root.to_path_buf();
        let profile_dir = profile_dir.clone();
        let installed_group = installed_group.clone();
        let listing_group = listing_group.clone();
        let listing_rows = listing_rows.clone();
        let status_row = status_row.clone();
        check.connect_clicked(move |_| {
            for row in listing_rows.borrow_mut().drain(..) {
                listing_group.remove(&row);
            }
            listing_group.set_visible(false);
            let Some(index_dir) = config.borrow().marketplace_index_dir.clone() else {
                status_row.set_title("No index directory set");
                status_row.set_subtitle("Choose one above first.");
                return;
            };
            let key_text = config.borrow().marketplace_public_key.clone();
            let source = LocalFileSource::new(&index_dir);
            let trust_key = match key_text.as_deref().map(str::trim) {
                Some(t) if !t.is_empty() => match sign::parse_key(t) {
                    Ok(k) => Some(k),
                    Err(e) => {
                        status_row.set_title("Public key does not parse");
                        status_row.set_subtitle(&e.to_string());
                        return;
                    }
                },
                _ => None,
            };
            let trust = match &trust_key {
                Some(k) => marketplace::Trust::Key(k),
                None => marketplace::Trust::Unconfigured,
            };
            let opened = match marketplace::open(&source, trust) {
                Ok(o) => o,
                Err(e) => {
                    status_row.set_title("Could not open the index");
                    status_row.set_subtitle(&e.to_string());
                    return;
                }
            };

            let n = opened.index.entries.len();
            status_row.set_title(&format!("{n} release{} listed", if n == 1 { "" } else { "s" }));
            status_row.set_subtitle(if opened.verified {
                "Signature verified against the configured key."
            } else {
                "Not verified — no key is configured, or none was given. Installing is refused \
                 until one is set and verifies."
            });

            let opened = Rc::new(opened);
            for entry in &opened.index.entries {
                let row = build_marketplace_entry_row(
                    &window,
                    &row_dialog,
                    &opened,
                    entry,
                    &index_dir,
                    &root,
                    profile_dir.as_ref(),
                    &installed_group,
                );
                listing_group.add(&row);
                listing_rows.borrow_mut().push(row);
            }
            listing_group.set_visible(n > 0);
        });
    }

    (config_group, listing_group)
}

/// The install groups, on the Plugins page after what is installed rather than
/// a tab of their own.
pub(in crate::settings) fn add_get_plugins_groups(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    installed_group: &adw::PreferencesGroup,
    page: &adw::PreferencesPage,
    master: &adw::SwitchRow,
) {
    let root = manifest::plugin_root();
    let profile_name = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();

    let install = build_install_group(parent, dialog, &root, profile_dir.clone(), installed_group);
    let (marketplace_config, marketplace_listing) =
        build_marketplace_groups(parent, dialog, config, config_path, &root, profile_dir, installed_group);
    // Every one of these is a plugin control, so every one follows "Use
    // Plugins". Marketplace rows are added to `marketplace_listing` after the
    // fact; the group's sensitivity covers them.
    for group in [&install, &marketplace_config, &marketplace_listing] {
        govern(master, group);
    }
    page.add(&install);
    page.add(&marketplace_config);
    page.add(&marketplace_listing);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::plugins::tests::fixture;
    use cordial_plugins::capability::Capability;

    /// The text must name every plugin the plan touches, pulled-in dependencies
    /// included, and what each asks for.
    #[test]
    fn the_confirmation_text_names_every_step_and_what_it_requests_including_pulled_in_dependencies() {
        let index_json = r#"{"format":1,"plugins":[
            {"id":"app","version":"1.0.0","capabilities":["log"],
             "dependencies":{"lib":"^1.0.0"},
             "url":"https://x.invalid/app-1.0.0.tar.zst",
             "hash":"sha256:0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8"},
            {"id":"lib","version":"1.0.0","capabilities":["assets.override"],"dependencies":{},
             "url":"https://x.invalid/lib-1.0.0.tar.zst",
             "hash":"sha256:1111111111111111111111111111111111111111111111111111111111111111"}
        ]}"#;
        let index = cordial_plugins::registry::Index::parse_unverified(index_json).unwrap();
        let wanted = vec![cordial_plugins::manifest::Dependency::new("app", "^1.0.0").unwrap()];
        let plan = resolve::resolve(&index, &wanted).unwrap();
        let text = plan_confirmation_text(&plan);
        assert!(text.contains("app 1.0.0"), "{text}");
        assert!(text.contains("lib 1.0.0"), "{text}");
        // The sentences, not the wire names: the point of the dialog is that
        // somebody can judge what they are agreeing to, and "requests:
        // assets.override" is not something anybody judges.
        assert!(
            text.contains(Capability::AssetsOverride.consequence()),
            "a dependency's own capability must be shown, not only the plugin the user clicked \
             on: {text}"
        );
        assert!(text.contains(Capability::Log.consequence()), "{text}");
        assert!(!text.contains("assets.override"), "the wire name is not what a user reads: {text}");
        assert!(text.contains("starts switched off"), "{text}");
    }

    #[test]
    fn a_data_only_plugin_is_installed_without_a_prompt_and_stays_enabled() {
        // ADR-021: a data-only pack has nothing to run or reach, so nothing to
        // ask or switch off.
        let pack = fixture(r#"{"id":"retro-ui","name":"Retro UI"}"#);
        assert_eq!(consent::verdict(&pack), consent::Verdict::Silent);

        let profile = std::env::temp_dir().join("cordial-settings-consent-data");
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile).unwrap();
        park_new_plugin_disabled(Some(&profile), &pack);
        assert!(
            enablement::is_enabled(&profile, "retro-ui"),
            "data has nothing to start, so it must not be parked off"
        );
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn a_marketplace_install_leaves_no_new_code_switched_on_even_if_it_fails() {
        let dir = std::env::temp_dir().join("cordial-settings-install-off");
        let _ = std::fs::remove_dir_all(&dir);
        let (profile, root) = (dir.join("profile"), dir.join("plugins"));
        let unpack = |id: &str, entry: &str| {
            std::fs::create_dir_all(root.join(id)).unwrap();
            std::fs::write(root.join(id).join("plugin.json"), format!(r#"{{"id":"{id}","name":"P"{entry}}}"#)).unwrap();
            std::fs::write(root.join(id).join("main.ts"), "").unwrap();
        };
        let code = r#","entry":"main.ts""#;
        unpack("updated", code);
        let ids = ["updated", "library", "data", "never-came"];
        let done = install_switched_off(&profile, &root, &ids, || {
            assert!(!enablement::is_enabled(&profile, "library"), "off before it is there");
            unpack("library", code);
            unpack("data", "");
            Err::<(), _>("no network")
        });
        assert_eq!(done, Err("no network".to_string()));
        assert_eq!(ids.map(|id| enablement::is_enabled(&profile, id)), [true, false, true, true]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plugin_with_code_is_parked_switched_off_however_the_prompt_was_answered() {
        // Allowing must not also start it (absence in `enablement` means
        // enabled).
        let plugin = fixture(r#"{"id":"tweaks","name":"Tweaks","entry":"main.ts","capabilities":["flags.write"]}"#);
        let profile = std::env::temp_dir().join("cordial-settings-consent-code");
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile).unwrap();
        park_new_plugin_disabled(Some(&profile), &plugin);
        assert!(!enablement::is_enabled(&profile, "tweaks"));
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn the_consent_body_says_what_it_does_and_that_it_starts_off() {
        // The whole argument of ADR-021's consent section, in one assertion:
        // a prompt that says "wants to run code" is answered yes by
        // everybody, and one that names the effect is not.
        let plugin = fixture(r#"{"id":"t","name":"T","entry":"m.ts","capabilities":["flags.write"]}"#);
        let consent::Verdict::Ask(prompt) = consent::verdict(&plugin) else { panic!("code must be asked about") };
        let body = consent_body(&prompt);
        assert!(body.contains("graphics backend"), "{body}");
        assert!(body.contains("present mode"), "{body}");
        assert!(body.contains("starts switched off"), "{body}");
        assert!(!body.contains("run code"), "{body}");
        assert!(prompt.heading().contains("will be able to"), "{}", prompt.heading());
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn a_registry_title_and_index_folder_are_shown_as_written() {
        adw::init().unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-R&D-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.json"),
            format!(
                r#"{{"format":1,"plugins":[{{"id":"p","name":"Tom & Jerry","version":"1.0.0","capabilities":["log"],
                    "dependencies":{{}},"url":"https://x.invalid/p.tar.zst","hash":"sha256:{}"}}]}}"#,
                "1".repeat(64)
            ),
        )
        .unwrap();
        let config =
            Rc::new(RefCell::new(ShellConfig { marketplace_index_dir: Some(dir.clone()), ..Default::default() }));
        let window = gtk::Window::new();
        let dialog = adw::PreferencesDialog::new();
        let installed = adw::PreferencesGroup::new();
        let path = Rc::new(dir.join("shell.json"));
        let (settings, listing) = build_marketplace_groups(&window, &dialog, config, path, &dir, None, &installed);
        assert!(crate::shows(&settings, &dir.display().to_string()), "the index folder");

        let titled = |from: &adw::PreferencesGroup, title: &str| {
            crate::find(from, &|w| w.downcast_ref::<adw::ActionRow>().is_some_and(|r| r.title() == title))
                .and_downcast::<adw::ActionRow>()
        };
        let check = crate::find(&settings, &|w| {
            w.downcast_ref::<gtk::Button>().is_some_and(|b| b.label().as_deref() == Some("Check for plugins"))
        });
        let check = check.and_downcast::<gtk::Button>().unwrap();
        assert!(!listing.is_visible(), "nothing is listed before the check");
        check.emit_clicked();
        assert!(listing.is_visible());
        assert!(crate::shows(&listing, "Tom & Jerry 1.0.0"), "the registry's title");

        std::fs::remove_file(dir.join("index.json")).unwrap();
        check.emit_clicked();
        assert!(!listing.is_visible(), "an index that no longer opens lists nothing");
        let status = titled(&settings, "Could not open the index").unwrap();
        let why = status.subtitle().unwrap();
        assert!(why.contains("R&D") && crate::shows(&status, &why), "why the index did not open: {why}");

        let install = build_install_group(&window, &dialog, &dir, None, &installed);
        let row = titled(&install, "Plugin archive (.tar.zst)").unwrap();
        row.set_subtitle("Could not read /R&D/p.tar.zst");
        assert!(crate::shows(&row, "Could not read /R&D/p.tar.zst"), "the chosen archive");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

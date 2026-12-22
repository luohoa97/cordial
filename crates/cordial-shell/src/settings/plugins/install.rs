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

use crate::settings::{choose_file, persist};
use crate::shell_config::ShellConfig;

use super::{build_plugin_row, display_name, govern, Tier};

/// "Install a plugin" — a `.tar.zst` picked from disk, unpacked the same
/// hardened way an index install would be (ADR-014), with no index involved.
///
/// This is the piece that used to be missing entirely: `cordial-plugins`
/// shipped a fully tested unpacker (`unpack::install_local`) that nothing in
/// the shell ever called, so "installing a plugin" meant unpacking a `tar`
/// archive by hand into `~/.local/share/cordial/plugins/` — which is not a
/// user-facing installer, it is the absence of one. Fetching from a remote
/// index — the marketplace half of ADR-014 — still needs a network fetcher
/// this change does not add; this is the half that was reachable without one.
/// `parent` and `dialog` are both here on purpose and are not interchangeable.
/// `GtkFileDialog` needs a real `GtkWindow` to be modal against; the plugin
/// rows need the `AdwPreferencesDialog` because that is what owns the subpages
/// a plugin's gear pushes. An `AdwDialog` is not a `GtkWindow`, so one handle
/// cannot serve both.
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

    let row = adw::ActionRow::builder().title("Plugin archive (.tar.zst)").build();
    row.set_subtitle_lines(3);
    let button = gtk::Button::with_label("Choose file…");
    button.set_valign(gtk::Align::Center);
    row.add_suffix(&button);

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
                    // ADR-021's first consent rule, and the one the other two
                    // depend on: a plugin with nothing to run and nothing it
                    // could reach is installed without interrupting anybody.
                    // If every import prompts, the prompt means nothing by the
                    // third one — and then it is not protecting the install
                    // that mattered.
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
                            // The safe answer is the default and the close
                            // action, so dismissing the dialog grants nothing
                            // — ADR-003's default deny has to survive somebody
                            // pressing Escape.
                            dialog.set_default_response(Some("skip"));
                            dialog.set_close_response("skip");

                            let profile_for_dialog = profile_dir.clone();
                            let id = plugin.manifest.id.clone();
                            let requested: Vec<_> = plugin.requested.iter().copied().collect();
                            let row_for_dialog = row.clone();
                            let name = display_name(&plugin);
                            dialog.connect_response(None, move |dialog, response| {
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
                                dialog.close();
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

/// The confirmation text for a marketplace install: every step the resolver
/// chose, dependencies included, and exactly what each one would be granted.
///
/// Built once, before the dialog exists, and never held onto — ADR-014 is
/// explicit that "resolution and approval are two calls, not one" because a
/// user cannot approve a plan they have not been shown, and this is the
/// showing. What actually grants anything is the dialog's response handler
/// below, which resolves a second time once the user has agreed, rather than
/// carrying this borrow of the index across the time a modal dialog is open.
fn plan_confirmation_text(plan: &resolve::Plan<'_>) -> String {
    let mut out = String::new();
    for step in &plan.steps {
        out.push_str(&format!("{} {}\n", step.id, step.version));
        if step.capabilities.is_empty() {
            out.push_str("    Asks for no permissions.\n");
        }
        // The sentences, not the wire names. A dialog reading "requests:
        // flags.write, presence.set" is accurate, unreadable, and answered
        // yes by everybody — ADR-021 argues the wording is the whole job, and
        // `Capability::consequence` is where it is kept so it cannot drift
        // from the enum.
        for cap in &step.capabilities {
            out.push_str("    • ");
            out.push_str(cap.consequence());
            out.push('\n');
        }
        out.push('\n');
    }
    format!(
        "Installing this grants each plugin below exactly what is listed, in this profile only. \
         Nothing is granted anywhere else, and nothing is granted at all if you cancel. Anything \
         with code in it starts switched off.\n\n{}",
        out.trim_end()
    )
}

/// The body of the install prompt for one plugin: what it will be able to do,
/// in sentences, and the line saying it starts switched off.
///
/// Pure, so it can be tested without a display connection — the dialog around
/// it cannot be, and the part worth testing is the text.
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
    out.push_str(prompt.footer());
    out
}

/// Record that a freshly installed plugin with code starts switched off.
///
/// **Consent and enablement are two acts, and this is the second one not
/// happening.** Before this, an install dialog's OK button both granted the
/// capabilities and — through `enablement`'s "absence means enabled" — started
/// the process at the next launch, which is one act wearing the clothes of
/// two. Data-only plugins are left absent, and therefore on: there is nothing
/// to start, and a switch with no argument behind it is worse than no switch.
fn park_new_plugin_disabled(profile_dir: Option<&PathBuf>, plugin: &Plugin) {
    if !consent::starts_disabled(plugin) {
        return;
    }
    let Some(profile_dir) = profile_dir else { return };
    if let Err(e) = enablement::set_enabled(profile_dir, &plugin.manifest.id, false) {
        tracing::warn!(target: "plugins", "could not park {} as disabled: {e}", plugin.manifest.id);
    }
}

/// One entry a marketplace index offers: what it is, what installing it (and
/// whatever it depends on) would request, and an Install button that runs the
/// whole ADR-014 pipeline — resolve, show the plan, grant what was shown,
/// fetch, and unpack through `cordial_plugins::unpack::install`.
///
/// `index_dir` is re-read into a fresh [`LocalFileSource`] inside the click
/// handler rather than the row holding one: the source is cheap to build
/// again and doing so avoids threading a borrow of `opened.index` through a
/// GTK callback that outlives the button press that created it.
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
        .build();
    row.set_subtitle_lines(4);

    let install = gtk::Button::with_label("Install");
    install.set_valign(gtk::Align::Center);
    row.add_suffix(&install);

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
        // Pinned to exactly the version the user clicked on, not a caret
        // range: the row they are looking at names one version, and `^`
        // would let the resolver silently choose a newer one that was not
        // what was shown.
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
        dialog.connect_response(None, move |dialog, response| {
            if response == "install" {
                // Resolved again, now that the user has agreed to the plan
                // shown above — see `plan_confirmation_text`'s doc comment
                // for why this is a second call rather than the same `Plan`
                // carried across the dialog.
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
                        match marketplace::install(&source, &opened, &wanted, &granted, &root) {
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
                                    // The plan above granted what it listed;
                                    // starting the process is the separate
                                    // act, and it is the user's.
                                    park_new_plugin_disabled(Some(&profile_dir), &plugin);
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
            dialog.close();
        });
        dialog.present(Some(&present_parent));
    });

    row
}

/// "Marketplace" — browsing and installing from an index source, per
/// ADR-014's design and the seam it deliberately leaves open.
///
/// **No index is configured by default, and no key is either.** ADR-014
/// declines to name a host or ship a signing key — see
/// `cordial_plugins::sign` and `cordial_plugins::source` for why — so there is
/// nothing here to point at until the user supplies a directory of their own:
/// a local checkout of an index repository (`index.json`, an optional
/// `index.json.minisig`, and an `archives/` directory), exactly what
/// ADR-014 already designs an index to be. Pointing this at a directory with
/// no key configured still lists what it offers, because a user cannot decide
/// whether to trust something they cannot see; every Install button stays
/// refused, with the reason stated on it, until a key is set and verifies.
///
/// Two groups rather than one, because they change on different occasions:
/// configuration (the directory, the key) changes rarely, and the listing is
/// rebuilt every time "Check for plugins" is pressed. Rebuilding the whole
/// page on every refresh would also discard whatever the user had just typed
/// into the other group.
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
    let config_group = adw::PreferencesGroup::builder()
        .title("Marketplace")
        .description(
            "Cordial comes with no marketplace. Point this at a folder holding an index.json \
             to browse one. Without a key you can look but not install.",
        )
        .build();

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
        .build();
    let choose = gtk::Button::with_label("Choose…");
    choose.set_valign(gtk::Align::Center);
    dir_row.add_suffix(&choose);
    config_group.add(&dir_row);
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
    config_group.add(&key_row);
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
        .build();
    status_row.set_subtitle_lines(3);
    let check = gtk::Button::with_label("Check for plugins");
    check.set_valign(gtk::Align::Center);
    status_row.add_suffix(&check);
    config_group.add(&status_row);

    let listing_group = adw::PreferencesGroup::builder()
        .title("Available")
        .description("What the index above currently lists. Empty until you press \"Check for plugins\".")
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
        });
    }

    (config_group, listing_group)
}

/// The install-a-plugin groups, added to the Plugins page rather than a tab.
///
/// **Two tabs both about plugins was the worst of the seven.** Somebody looking
/// at what they had found "Plugins"; somebody wanting another had to guess that
/// "Get Plugins" was a separate page rather than a button on the first. They
/// are one page now, in the order the task happens -- what you have, then how
/// to get more.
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

    /// `plan_confirmation_text` is what stands between a marketplace click
    /// and a grant that gets written to disk, so it has to actually name
    /// every plugin the plan touches and what each one asks for — not only
    /// the one the user clicked on. No GTK involved: `resolve::resolve` and
    /// this function are both plain Rust, which is why this test can run
    /// without a display the way the widget-building code around it cannot.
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
        // ADR-021's first consent rule, checked where it actually decides
        // something. A texture pack has no entry module and no capabilities,
        // so there is nothing to run, nothing it could reach, and nothing to
        // ask — and nothing to switch off either, because a switch with no
        // argument behind it is worse than no switch.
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
    fn a_plugin_with_code_is_parked_switched_off_however_the_prompt_was_answered() {
        // Consent and enablement are two acts. Before this, an install
        // dialog's OK both granted the capabilities and — through
        // `enablement`'s "absence means enabled" — started the process at the
        // next launch, which is one act wearing the clothes of two.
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
}

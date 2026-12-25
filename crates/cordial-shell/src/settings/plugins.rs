//! The Plugins page: what is installed, what each one may do, and the rows that change it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use std::collections::BTreeSet;

use cordial_plugins::capability::Capability;
use cordial_plugins::denials;
use cordial_plugins::enablement;
use cordial_plugins::grants;
use cordial_plugins::manifest::{self, Plugin};
use cordial_plugins::plugin_data;
use cordial_plugins::unpack;
use cordial_shell::plugin_preferences::on_switched;

use crate::shell_config::ShellConfig;

mod consent;
mod development;
mod install;

use super::{offer_destructive, suffix_button};
use consent::{BuiltinConsent, BuiltinEntry};
pub(super) use development::add_developer_group;
use development::build_development_row;
pub(super) use install::add_get_plugins_groups;

/// What a plugin asks for and what this profile has given it, in one line, read
/// from disk at each build. It must not call an unapproved plugin switched off
/// (ADR-003's default deny), imply switching off revoked anything, or show a
/// requested capability as allowed.
pub fn capability_summary(plugin: &Plugin, granted: Option<&BTreeSet<Capability>>, enabled: bool) -> String {
    let names = |set: &BTreeSet<Capability>| -> String {
        set.iter().copied().map(Capability::name).collect::<Vec<_>>().join(", ")
    };
    let empty = BTreeSet::new();
    let granted = granted.unwrap_or(&empty);
    let allowed: BTreeSet<Capability> = plugin.requested.iter().copied().filter(|c| granted.contains(c)).collect();
    let withheld: BTreeSet<Capability> = plugin.requested.iter().copied().filter(|c| !granted.contains(c)).collect();

    if !enabled {
        // Named separately from "Off" alone, because the fear this answers is
        // that turning something off quietly revoked what you had allowed it.
        return if allowed.is_empty() {
            "Off".to_string()
        } else {
            "Off. What you allowed it to do is kept.".to_string()
        };
    }
    if plugin.requested.is_empty() {
        return "On. It asks for no permissions.".to_string();
    }
    if allowed.is_empty() {
        // Says where to go: the switches are inside the expander, and an
        // ungranted plugin otherwise reads as broken.
        return "On, but you have not allowed it to do anything yet. Open this row to choose.".to_string();
    }
    if withheld.is_empty() {
        format!("On. Allowed: {}.", names(&allowed))
    } else {
        format!("On. Allowed: {}. Not allowed: {}.", names(&allowed), names(&withheld))
    }
}

/// The built-in and user tiers, with no-shadowing applied. The rule lives here,
/// not in `cordial-plugins`, because this window must show a collision that
/// `flags::collect` only prints to stdout. Takes both roots to be testable.
fn discover_tiers(system_root: &Path, user_root: &Path) -> (Vec<Plugin>, Vec<Plugin>, Vec<String>) {
    let system = manifest::discover(system_root);
    let claimed: BTreeSet<String> = system.iter().map(|p| p.manifest.id.clone()).collect();
    let mut user = Vec::new();
    let mut shadowed = Vec::new();
    for plugin in manifest::discover(user_root) {
        if claimed.contains(&plugin.manifest.id) {
            shadowed.push(plugin.manifest.id.clone());
        } else {
            user.push(plugin);
        }
    }
    (system, user, shadowed)
}

/// Where a plugin was found. A built-in has no Remove button (read-only files)
/// and a same-id user directory cannot replace it, but it switches off like any
/// other. A development folder is listed with the installed ones but is in
/// neither directory: nothing to uninstall or update, and "remove" forgets the
/// folder.
#[derive(Clone, Copy, PartialEq)]
enum Tier {
    BuiltIn,
    User,
    Development,
}

/// A short, user-facing sentence for one capability, from
/// [`Capability::consequence`]. The sentences live beside the enum so that the
/// install prompt and this page cannot drift apart.
fn capability_description(cap: Capability) -> &'static str {
    cap.consequence()
}

/// A capability switch's subtitle: what granting it does, plus, if `denials`
/// recorded this plugin being refused it, a line saying so. Without that, not
/// allowed and never called look alike.
fn capability_row_subtitle(cap: Capability, refused: bool) -> String {
    if refused {
        format!("{}\n\nCordial has refused this at least once because it was not granted.", capability_description(cap))
    } else {
        capability_description(cap).to_string()
    }
}

/// Recompute `expander`'s subtitle from disk, not from what a closure captured.
/// Call it after every write to the enable or capability switches.
fn refresh_plugin_subtitle(
    expander: &adw::ExpanderRow,
    plugin: &Plugin,
    profile_dir: Option<&PathBuf>,
    enabled: bool,
    tier: Tier,
) {
    expander.set_subtitle(&plugin_row_subtitle(plugin, profile_dir, enabled, tier));
}

/// The summary line under a plugin's name. A development plugin leads with the
/// folder it is loaded from, because that is the one thing that tells two
/// working copies of the same plugin apart.
fn plugin_row_subtitle(plugin: &Plugin, profile_dir: Option<&PathBuf>, enabled: bool, tier: Tier) -> String {
    let granted = profile_dir.map(|dir| grants::load(&grants::path_in(dir))).unwrap_or_default();
    let status = capability_summary(plugin, granted.get(&plugin.manifest.id), enabled);
    if tier == Tier::Development {
        cordial_shell::plugin_listing::dev_subtitle(&plugin.dir.display().to_string(), &status)
    } else {
        status
    }
}

/// A failed plugin says so on its row, with a symbolic icon in the `error`
/// class and an accessible label, as `set_tooltip_text` alone is not announced.
fn failure_icon(profile_dir: &Path, id: &str) -> Option<gtk::Image> {
    let failures = cordial_plugins::health::load(&cordial_plugins::health::path_in(profile_dir));
    let failure = failures.get(id)?;
    // An update waiting for approval (ADR-038) is not a failure: warning icon
    // and no "Failed:".
    let approval = cordial_plugins::health::is_approval_notice(&failure.message);
    let warning =
        gtk::Image::from_icon_name(if approval { "dialog-warning-symbolic" } else { "dialog-error-symbolic" });
    warning.add_css_class(if approval { "warning" } else { "error" });
    warning.set_tooltip_text(Some(&failure.message));
    let label = if approval { failure.message.clone() } else { format!("Failed: {}", failure.message) };
    warning.update_property(&[gtk::accessible::Property::Label(&label)]);
    Some(warning)
}

/// The small word at the end of a row that says where a plugin came from.
fn row_tag(text: &str, class: &str) -> gtk::Label {
    let tag = gtk::Label::new(Some(text));
    tag.add_css_class(class);
    tag.add_css_class("caption");
    tag.set_valign(gtk::Align::Center);
    tag
}

/// Ask, then uninstall. The box for the profile's own data is offered only when there is some.
fn confirm_remove(
    window: &adw::PreferencesDialog,
    root: &Path,
    id: &str,
    title: &str,
    profile_dir: Option<&Path>,
    group: &adw::PreferencesGroup,
    expander: &adw::ExpanderRow,
) {
    // What the profile keeps (settings, grants, off switch), which uninstalling
    // does not touch. The plugin's own files go either way.
    let footprint = profile_dir.map(|dir| plugin_data::footprint(dir, id)).unwrap_or_default();

    let dialog = adw::AlertDialog::builder()
        .heading(format!("Remove {title}?"))
        .body(if footprint.is_empty() {
            "Its files are deleted. This profile has nothing saved for it.".to_string()
        } else {
            "Its files are deleted. What you allowed it to do, and anything it saved, \
             are kept for this profile — install it again later and it picks up where \
             it left off."
                .to_string()
        })
        .build();

    // Only when there is something to delete.
    let also_delete = (!footprint.is_empty()).then(|| {
        let label = if footprint.bytes > 0 {
            format!("Also delete its settings and permissions ({})", plugin_data::human_bytes(footprint.bytes))
        } else {
            // Grants and the off switch are entries in shared documents, so no
            // size, rather than "0 bytes".
            "Also delete its settings and permissions".to_string()
        };
        let check = gtk::CheckButton::with_label(&label);
        // Off by default. The destructive half of a destructive dialog
        // does not get to be pre-ticked.
        check.set_active(false);
        check.set_tooltip_text(Some("Installing it again will ask for permission from scratch."));
        check.set_margin_top(6);
        dialog.set_extra_child(Some(&check));
        check
    });
    offer_destructive(&dialog, "remove", "Remove");

    let root = root.to_path_buf();
    let id = id.to_string();
    let group = group.clone();
    let expander = expander.clone();
    let profile_for_forget = profile_dir.map(Path::to_path_buf);
    dialog.connect_response(None, move |_, response| {
        if response == "remove" {
            let forget = also_delete.as_ref().is_some_and(|c| c.is_active());
            match remove_plugin(&root, &id, profile_for_forget.as_deref().filter(|_| forget)) {
                Ok(()) => group.remove(&expander),
                Err(e) => tracing::warn!(target: "plugins", "could not remove plugin {id}: {e}"),
            }
        }
    });
    dialog.present(Some(window));
}

/// One switch per capability the plugin requested. Collected so that a
/// built-in's consent prompt (`consent`) can flip them and reuse each switch's
/// `on_switched` handler.
fn add_capability_rows(
    expander: &adw::ExpanderRow,
    enable_row: &adw::SwitchRow,
    plugin: &Plugin,
    profile_dir: Option<&PathBuf>,
    tier: Tier,
) -> Vec<(Capability, adw::SwitchRow)> {
    let id = &plugin.manifest.id;
    let mut cap_rows: Vec<(Capability, adw::SwitchRow)> = Vec::new();
    if plugin.requested.is_empty() {
        expander.add_row(&adw::ActionRow::builder().title("Requests no capabilities").build());
    } else if let Some(dir) = profile_dir {
        let granted_here = grants::load(&grants::path_in(dir)).get(id).cloned().unwrap_or_default();
        // Read once per row build, when grants and enablement are.
        let refused_here = denials::load(&denials::path_in(dir)).get(id).cloned().unwrap_or_default();
        for &cap in &plugin.requested {
            let cap_row = adw::SwitchRow::builder()
                .title(cap.name())
                .subtitle(capability_row_subtitle(cap, refused_here.contains(&cap)))
                .active(granted_here.contains(&cap))
                .build();
            expander.add_row(&cap_row);
            cap_rows.push((cap, cap_row.clone()));

            let dir = dir.clone();
            let id = id.to_string();
            let plugin = plugin.clone();
            let expander = expander.clone();
            let enable_row = enable_row.clone();
            on_switched(&cap_row, move |row, on| {
                if let Err(e) = grants::set(&grants::path_in(&dir), &id, cap, on) {
                    tracing::warn!(target: "plugins", "could not record {id}'s {} grant: {e}", cap.name());
                    return false;
                }
                if on {
                    // A denial recorded before this grant is stale, so clear
                    // it; best effort.
                    if let Err(e) = denials::clear(&denials::path_in(&dir), &id, cap) {
                        tracing::warn!(target: "plugins", "could not clear {id}'s recorded {} denial: {e}", cap.name());
                    }
                    row.set_subtitle(&capability_row_subtitle(cap, false));
                }
                refresh_plugin_subtitle(&expander, &plugin, Some(&dir), enable_row.is_active(), tier);
                true
            });
        }
    } else {
        // No resolvable profile directory: there is nowhere a grant could be
        // written, so say that rather than offering switches that could not
        // persist anything a user did with them.
        expander.add_row(
            &adw::ActionRow::builder()
                .title("No profile to grant against")
                .subtitle("This profile's directory could not be resolved.")
                .build(),
        );
    }
    cap_rows
}

/// One plugin's row: enable switch, a switch per requested capability, Remove.
/// Shared with a freshly installed plugin so the wiring cannot drift.
fn build_plugin_row(
    parent: &adw::PreferencesDialog,
    plugin: &Plugin,
    profile_dir: Option<&PathBuf>,
    root: &Path,
    group: &adw::PreferencesGroup,
    tier: Tier,
    consent: Option<&BuiltinConsent>,
) -> adw::ExpanderRow {
    let title = if plugin.manifest.name.is_empty() { plugin.manifest.id.clone() } else { plugin.manifest.name.clone() };
    let id = plugin.manifest.id.clone();
    let enabled = profile_dir.is_none_or(|dir| enablement::is_enabled(dir, &id));

    let expander = adw::ExpanderRow::builder()
        .title(title.clone())
        .subtitle(plugin_row_subtitle(plugin, profile_dir, enabled, tier))
        // The name is the author's and a development folder's path is shown.
        .use_markup(false)
        .build();

    if let Some(warning) = profile_dir.and_then(|dir| failure_icon(dir, &id)) {
        expander.add_suffix(&warning);
    }

    // A built-in gets no Remove: its directory is not the user's to delete.
    // Everything else gets it at once.
    if tier == Tier::BuiltIn {
        expander.add_suffix(&row_tag("Built-in", "dim-label"));
    }
    // Marked as what it is, in words: a development folder is not installed
    // anywhere, and a row that looked like the installed ones beside it would
    // suggest an uninstall and an update that do not exist.
    if tier == Tier::Development {
        expander.add_suffix(&row_tag("Development", "accent"));
    }
    // The gear only when there is something to configure (ADR-020), before
    // Remove. `parent` is the `AdwPreferencesDialog`, not a `GtkWindow`; a
    // failed downcast would silently drop the gear.
    {
        let window = parent.clone();
        // `false`: there is no plugin update detection yet; this is the call to
        // change when there is.
        if let Some(gear) = cordial_shell::plugin_preferences::gear_for(&window, plugin, profile_dir, false) {
            expander.add_suffix(&gear);
        }
    }

    let remove = gtk::Button::from_icon_name("user-trash-symbolic");
    remove.set_valign(gtk::Align::Center);
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Remove this plugin"));
    if tier == Tier::User {
        expander.add_suffix(&remove);
    }
    {
        let window = parent.clone();
        let root = root.to_path_buf();
        let id = id.clone();
        let title = title.clone();
        let group = group.clone();
        let expander = expander.clone();
        let profile_dir = profile_dir.cloned();
        remove.connect_clicked(move |_| {
            confirm_remove(&window, &root, &id, &title, profile_dir.as_deref(), &group, &expander);
        });
    }

    // The switch that used to be the whole row is now one child row among
    // several, so switching a plugin off sits beside — and does not
    // disturb — the capability switches it does not revoke.
    let enable_row = adw::SwitchRow::builder().title("Enabled").active(enabled).build();
    // The shell cannot stop a plugin already running in an instance, so the
    // control says when it applies.
    enable_row.set_subtitle("Takes effect the next time you press Play.");
    {
        let plugin = plugin.clone();
        let dir = profile_dir.cloned();
        let id = id.clone();
        let expander = expander.clone();
        on_switched(&enable_row, move |_, on| {
            if let Some(dir) = &dir {
                if let Err(e) = enablement::set_enabled(dir, &id, on) {
                    // Report, and put the row back to what is on disk.
                    tracing::warn!(target: "plugins", "could not record that {id} is {}: {e}", if on { "on" } else { "off" });
                    return false;
                }
            }
            refresh_plugin_subtitle(&expander, &plugin, dir.as_ref(), on, tier);
            true
        });
    }
    expander.add_row(&enable_row);

    let cap_rows = add_capability_rows(&expander, &enable_row, plugin, profile_dir, tier);

    // A built-in does not ask here. It registers, and the one object that
    // owns the question decides when to put it, for every built-in at once.
    if let Some(consent) = consent {
        consent.register(BuiltinEntry {
            plugin: plugin.clone(),
            expander: expander.clone(),
            enable_row: enable_row.clone(),
            cap_rows,
        });
    }

    expander
}

/// A plugin's display name, falling back to its id — the same fallback the
/// consent prompt makes, kept in one place so a row and a dialog cannot
/// disagree about what a plugin is called.
fn display_name(plugin: &Plugin) -> String {
    if plugin.manifest.name.is_empty() {
        plugin.manifest.id.clone()
    } else {
        plugin.manifest.name.clone()
    }
}

/// What [`build_plugins_page`] hands back, so the install group can add rows
/// through the same `build_plugin_row` under the same master switch.
pub(super) struct PluginsPage {
    pub(super) page: adw::PreferencesPage,
    /// Holds installed and development plugins alike.
    pub(super) installed: adw::PreferencesGroup,
    pub(super) master: adw::SwitchRow,
}

/// Make `group` follow "Use Plugins". A property binding rather than a handler
/// walking a list, so rows added later are covered and no group is forgotten.
fn govern(master: &adw::SwitchRow, group: &impl IsA<gtk::Widget>) {
    master.bind_property("active", group, "sensitive").sync_create().build();
}

/// The Deno runtime row, shown only when it is missing. Fedora and Debian have
/// no package and the Flatpak cannot use the host's, so for most installs this
/// is the only way a plugin runs (`cordial_update::deno`).
fn deno_group() -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Plugin runtime").build();
    let row = adw::ActionRow::builder()
        .title("Deno is not installed")
        .subtitle("Plugins are Deno programs. Cordial can fetch it, about 39 MB, once.")
        // Its install errors and its path are written here.
        .use_markup(false)
        .build();
    let button = suffix_button(&row, "Download");
    button.add_css_class("suggested-action");
    group.add(&row);
    let row_for_click = row.clone();
    button.connect_clicked(move |button| {
        let Some(dir) = cordial_plugins::sandbox::managed_deno_dir() else {
            row_for_click.set_subtitle("There is no data directory to install into.");
            return;
        };
        button.set_sensitive(false);
        // On this thread, pumping the main context from the progress callback:
        // the window keeps drawing without a worker and a second state machine.
        let row = row_for_click.clone();
        let mut progress = move |done: u64, total: Option<u64>| {
            const MB: u64 = 1024 * 1024;
            row.set_subtitle(&match total {
                Some(t) if t > 0 => format!("Downloading — {} of {} MB", done / MB, t / MB),
                _ => format!("Downloading — {} MB", done / MB),
            });
            let ctx = glib::MainContext::default();
            for _ in 0..16 {
                if !ctx.iteration(false) {
                    break;
                }
            }
        };
        match cordial_update::deno::install(&dir, &mut progress) {
            Ok(path) => {
                row_for_click.set_title("Deno is installed");
                row_for_click.set_subtitle(&format!(
                    "{}. A running client starts the plugins that were waiting for it within a few seconds; no restart needed.",
                    path.display()
                ));
                button.set_visible(false);
            }
            Err(why) => {
                // Named, not "download failed": the reasons are a refused
                // URL, a hash that did not match and no disk, and they
                // want different things done about them.
                row_for_click.set_subtitle(&format!("Could not install it — {why}"));
                button.set_sensitive(true);
            }
        }
    });
    group
}

/// The plugins shipped with Cordial, and the one question asked about all of them at once.
fn builtin_group(
    parent: &adw::PreferencesDialog,
    master: &adw::SwitchRow,
    system: &[Plugin],
    system_root: &Path,
    profile_dir: Option<&PathBuf>,
) -> adw::PreferencesGroup {
    let builtin_group = adw::PreferencesGroup::builder().title("Built-In").build();
    let consent = BuiltinConsent::new(parent, master, profile_dir);
    if system.is_empty() {
        // Said rather than left as an empty group, and said without naming the
        // path: a user who has never installed Cordial from a package has no
        // built-in plugins and does not need to know where they would live.
        builtin_group.add(&adw::ActionRow::builder().title("None").build());
    } else {
        for plugin in system {
            let row = build_plugin_row(
                parent,
                plugin,
                profile_dir,
                system_root,
                &builtin_group,
                Tier::BuiltIn,
                Some(&consent),
            );
            builtin_group.add(&row);
        }
    }
    consent.wire(parent);
    builtin_group
}

/// "Plugins": a master switch, then what is installed, from
/// `manifest::discover` and this profile's grants (ADR-013). Disabling is kept
/// apart (`cordial_plugins::enablement`) so it revokes nothing, or people would
/// leave a suspect plugin on to avoid approving it again. With the master off
/// everything greys out rather than disappearing.
pub(super) fn build_plugins_page(
    parent: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> PluginsPage {
    let page = adw::PreferencesPage::builder()
        .title("Plugins")
        .name("plugins")
        .icon_name("application-x-addon-symbolic")
        .build();

    let root = manifest::plugin_root();
    let system_root = manifest::system_plugin_root();
    let (system, user, shadowed) = discover_tiers(&system_root, &root);

    let profile_name = config.borrow().profile.clone();
    // An unresolvable profile name has no grants, so every row shows nothing
    // allowed.
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();

    // The master switch. The page names the profile, as grants are per profile
    // and another profile would look like a failed grant.
    let master_group = adw::PreferencesGroup::builder()
        .description(format!(
            "What you allow here applies to the {profile_name} profile. Other profiles decide separately."
        ))
        .build();
    let master = adw::SwitchRow::builder()
        .title("Use Plugins")
        // GNOME's register, and the same honesty: a consequence the user can
        // weigh in one line. Not a promise that plugins are dangerous, and not
        // silence either.
        .subtitle("Plugins can cause performance and stability issues.")
        .active(profile_dir.as_ref().is_none_or(|d| enablement::plugins_allowed(d)))
        .build();
    master_group.add(&master);
    page.add(&master_group);

    if !cordial_plugins::sandbox::interpreter_present() {
        let group = deno_group();
        govern(&master, &group);
        page.add(&group);
    }

    let builtin_group = builtin_group(parent, &master, &system, &system_root, profile_dir.as_ref());

    // One list: a development plugin looks like any other, marked
    // "Development", after the installed ones.
    let user_group = adw::PreferencesGroup::builder().title("Installed").build();
    let taken: BTreeSet<String> = system.iter().chain(user.iter()).map(|p| p.manifest.id.clone()).collect();
    let development = cordial_shell::plugin_listing::dev_entries(&config.borrow().unpacked_plugins, &taken);
    let listing = cordial_shell::plugin_listing::merge(user, development);
    if listing.is_empty() {
        user_group.add(&adw::ActionRow::builder().title("None yet").build());
    }
    for item in &listing {
        match item {
            cordial_shell::plugin_listing::Listed::Installed(plugin) => {
                let row = build_plugin_row(parent, plugin, profile_dir.as_ref(), &root, &user_group, Tier::User, None);
                user_group.add(&row);
            }
            cordial_shell::plugin_listing::Listed::Development(entry) => {
                let row =
                    build_development_row(parent, &config, &config_path, profile_dir.as_ref(), entry, &user_group);
                user_group.add(&row);
            }
        }
    }

    // A user plugin dropped for sharing a built-in id would otherwise vanish
    // with no visible reason.
    for id in &shadowed {
        user_group.add(
            &adw::ActionRow::builder()
                .title(id.clone())
                .subtitle("Not used: a built-in plugin already has this name. Built-in plugins can be switched off, but not replaced.")
                .build(),
        );
    }

    page.add(&builtin_group);
    page.add(&user_group);

    // ---- what the master switch governs -----------------------------------
    govern(&master, &builtin_group);
    govern(&master, &user_group);
    {
        let dir = profile_dir.clone();
        on_switched(&master, move |_, on| {
            if let Some(dir) = &dir {
                if let Err(e) = enablement::set_plugins_allowed(dir, on) {
                    // Put the switch, and so the groups, back to what is on
                    // disk.
                    tracing::warn!(target: "plugins", "could not record that plugins are {}: {e}", if on { "on" } else { "off" });
                    return false;
                }
            }
            true
        });
    }
    if profile_dir.is_none() {
        master.set_sensitive(false);
        master.set_subtitle("This profile's directory could not be read, so nothing can be saved.");
    }

    PluginsPage { page, installed: user_group, master }
}

/// Uninstall `id`, then, only on success, delete what the profile `forget_in`
/// keeps for it: a plugin still installed must keep its settings and grants.
fn remove_plugin(root: &Path, id: &str, forget_in: Option<&Path>) -> Result<(), String> {
    unpack::uninstall(root, id)?;
    if let Some(Err(e)) = forget_in.map(|dir| plugin_data::forget(dir, id)) {
        tracing::warn!(target: "plugins", "could not delete {id}'s saved data: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_that_could_not_be_removed_keeps_its_data() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = std::env::temp_dir().join(format!("cordial-remove-plugin-{}", std::process::id()));
        let (root, profile) = (scratch.join("plugins"), scratch.join("profile"));
        std::fs::create_dir_all(root.join("p")).unwrap();
        std::fs::create_dir_all(&profile).unwrap();
        enablement::set_enabled(&profile, "p", false).unwrap();
        let mode = |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();

        mode(0o555);
        // Root is not stopped by the mode, and CI may run as root.
        if std::fs::create_dir(root.join("probe")).is_err() {
            assert!(remove_plugin(&root, "p", Some(&profile)).is_err());
            assert!(!plugin_data::footprint(&profile, "p").is_empty(), "the plugin is still installed");
        }
        mode(0o755);
        remove_plugin(&root, "p", Some(&profile)).unwrap();
        assert!(plugin_data::footprint(&profile, "p").is_empty(), "asked for, and the plugin is gone");
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// A manifest for tests only, so no fixture can reach the plugins page.
    pub(super) fn fixture(json: &str) -> Plugin {
        manifest::parse(json, std::path::Path::new("/fixture")).expect("well-formed test manifest")
    }

    fn granted(names: &[&str]) -> BTreeSet<Capability> {
        names.iter().map(|n| Capability::parse(n).expect("a real capability name")).collect()
    }

    #[test]
    fn a_plugin_with_nothing_approved_is_not_described_as_off() {
        // Installed, on and granted nothing (ADR-003) must say to approve
        // something, not look switched off.
        let plugin = fixture(r#"{"id":"p","name":"P","entry":"main.ts","capabilities":["flags.read"]}"#);
        let summary = capability_summary(&plugin, None, true);
        assert!(summary.starts_with("On"), "{summary}");
        assert!(summary.contains("not allowed it to do anything yet"), "{summary}");
        assert!(!summary.contains("Off"), "an unapproved plugin must not read as switched off: {summary}");
    }

    #[test]
    fn a_disabled_plugin_still_shows_the_grants_it_keeps() {
        // Turning something off must not look like it revoked anything,
        // because it does not: that is the whole reason enablement is a
        // separate file from grants.
        let plugin = fixture(r#"{"id":"p","name":"P","entry":"main.ts","capabilities":["flags.read"]}"#);
        let summary = capability_summary(&plugin, Some(&granted(&["flags.read"])), false);
        assert!(summary.starts_with("Off"), "{summary}");
        assert!(summary.contains("kept"), "switching off must not read as revoking: {summary}");
    }

    #[test]
    fn a_requested_capability_that_was_not_granted_is_not_shown_as_granted() {
        // The security-relevant half. Requested and granted are different
        // lists, and a summary that blurred them would say a plugin may do
        // something nobody approved.
        let plugin = fixture(r#"{"id":"p","name":"P","entry":"main.ts","capabilities":["flags.read","log"]}"#);
        let summary = capability_summary(&plugin, Some(&granted(&["log"])), true);
        assert!(summary.contains("Allowed: log"), "{summary}");
        assert!(summary.contains("Not allowed: flags.read"), "{summary}");
        assert!(!summary.contains("Allowed: flags.read"), "{summary}");
        // One line, now and in future: the three-line version is what made the
        // page unreadable with four plugins on it.
        assert!(!summary.contains('\n'), "the row summary must stay one line: {summary}");
    }

    #[test]
    fn every_capability_has_a_description_a_user_could_read() {
        // The compiler makes the match exhaustive; this checks that no arm
        // returns an empty string.
        for cap in Capability::all() {
            let text = capability_description(*cap);
            assert!(!text.trim().is_empty(), "{cap} has no description");
            assert!(text.len() > 10, "{cap}'s description is too short to be real prose: {text:?}");
        }
    }

    #[test]
    fn a_user_plugin_may_not_shadow_a_built_in_one_and_the_page_can_say_which() {
        // The rule of `flags::collect`, reported where the person affected sees
        // it.
        let root = std::env::temp_dir().join("cordial-settings-tiers-test");
        let _ = std::fs::remove_dir_all(&root);
        let system = root.join("system");
        let user = root.join("user");
        for (dir, id) in [(&system, "builtin-one"), (&user, "builtin-one"), (&user, "mine")] {
            let d = dir.join(id);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("plugin.json"), format!(r#"{{"id":"{id}","name":"{id}","entry":"main.ts"}}"#))
                .unwrap();
        }

        let (sys, usr, shadowed) = discover_tiers(&system, &user);
        assert_eq!(sys.iter().map(|p| p.manifest.id.as_str()).collect::<Vec<_>>(), ["builtin-one"]);
        assert_eq!(
            usr.iter().map(|p| p.manifest.id.as_str()).collect::<Vec<_>>(),
            ["mine"],
            "the shadowing copy must not be listed as installed"
        );
        assert_eq!(shadowed, ["builtin-one"], "and it must be reported by name rather than dropped");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_capability_row_names_the_denial_only_when_one_was_recorded() {
        let plain = capability_row_subtitle(Capability::PresenceSet, false);
        let refused = capability_row_subtitle(Capability::PresenceSet, true);
        assert_eq!(plain, Capability::PresenceSet.consequence());
        assert!(refused.starts_with(Capability::PresenceSet.consequence()));
        assert!(refused.contains("refused"), "{refused}");
        assert_ne!(plain, refused);
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn a_plugins_name_and_folder_are_shown_as_written() {
        use cordial_shell::plugin_listing::{dev_subtitle, DevEntry, DevState};
        adw::init().unwrap();
        let dialog = adw::PreferencesDialog::new();
        let group = adw::PreferencesGroup::new();
        let nowhere = Path::new("/nonexistent");

        let plugin = fixture(r#"{"id":"p","name":"Tom & Jerry","entry":"main.ts"}"#);
        let row = build_plugin_row(&dialog, &plugin, None, nowhere, &group, Tier::User, None);
        assert!(crate::shows(&row, "Tom & Jerry"), "the plugin's name");

        let config = Rc::new(RefCell::new(ShellConfig::default()));
        let path = Rc::new(PathBuf::from("/nonexistent/shell.json"));
        let entry = DevEntry { dir: "/nonexistent/R&D".into(), state: DevState::Unusable("no <main>".into()) };
        let row = development::build_development_row(&dialog, &config, &path, None, &entry, &group);
        assert!(crate::shows(&row, "R&D"), "the folder's name");
        assert!(crate::shows(&row, &dev_subtitle(&entry.dir, "Not loaded: no <main>")), "why it is not loaded");

        let page = adw::PreferencesPage::new();
        let window = gtk::Window::new();
        development::add_developer_group(&window, &dialog, config, path, &page, &group, &adw::SwitchRow::new());
        let add = crate::find(&page, &|w| {
            w.downcast_ref::<adw::ActionRow>().is_some_and(|r| r.title() == "Add a plugin folder…")
        });
        let add = add.and_downcast::<adw::ActionRow>().unwrap();
        add.set_subtitle("/nonexistent/R&D is already in the list.");
        assert!(crate::shows(&add, "/nonexistent/R&D is already in the list."), "the folder just chosen");
    }
}

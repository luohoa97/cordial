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

use crate::shell_config::ShellConfig;

mod consent;
mod development;
mod install;

use consent::{BuiltinConsent, BuiltinEntry};
pub(super) use development::add_developer_group;
use development::build_development_row;
pub(super) use install::add_get_plugins_groups;

/// What a plugin asks for, and what this profile has actually given it.
///
/// Both halves are read from disk every time the page is built. There used to be
/// a `DemoRegistry` here instead: three hand-written manifests, including one
/// claiming `assets.override` and one claiming `presence.set`, parsed against a
/// directory spelled `/nonexistent/demo-plugin-dir`. It rendered on a screen
/// whose entire job is telling somebody what has been granted what, on a machine
/// where `~/.local/share/cordial/plugins` is empty. ADR-003's default-deny means
/// nothing if the surface that displays it is fiction, and "this plugin may
/// change your assets and talk to Discord for you" is not a sentence to invent.
///
/// Three states, kept apart because somebody debugging a plugin that is doing
/// nothing has to be able to tell which one they are in.
///
/// *Enabled and granted something* is the one that runs. *Enabled and granted
/// nothing* also does not run, and collapsing it into "off" would hide the only
/// thing that would fix it — nobody has approved anything yet, which is where
/// ADR-003's default deny leaves every freshly installed plugin. *Disabled* does
/// not run whatever its grants say, and its grants are still shown, because they
/// are still there: turning something off does not cost the approvals.
/// **One line now, and it used to be three.** It listed "Requests:", then
/// "Granted:", then the state, on every row, so a page with four plugins on it
/// opened as twelve lines of protocol vocabulary before the user had touched
/// anything. The three things it must still never do are unchanged and are why
/// this is not simply the word "On": it must not describe an unapproved plugin
/// as switched off, it must not suggest that switching one off took its
/// approvals away, and it must never print a capability the plugin merely
/// asked for as though it had been allowed. The detail lives one click down,
/// in the expander, where a switch per capability says the same thing and can
/// act on it.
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
        // Says where to go, because the switches are inside the expander and
        // the row gives no sign of it. Reported as "the plugin doesnt work" by
        // somebody looking at a plugin that was installed, enabled, and had
        // simply never been granted anything -- which is ADR-003's default
        // deny working exactly as intended and reading as a broken plugin.
        return "On, but you have not allowed it to do anything yet. Open this row to choose.".to_string();
    }
    if withheld.is_empty() {
        format!("On. Allowed: {}.", names(&allowed))
    } else {
        format!("On. Allowed: {}. Not allowed: {}.", names(&allowed), names(&withheld))
    }
}

/// The two tiers, split, with the no-shadowing rule already applied.
///
/// Discovery is per-root and the rule between the roots lives here rather than
/// in `cordial-plugins`, because it is the settings window that has to *show*
/// the collision: `cordial_runtime::flags::collect` resolves the same conflict
/// by printing a line to a stdout nobody opening this window is reading. A user
/// whose plugin silently did not appear has no way to find out why, and "it is
/// not in the list" is indistinguishable from "it did not install".
///
/// Takes both roots rather than calling `manifest::plugin_root` and
/// `manifest::system_plugin_root` itself so this is testable on scratch
/// directories, with no display and no environment variables -- the same reason
/// `host_window.rs`'s `fit_within` is a pure function.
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

/// Which of the two directories a plugin was found in.
///
/// Only two things differ, and both are about the directory rather than the
/// plugin: a built-in one has no Remove button because its files are read-only
/// and not the user's to delete, and it cannot be replaced by a same-id user
/// directory. It can be switched off exactly like any other, which is the whole
/// reason enablement is a separate file from grants.
///
/// A third kind is a folder somebody is writing a plugin in, loaded from where
/// it lives (`unpacked_plugins`). It is listed with the installed ones and
/// marked, but it is not *in* either directory: nothing can be uninstalled from
/// an archive, there is no update, and "remove" means forgetting the folder.
#[derive(Clone, Copy, PartialEq)]
enum Tier {
    BuiltIn,
    User,
    Development,
}

/// "Plugins" — what is installed, and what this profile has granted it.
///
/// Read from `manifest::discover` and from the selected profile's own grants
/// file, both at the moment the window is built. Grants stopped being global in
/// ADR-013 precisely because an approval given in a throwaway profile was
/// silently in force in the profile someone plays on, so a page that showed one
/// set for all profiles would be displaying the bug that change removed.
///
/// **The switch writes to disk, and is not the grants file.** It used to write
/// to an in-memory list nothing ever read, so pressing it changed nothing
/// anywhere — a control that reports success and does not act, which is the
/// shape AGENTS.md rules out for stubs and is no better in an interface. It now
/// goes through `cordial_plugins::enablement`, which keeps the answer in the
/// profile beside the grants and deliberately apart from them: disabling must
/// not revoke, or turning something back on would cost every approval already
/// given, and the cheaper response to that price is to leave a suspect plugin
/// enabled.
///
/// **It takes effect at the next launch, and the page says so.** Nothing here
/// can stop a plugin that is already running: the plugin host is not wired to a
/// running client at all yet, and the shell is a separate process from the
/// instance in any case. A toggle that looked immediate and was not is exactly
/// the small lie this project keeps writing ADRs about, so the wording is the
/// weaker claim.
/// A short, user-facing sentence for one capability, from
/// [`Capability::consequence`].
///
/// **This used to be a second table, and it had already drifted.** It
/// described `flags.write` as "Contribute FastFlag overrides that take effect
/// at the next launch", which is what the capability was called and not what
/// it does — ADR-020 records that the same capability sets
/// `CordialGraphicsBackend` and `CordialPresentMode`, so a user reading that
/// line had been told something technically true and materially misleading.
/// The sentences now live beside the enum, where a variant cannot be added
/// without one and where the install prompt and this page read the same words.
/// The wrapper stays because two call sites want it and a rename in the
/// protocol crate should not reach into widget-building code.
fn capability_description(cap: Capability) -> &'static str {
    cap.consequence()
}

/// A capability switch's subtitle: what granting it does, and — if `denials`
/// has ever recorded this exact plugin trying and failing — the one line that
/// wires `Broker::denials()` to somewhere a person can actually read it.
///
/// **This is the two-minute fix `broker.rs`'s own doc comment describes.**
/// Without it, "not allowed" and "allowed and simply never called yet" look
/// identical: both are a switch sitting off. `denials` only ever records a
/// capability the plugin *asked for and was refused*, so this line is never
/// speculative — it says a call was actually made and actually failed, which
/// is a stronger and more specific fact than the row's own off state already
/// shows.
fn capability_row_subtitle(cap: Capability, refused: bool) -> String {
    if refused {
        format!("{}\n\nCordial has refused this at least once because it was not granted.", capability_description(cap))
    } else {
        capability_description(cap).to_string()
    }
}

/// Recompute and set `expander`'s subtitle from what is actually on disk,
/// rather than from whatever a closure happened to capture when the row was
/// built. Both the enable switch and every capability switch below call this
/// after they write, so the summary line never lags behind the file it
/// describes — the same reasoning the single switch this replaced already
/// had, extended to cover more than one control changing the same plugin.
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

/// One installed plugin's row: enable switch, one capability switch per
/// capability it requested, and a Remove button in the header. Factored out
/// of `build_plugins_page` so the exact same row — grants wiring, remove
/// wiring, everything — is what a freshly installed plugin gets too, rather
/// than a second, drifting copy of this logic living in the install button's
/// callback.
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
        .build();
    expander.set_subtitle_lines(if tier == Tier::Development { 3 } else { 2 });

    // **A plugin that failed says so on its own row.**
    //
    // Without this a plugin whose process will not start looks exactly like
    // one that works and has not done anything yet: the failure reaches a
    // `println!` that a packaged launch has no terminal for, and a line in
    // `plugin.log` that nobody thinks to open.
    //
    // **The pattern is libadwaita's, not GNOME Extensions'.** That app marks a
    // broken extension with an orange gear, which is a coloured version of the
    // control beside it and means nothing to anyone who has not learned it.
    // The documented shape is a symbolic icon in the row's suffix carrying the
    // `error` style class, so it takes the theme's own error colour in both
    // light and dark and in high contrast.
    //
    // **And the message is text, not colour.** The icon says *something* is
    // wrong; the tooltip says what. Colour alone would be unreadable to anyone
    // who cannot distinguish it and invisible to a screen reader, so the icon
    // also carries an accessible label -- `set_tooltip_text` alone is not
    // announced.
    if let Some(dir) = profile_dir {
        let failures = cordial_plugins::health::load(&cordial_plugins::health::path_in(dir));
        if let Some(failure) = failures.get(&id) {
            // **An update waiting for approval is not a failure.** It is the
            // reconciler declining to run a new version on a grant nobody
            // gave it (ADR-038), and the way out is the switches below, so
            // it gets the warning icon and no "Failed:" in front of it.
            let approval = cordial_plugins::health::is_approval_notice(&failure.message);
            let warning =
                gtk::Image::from_icon_name(if approval { "dialog-warning-symbolic" } else { "dialog-error-symbolic" });
            warning.add_css_class(if approval { "warning" } else { "error" });
            warning.set_tooltip_text(Some(&failure.message));
            let label = if approval { failure.message.clone() } else { format!("Failed: {}", failure.message) };
            warning.update_property(&[gtk::accessible::Property::Label(&label)]);
            expander.add_suffix(&warning);
        }
    }

    // A freshly installed plugin has never been granted anything (ADR-003's
    // default deny), so this button is reachable — and needed — the moment
    // the row appears, not only after a page reload.
    //
    // Not offered on a built-in one. Its directory is installed alongside the
    // binary and is not the user's to delete; a Remove that failed with a
    // permission error would be a control that looks live and refuses, and the
    // thing the user actually wants there is the switch below.
    if tier == Tier::BuiltIn {
        let tag = gtk::Label::new(Some("Built-in"));
        tag.add_css_class("dim-label");
        tag.add_css_class("caption");
        tag.set_valign(gtk::Align::Center);
        expander.add_suffix(&tag);
    }
    // Marked as what it is, in words: a development folder is not installed
    // anywhere, and a row that looked like the installed ones beside it would
    // suggest an uninstall and an update that do not exist.
    if tier == Tier::Development {
        let tag = gtk::Label::new(Some("Development"));
        tag.add_css_class("accent");
        tag.add_css_class("caption");
        tag.set_valign(gtk::Align::Center);
        expander.add_suffix(&tag);
    }
    // The gear, and only when the plugin declares something to configure —
    // GNOME's Extensions app does the same, and an extension with nothing to
    // set simply has no gear there. A permanently insensitive button would
    // read as broken rather than as "nothing here". ADR-020.
    //
    // Placed before Remove so the order down the row is configure-then-destroy,
    // and so the destructive control stays furthest from the one people press
    // often.
    // **The dialog itself, passed as one.** This used to take a
    // `&impl IsA<gtk::Window>` and downcast it to the preferences window to
    // reach `push_subpage`. That worked only because every caller happened to
    // pass the preferences window under a wider static type -- and it would
    // have failed *silently* the moment one did not, dropping the gear from
    // every plugin row with no error anywhere. An `AdwPreferencesDialog` is
    // not a `GtkWindow` at all, so the migration would have done exactly that.
    {
        let window = parent.clone();
        // `false`: Cordial has no plugin update detection, so nothing can
        // truthfully ask for the accent-coloured gear yet. Passing the literal
        // rather than omitting the argument keeps the state visible at the one
        // call site that will have to change when updates land.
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
        let window = window.clone();
        let profile_dir_for_remove = profile_dir.cloned();
        remove.connect_clicked(move |_| {
            // What the *profile* remembers, which uninstalling does not touch:
            // the settings chosen, the capabilities allowed, whether it was
            // switched off. The plugin's own files -- manifest, entry module,
            // assets, the flag layer it wrote -- all live in its installed
            // directory and go with it either way, so none of them are counted
            // here and none of them are what this checkbox is about.
            let footprint =
                profile_dir_for_remove.as_ref().map(|dir| plugin_data::footprint(dir, &id)).unwrap_or_default();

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

            // Only when there is something to delete. A permanently unticked
            // checkbox over nothing reads as a control that does not work,
            // which is the same reason the gear above appears only for a
            // plugin that declares preferences.
            let also_delete = (!footprint.is_empty()).then(|| {
                let label = if footprint.bytes > 0 {
                    format!("Also delete its settings and permissions ({})", plugin_data::human_bytes(footprint.bytes))
                } else {
                    // Grants and the off switch are single entries in documents
                    // shared by every plugin, so they weigh nothing worth
                    // quoting -- and a "0 bytes" on the label would read as
                    // "this does nothing".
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
            dialog.add_response("cancel", "Cancel");
            dialog.add_response("remove", "Remove");
            dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");

            let root = root.clone();
            let id = id.clone();
            let group = group.clone();
            let expander = expander.clone();
            let profile_for_forget = profile_dir_for_remove.clone();
            dialog.connect_response(None, move |dialog, response| {
                if response == "remove" {
                    match unpack::uninstall(&root, &id) {
                        Ok(()) => group.remove(&expander),
                        Err(e) => tracing::warn!(target: "plugins", "could not remove plugin {id}: {e}"),
                    }
                    // After the files, and only if asked. Ordered this way so a
                    // failure to delete the plugin does not silently take the
                    // user's settings with it -- uninstall is the thing they
                    // pressed the button for, and this is the extra.
                    if also_delete.as_ref().is_some_and(|c| c.is_active()) {
                        if let Some(dir) = profile_for_forget.as_ref() {
                            if let Err(e) = plugin_data::forget(dir, &id) {
                                tracing::warn!(target: "plugins", "could not delete {id}'s saved data: {e}");
                            }
                        }
                    }
                }
                dialog.close();
            });
            dialog.present(Some(&window));
        });
    }

    // The switch that used to be the whole row is now one child row among
    // several, so switching a plugin off sits beside — and does not
    // disturb — the capability switches it does not revoke.
    let enable_row = adw::SwitchRow::builder().title("Enabled").active(enabled).build();
    // Nothing here can stop a plugin that is already running: the plugin host
    // is not wired to a running client, and the shell is a separate process
    // from the instance in any case. The page used to say so in a paragraph at
    // the top of it; one line on the control it is about is where a user will
    // actually meet it.
    enable_row.set_subtitle("Takes effect the next time you press Roblox.");
    {
        let plugin = plugin.clone();
        let dir = profile_dir.cloned();
        let id = id.clone();
        let expander = expander.clone();
        enable_row.connect_active_notify(move |row| {
            let on = row.is_active();
            if let Some(dir) = &dir {
                if let Err(e) = enablement::set_enabled(dir, &id, on) {
                    // Reported rather than swallowed, and the row is put back
                    // to what is actually on disk: a switch that stays where
                    // the user left it while the file says otherwise is a lie
                    // the user has no way to see.
                    tracing::warn!(target: "plugins", "could not record that {id} is {}: {e}", if on { "on" } else { "off" });
                    row.set_active(!on);
                    return;
                }
            }
            refresh_plugin_subtitle(&expander, &plugin, dir.as_ref(), on, tier);
        });
    }
    expander.add_row(&enable_row);

    // One switch per capability the plugin actually requested — offering
    // one for something it never asked for would be a control with nothing
    // to grant. Collected as they are built so a built-in's first-appearance
    // consent prompt, in `consent`, can flip them on accept rather than duplicating
    // the grant-and-refresh logic each one already carries in its own
    // `connect_active_notify`.
    let mut cap_rows: Vec<(Capability, adw::SwitchRow)> = Vec::new();
    if plugin.requested.is_empty() {
        expander.add_row(&adw::ActionRow::builder().title("Requests no capabilities").build());
    } else if let Some(dir) = profile_dir {
        let granted_here = grants::load(&grants::path_in(dir)).get(&id).cloned().unwrap_or_default();
        // Read once per row build, the same moment grants and enablement
        // already are — see the Plugins page's own doc comment for why "as of
        // when the window opened" is the posture every control here takes.
        let refused_here = denials::load(&denials::path_in(dir)).get(&id).cloned().unwrap_or_default();
        for &cap in &plugin.requested {
            let cap_row = adw::SwitchRow::builder()
                .title(cap.name())
                .subtitle(capability_row_subtitle(cap, refused_here.contains(&cap)))
                .active(granted_here.contains(&cap))
                .build();
            cap_row.set_subtitle_lines(3);
            expander.add_row(&cap_row);
            cap_rows.push((cap, cap_row.clone()));

            let dir = dir.clone();
            let id = id.clone();
            let plugin = plugin.clone();
            let expander = expander.clone();
            let enable_row = enable_row.clone();
            cap_row.connect_active_notify(move |row| {
                let on = row.is_active();
                if let Err(e) = grants::set(&grants::path_in(&dir), &id, cap, on) {
                    tracing::warn!(target: "plugins", "could not record {id}'s {} grant: {e}", cap.name());
                    row.set_active(!on);
                    return;
                }
                if on {
                    // A denial recorded before this grant existed is no
                    // longer telling the user anything true -- the plugin
                    // will succeed the next time it asks -- so it is cleared
                    // the moment the capability is, rather than left to
                    // describe a state that has already changed underneath
                    // it. Best effort: a row that fails to update its own
                    // subtitle text is a cosmetic miss, not a reason to
                    // refuse a grant that was otherwise recorded correctly.
                    if let Err(e) = denials::clear(&denials::path_in(&dir), &id, cap) {
                        tracing::warn!(target: "plugins", "could not clear {id}'s recorded {} denial: {e}", cap.name());
                    }
                    row.set_subtitle(&capability_row_subtitle(cap, false));
                }
                refresh_plugin_subtitle(&expander, &plugin, Some(&dir), enable_row.is_active(), tier);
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

/// "Plugins" — a master switch, then what is installed, in the two tiers that
/// actually exist on disk.
///
/// **Modelled on GNOME's Extensions app, deliberately.** It solves the same
/// problem with the same materials: one switch that governs the lot with a
/// one-line caveat under it, System and User-Installed as separate lists, a
/// switch on every entry, and browsing for more somewhere else entirely. What
/// was here before was four groups deep in a page that opened with a paragraph
/// about which document enablement is stored in and which ADR decided that.
///
/// **Everything greys out rather than disappearing when the master switch is
/// off.** Hiding the lists would leave somebody unable to see what they have
/// installed, or to find the one plugin they wanted to check on, without first
/// turning plugins back on — and the state they are trying to reason about is
/// exactly the one where plugins are off.
/// Returns the page, the Installed group and the master switch, because "Get
/// Plugins" has to add a row to that exact group the moment an install
/// succeeds, and every group added to the page afterwards has to be governed
/// by that switch too. Handing the group
/// back is what keeps one `build_plugin_row` serving both — the alternative
/// this project has already been bitten by is a second, similar-looking row
/// built in the installer's callback that drifts from this one.
pub(super) struct PluginsPage {
    pub(super) page: adw::PreferencesPage,
    /// Holds installed and development plugins alike.
    pub(super) installed: adw::PreferencesGroup,
    pub(super) master: adw::SwitchRow,
}

/// Make `group` follow the "Use Plugins" switch: insensitive whenever it is
/// off, now and for any row added to the group later.
///
/// **A binding, not a closure that walks a list.** The switch used to grey two
/// groups by calling `set_sensitive` on them from its own handler, and every
/// group added to the page afterwards (installing from a file, the
/// marketplace, the development folders, the runtime download) was left out
/// because nobody remembered to extend the list: with plugins off, the page
/// still offered to install one. Sensitivity is inherited by a group's rows,
/// so governing the group covers a row added after the page is built.
fn govern(master: &adw::SwitchRow, group: &impl IsA<gtk::Widget>) {
    master.bind_property("active", group, "sensitive").sync_create().build();
}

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
    // A profile whose name will not resolve has no grants and no enablement
    // file to read, and the page still has to render. `None` here means every
    // row shows nothing allowed, which is what such a profile would in fact
    // give a plugin.
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();

    // ---- the master switch ------------------------------------------------
    // Named on the page, because permissions are per profile and the page gave
    // no sign of which one it meant. Somebody who allowed FPS Flex everything
    // it asked for under one profile, then opened this window under another,
    // was told "you have not allowed it to do anything yet" -- true, and
    // indistinguishable from the grant having failed. Grants stopped being
    // global on purpose; saying so costs one line.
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

    // ---- the interpreter, when the host has none ---------------------------
    //
    // **Shown only when it is missing**, because a row that is always there
    // asking you to download something is noise on every other machine. Arch
    // packages `deno`, as an optional dependency of Cordial; Fedora and Debian have
    // no such package, and inside the Flatpak there is no host to install one
    // on at all -- so for most installs this row is the only route a plugin
    // has to ever run. See `cordial_update::deno`.
    if !cordial_plugins::sandbox::interpreter_present() {
        let group = adw::PreferencesGroup::builder().title("Plugin runtime").build();
        let row = adw::ActionRow::builder()
            .title("Deno is not installed")
            .subtitle("Plugins are Deno programs. Cordial can fetch it, about 39 MB, once.")
            .build();
        let button = gtk::Button::with_label("Download");
        button.add_css_class("suggested-action");
        button.set_valign(gtk::Align::Center);
        row.add_suffix(&button);
        group.add(&row);
        govern(&master, &group);
        page.add(&group);

        let row_for_click = row.clone();
        button.connect_clicked(move |button| {
            let Some(dir) = cordial_plugins::sandbox::managed_deno_dir() else {
                row_for_click.set_subtitle("There is no data directory to install into.");
                return;
            };
            button.set_sensitive(false);
            // **On this thread, pumping, rather than on a worker.**
            // `install.rs` states the house position for the 115 MB engine
            // extraction: the calling thread is the one GTK draws on, and a
            // worker plus the two states it needs costs more than the freeze
            // -- "if that stops being true, this is the place to move". A
            // network download of 39 MB does cross that line for *progress*,
            // because it is seconds on this connection and minutes on a bad
            // one, but not for a worker: pumping the main context from inside
            // the progress callback keeps the window drawing without a second
            // state machine to get wrong.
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
    }

    // ---- built-in ---------------------------------------------------------
    let builtin_group = adw::PreferencesGroup::builder().title("Built-In").build();
    let consent = BuiltinConsent::new(parent, &master, profile_dir.as_ref());
    if system.is_empty() {
        // Said rather than left as an empty group, and said without naming the
        // path: a user who has never installed Cordial from a package has no
        // built-in plugins and does not need to know where they would live.
        builtin_group.add(&adw::ActionRow::builder().title("None").build());
    } else {
        for plugin in &system {
            let row = build_plugin_row(
                parent,
                plugin,
                profile_dir.as_ref(),
                &system_root,
                &builtin_group,
                Tier::BuiltIn,
                Some(&consent),
            );
            builtin_group.add(&row);
        }
    }
    consent.wire(parent);

    // ---- user-installed, and the folders being developed ------------------
    //
    // One list. A plugin loaded from a working folder has a switch, permissions
    // and a health line like any other, and a person looking for it does not
    // know it is kept somewhere different. It sits after the installed ones and
    // says "Development" on its row.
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

    // A user plugin that was dropped for sharing a built-in id is the one thing
    // on this page a user cannot see the cause of: the plugin is on disk, it
    // parses, and it is simply not in either list. `flags::collect` reports the
    // same collision on stdout, which is no use to somebody in a settings
    // window.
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
        master.connect_active_notify(move |row| {
            let on = row.is_active();
            if let Some(dir) = &dir {
                if let Err(e) = enablement::set_plugins_allowed(dir, on) {
                    // Put back to what is on disk, the same posture the
                    // per-plugin switch takes: a switch resting somewhere the
                    // file disagrees with is a lie the user cannot see. The
                    // groups follow the switch, so they are put back with it.
                    tracing::warn!(target: "plugins", "could not record that plugins are {}: {e}", if on { "on" } else { "off" });
                    row.set_active(!on);
                }
            }
        });
    }
    if profile_dir.is_none() {
        master.set_sensitive(false);
        master.set_subtitle("This profile's directory could not be read, so nothing can be saved.");
    }

    PluginsPage { page, installed: user_group, master }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manifest built for this test and nowhere near the UI. The distinction
    /// matters here more than it usually would: a fixture that could reach the
    /// plugins page is how that page came to be listing software nobody had
    /// installed, requesting capabilities nobody had granted.
    pub(super) fn fixture(json: &str) -> Plugin {
        manifest::parse(json, std::path::Path::new("/fixture")).expect("well-formed test manifest")
    }

    fn granted(names: &[&str]) -> BTreeSet<Capability> {
        names.iter().map(|n| Capability::parse(n).expect("a real capability name")).collect()
    }

    #[test]
    fn a_plugin_with_nothing_approved_is_not_described_as_off() {
        // The state the owner asked not to be collapsed into "off": installed,
        // switched on, and inert because ADR-003 starts everything at nothing.
        // A user in this state has to be told to approve something, not to
        // toggle a switch that is already where they want it.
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
        // `capability_description` is matched exhaustively over
        // `Capability`, so the compiler already refuses a variant added there
        // and missed here — this is the other half: that no arm quietly
        // returns an empty or placeholder string a real checkbox would show
        // blank.
        for cap in Capability::all() {
            let text = capability_description(*cap);
            assert!(!text.trim().is_empty(), "{cap} has no description");
            assert!(text.len() > 10, "{cap}'s description is too short to be real prose: {text:?}");
        }
    }

    #[test]
    fn a_user_plugin_may_not_shadow_a_built_in_one_and_the_page_can_say_which() {
        // The rule `flags::collect` enforces on the flag layers, enforced the
        // same way on what the window lists -- and, unlike `collect`, reported
        // somewhere the person affected will see it. A user plugin that simply
        // vanished from the list is indistinguishable from one that failed to
        // install.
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
}

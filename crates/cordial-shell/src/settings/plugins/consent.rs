//! What a profile is asked about built-in plugins' permissions when it first meets them.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::prelude::*;

use std::collections::BTreeSet;

use cordial_plugins::capability::Capability;
use cordial_plugins::consent;
use cordial_plugins::grants;
use cordial_plugins::manifest::Plugin;

use super::{refresh_plugin_subtitle, Tier};

/// One built-in plugin's row, as the first-appearance question needs to see it.
pub(super) struct BuiltinEntry {
    pub(super) plugin: Plugin,
    pub(super) expander: adw::ExpanderRow,
    pub(super) enable_row: adw::SwitchRow,
    pub(super) cap_rows: Vec<(Capability, adw::SwitchRow)>,
}

struct ConsentState {
    /// Weak, because the dialog owns the closures that own this state. A
    /// strong reference back would keep Settings alive after it was closed.
    parent: glib::WeakRef<adw::PreferencesDialog>,
    master: adw::SwitchRow,
    profile_dir: Option<PathBuf>,
    entries: RefCell<Vec<BuiltinEntry>>,
    /// Whether a question is on screen. A second one waits for the first.
    showing: Cell<bool>,
}

/// The one owner of every built-in plugin's first-appearance consent question.
///
/// **One owner, because each row asking for itself is what stacked six
/// dialogs.** Every built-in row used to build its own `AlertDialog` as the
/// page was constructed, and the page is constructed when Settings opens, on
/// whichever tab the user came for. A fresh profile therefore met a wall of
/// permission dialogs over the Roblox tab, for plugins it had not looked at,
/// one of which (`fps-flex`) was not even switched on. ADR-021's own argument
/// against the third prompt applies to the fourth: a question put that many
/// times is answered by reflex, which is a dialog that is no longer protecting
/// anything.
///
/// So rows register here and nothing asks until the question is due:
///
/// * only while the Plugins page is the one on screen, because that is where
///   somebody can see what is being asked about;
/// * only while Use Plugins is on, since with it off nothing runs;
/// * only for built-ins that are switched on ([`consent::builtin_due`]), and
///   again when one is switched on later;
/// * and **in a single dialog** for however many are due, never a stack and
///   never a run of them. Allowing is still the user's click, and the dialog
///   says which plugins it covers and how to allow only some.
///
/// ADR-003's default deny is untouched: grants are written only by the allow
/// response, through the same switches the rows already have. ADR-021 records
/// the rule and why shipping the permissions granted was rejected.
#[derive(Clone)]
pub(super) struct BuiltinConsent(Rc<ConsentState>);

impl BuiltinConsent {
    pub(super) fn new(parent: &adw::PreferencesDialog, master: &adw::SwitchRow, profile_dir: Option<&PathBuf>) -> Self {
        Self(Rc::new(ConsentState {
            parent: parent.downgrade(),
            master: master.clone(),
            profile_dir: profile_dir.cloned(),
            entries: RefCell::new(Vec::new()),
            showing: Cell::new(false),
        }))
    }

    pub(super) fn register(&self, entry: BuiltinEntry) {
        // Switching a built-in on is the moment its question may become due,
        // and the only one for a plugin that ships off.
        let weak = Rc::downgrade(&self.0);
        entry.enable_row.connect_active_notify(move |_| offer_soon(&weak));
        self.0.entries.borrow_mut().push(entry);
    }

    /// Connect the moments the question can become due. Called once, after
    /// every row has registered.
    pub(super) fn wire(&self, parent: &adw::PreferencesDialog) {
        // Held strongly by the dialog's own handlers, which is what keeps this
        // state alive for exactly as long as Settings is.
        let strong = self.clone();
        parent.connect_visible_page_name_notify(move |_| offer_soon(&Rc::downgrade(&strong.0)));
        // Settings opened straight onto the Plugins page names it visible
        // before it is on screen, so the first look happens at map.
        let strong = self.clone();
        parent.connect_map(move |_| offer_soon(&Rc::downgrade(&strong.0)));
        let weak = Rc::downgrade(&self.0);
        self.0.master.connect_active_notify(move |_| offer_soon(&weak));
    }

    /// Put the question, if it is due and nothing else is on screen.
    fn offer(&self) {
        let state = &self.0;
        if state.showing.get() {
            return;
        }
        // Nowhere to record having asked, and nowhere to grant into: the same
        // posture the capability switches take for an unresolvable profile.
        let Some(dir) = &state.profile_dir else { return };
        let Some(parent) = state.parent.upgrade() else { return };
        if !parent.is_mapped() || parent.visible_page_name().as_deref() != Some("plugins") || !state.master.is_active()
        {
            return;
        }

        let seen_path = consent::seen_path_in(dir);
        let granted = grants::load(&grants::path_in(dir));
        let none = BTreeSet::new();
        let entries = state.entries.borrow();
        let due: Vec<(usize, consent::Prompt)> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let id = &e.plugin.manifest.id;
                consent::builtin_due(
                    &e.plugin,
                    e.enable_row.is_active(),
                    granted.get(id).unwrap_or(&none),
                    consent::has_been_asked(&seen_path, id),
                )
                .map(|prompt| (i, prompt))
            })
            .collect();
        if due.is_empty() {
            return;
        }

        let prompts: Vec<consent::Prompt> = due.iter().map(|(_, p)| p.clone()).collect();
        let (heading, body) = builtin_consent_text(&prompts);
        let dialog = adw::AlertDialog::builder().heading(heading).body(body).build();
        dialog.add_response("skip", "Not now");
        dialog.add_response("allow", "Allow");
        dialog.set_response_appearance("allow", adw::ResponseAppearance::Suggested);
        // The safe answer survives Escape, exactly as it does for a user
        // install: ADR-003's default deny has to hold even when the dialog is
        // dismissed rather than answered.
        dialog.set_default_response(Some("skip"));
        dialog.set_close_response("skip");

        // **Recorded when it is asked, not when it is answered.** Recording in
        // the response handler asked again on every visit whenever the user
        // closed Settings with the question open, and flipping a capability
        // switch is not an answer to it. A declined question grants nothing and
        // simply does not nag.
        let ids: Vec<&str> = due.iter().map(|(i, _)| entries[*i].plugin.manifest.id.as_str()).collect();
        for id in &ids {
            if let Err(e) = consent::mark_asked(&seen_path, id) {
                tracing::warn!(target: "plugins", "could not record that {id} has been asked about: {e}");
            }
        }
        tracing::debug!(target: "plugins", "consent dialog presented for built-ins {ids:?}");

        state.showing.set(true);
        let indices: Vec<usize> = due.iter().map(|(i, _)| *i).collect();
        let this = self.clone();
        let dir = dir.clone();
        dialog.connect_response(None, move |dialog, response| {
            if response == "allow" {
                // Each row's own `connect_active_notify` already does exactly
                // what accepting means -- write the grant, clear any stale
                // denial, refresh the summary -- so flipping the switch is the
                // grant, not a shortcut around it.
                let entries = this.0.entries.borrow();
                for &i in &indices {
                    let e = &entries[i];
                    for (_, row) in &e.cap_rows {
                        row.set_active(true);
                    }
                    refresh_plugin_subtitle(
                        &e.expander,
                        &e.plugin,
                        Some(&dir),
                        e.enable_row.is_active(),
                        Tier::BuiltIn,
                    );
                }
            }
            this.0.showing.set(false);
            dialog.close();
            // Something may have been switched on while this was up.
            offer_soon(&Rc::downgrade(&this.0));
        });
        drop(entries);
        dialog.present(Some(&parent));
    }
}

/// Run [`BuiltinConsent::offer`] once the handler that asked has returned, so a
/// switch or a page change finishes before a dialog goes up over it.
fn offer_soon(state: &std::rc::Weak<ConsentState>) {
    let weak = state.clone();
    glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            BuiltinConsent(state).offer();
        }
    });
}

/// The heading and body of the first-appearance dialog for the built-ins that
/// are due: a single plugin gets its own wording, several share one dialog.
fn builtin_consent_text(prompts: &[consent::Prompt]) -> (String, String) {
    if let [one] = prompts {
        return (one.heading(), consent_body_for_builtin(one));
    }
    let mut body = String::new();
    for prompt in prompts {
        body.push_str(&prompt.name);
        body.push('\n');
        for effect in &prompt.effects {
            body.push_str("• ");
            body.push_str(effect.description);
            body.push('\n');
        }
        body.push('\n');
    }
    body.push_str(
        "These come with Cordial. Each one's own Enabled switch below governs whether it runs \
         at all, separately from this — allowing something here does not turn it on, and \
         refusing it does not turn it off. Allow covers every plugin listed. To allow only \
         some, choose Not now and use the switches on each plugin's row. You can change any \
         of these permissions at any time.",
    );
    ("Built-in plugins will be able to:".to_string(), body)
}

/// The body of a built-in's first-appearance prompt: the same itemised
/// effects `consent_body` lists for a user install, closed with a line that
/// is actually true of a built-in.
///
/// **Why this is not `consent_body`.** `Prompt::footer` says "It starts
/// switched off" whenever the plugin has code — right for something a user
/// just chose to install, and wrong here: a built-in ships enabled by default
/// unless it is one of `enablement::SHIPS_DISABLED`, and by the time this
/// profile's Plugins page is first opened it may already have been running,
/// silently denied, for as long as the profile has existed. Reusing that
/// sentence verbatim would tell the user something false about a plugin that
/// might be running at that exact moment — the failure AGENTS.md's rule about
/// a comment that lies exists to rule out, applied here to a dialog instead.
fn consent_body_for_builtin(prompt: &consent::Prompt) -> String {
    let mut out = String::new();
    for effect in &prompt.effects {
        out.push_str("• ");
        out.push_str(effect.description);
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(
        "This comes with Cordial. Its own Enabled switch below governs whether it runs at all, \
         separately from this — allowing something here does not turn it on, and refusing it \
         does not turn it off. You can change any of these permissions at any time.",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::plugins::tests::fixture;

    #[test]
    fn the_builtin_consent_body_does_not_claim_it_starts_switched_off() {
        // The whole reason `consent_body_for_builtin` exists rather than
        // reusing `consent_body` outright: a built-in ships enabled by
        // default (`enablement::SHIPS_DISABLED` is the only exception) and
        // may already have been running, denied, for as long as the profile
        // has existed. "It starts switched off" would be false of exactly
        // the plugin this dialog exists to explain.
        let plugin = fixture(
            r#"{"id":"discord-presence","name":"Discord Presence","entry":"main.ts",
                "capabilities":["presence.set","log"]}"#,
        );
        let consent::Verdict::Ask(prompt) = consent::verdict(&plugin) else { panic!("code must be asked about") };
        let body = consent_body_for_builtin(&prompt);
        assert!(!body.contains("starts switched off"), "{body}");
        assert!(body.contains(Capability::PresenceSet.consequence()), "{body}");
        assert!(body.contains("Enabled switch"), "{body}");
    }

    #[test]
    fn several_due_built_ins_share_one_dialog_that_names_each_and_says_how_to_allow_some() {
        // The stack of six was one dialog per plugin. Several due at once are
        // one dialog now, so it has to say whose permissions it covers, or
        // Allow would be a grant the user could not attribute, and how to
        // allow fewer than all.
        let ask = |json: &str| {
            let consent::Verdict::Ask(p) = consent::verdict(&fixture(json)) else { panic!("asks") };
            p
        };
        let a = ask(r#"{"id":"a","name":"Alpha","entry":"m.ts","capabilities":["presence.set"]}"#);
        let b = ask(r#"{"id":"b","name":"Beta","entry":"m.ts","capabilities":["flags.write"]}"#);

        let (heading, body) = builtin_consent_text(&[a.clone(), b]);
        assert!(heading.starts_with("Built-in plugins"), "{heading}");
        assert!(body.contains("Alpha") && body.contains("Beta"), "{body}");
        assert!(body.contains(Capability::PresenceSet.consequence()), "{body}");
        assert!(body.contains(Capability::FlagsWrite.consequence()), "{body}");
        assert!(body.contains("Not now"), "must say how to allow only some: {body}");
        assert!(!body.contains("starts switched off"), "{body}");

        // One plugin keeps its own wording.
        let (heading, _) = builtin_consent_text(&[a]);
        assert_eq!(heading, "Alpha will be able to:");
    }

    #[test]
    fn a_built_in_that_has_never_been_asked_is_not_marked_seen() {
        // `maybe_prompt_builtin_consent` itself needs a display to exercise
        // end to end; this pins the guard it reads before ever building a
        // dialog, the same way the rest of this file tests the logic around
        // GTK widgets rather than the widgets themselves.
        let dir = std::env::temp_dir().join("cordial-settings-builtin-consent-unseen");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!consent::has_been_asked(&consent::seen_path_in(&dir), "discord-presence"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

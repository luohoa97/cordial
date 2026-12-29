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

/// The one owner of built-in plugins' first-appearance consent questions: rows
/// each asking stacked a dialog per built-in, answered by reflex (ADR-021).
/// Rows register here and one dialog asks for whatever is due, only while the
/// Plugins page is on screen, Use plugins is on and the built-in is switched on
/// ([`consent::builtin_due`]). Grants are written only on Allow, through the
/// rows' switches (ADR-003).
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

        // Recorded when asked, not when answered, or closing Settings with the
        // question open asks again every visit. Declining grants nothing.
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
        dialog.connect_response(None, move |_, response| {
            if response == "allow" {
                // Flipping the switch is the grant: its `on_switched` handler
                // writes it, clears the stale denial and refreshes the row.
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
        if let Some(ways) = prompt.outbound() {
            body.push_str(&ways);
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

/// A built-in's consent prompt body. Not `consent_body`, whose "It starts
/// switched off" is false here: a built-in ships enabled unless in
/// `enablement::SHIPS_DISABLED` and may already have been running, denied.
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
    if let Some(ways) = prompt.outbound() {
        out.push_str(&ways);
        out.push_str("\n\n");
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
        // A built-in may already have been running, so "It starts switched off"
        // would be false of it.
        let plugin = fixture(
            r#"{"id":"discord-presence","name":"Discord Presence","entry":"main.ts",
                "capabilities":["presence.set","log"]}"#,
        );
        let consent::Verdict::Ask(prompt) = consent::verdict(&plugin) else { panic!("code must be asked about") };
        let body = consent_body_for_builtin(&prompt);
        assert!(!body.contains("starts switched off"), "{body}");
        assert!(body.contains(Capability::PresenceSet.consequence()), "{body}");
        assert!(body.contains("out through your Discord status."), "{body}");
        assert!(body.contains("Enabled switch"), "{body}");
    }

    #[test]
    fn several_due_built_ins_share_one_dialog_that_names_each_and_says_how_to_allow_some() {
        // One dialog covers several plugins, so it must say whose permissions
        // it covers and how to allow fewer.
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
        // Each plugin's own ways out, not the sum of them.
        assert!(body.contains("out through your Discord status.\n"), "{body}");
        assert!(body.contains("out through Roblox's own settings.\n"), "{body}");
        assert!(body.contains("Not now"), "must say how to allow only some: {body}");
        assert!(!body.contains("starts switched off"), "{body}");

        // One plugin keeps its own wording.
        let (heading, _) = builtin_consent_text(&[a]);
        assert_eq!(heading, "Alpha will be able to:");
    }

    #[test]
    fn a_built_in_that_has_never_been_asked_is_not_marked_seen() {
        // Pins the guard read before any dialog, since building one needs a
        // display.
        let dir = std::env::temp_dir().join("cordial-settings-builtin-consent-unseen");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!consent::has_been_asked(&consent::seen_path_in(&dir), "discord-presence"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! What the user is asked at install, and when they are asked nothing
//! ([ADR-021](../../../docs/adr/ADR-021-everything-is-a-plugin.md)).
//!
//! **A plugin with no code and no capabilities gets no prompt**: prompting for every import
//! teaches people to dismiss the one that matters. Code starts disabled whatever the answer
//! ([`crate::enablement`]). Capabilities are spelled out as effects
//! ([`Capability::consequence`]), never as `flags.write` or "wants to run code".

use crate::capability::Capability;
use crate::manifest::Plugin;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Why a plugin needs asking about, or the fact that it does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to run and nothing it could reach. Install it and say so; do
    /// not interrupt.
    Silent,
    /// There is code, or there are capabilities, or both. Show [`Prompt`].
    Ask(Prompt),
}

/// What the install dialog says. Data, not a formatted string, so the shell draws it with its own
/// escaping (ADR-020): a manifest supplies a name and capability names, and every sentence comes
/// from Cordial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// The plugin's display name, falling back to its id.
    pub name: String,
    pub id: String,
    /// Whether this plugin has an entry module. Governs the closing line,
    /// because "it will start switched off" is only true of something that
    /// could start at all.
    pub has_code: bool,
    /// One line per capability: the capability, and what granting it lets the
    /// plugin do. In the enum's own order, so two plugins asking for the same
    /// things list them the same way.
    pub effects: Vec<Effect>,
}

/// One capability, as a person reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    pub capability: Capability,
    pub description: &'static str,
}

impl Prompt {
    /// [`outbound`] for everything this prompt covers.
    pub fn outbound(&self) -> Option<String> {
        outbound(self.effects.iter().map(|e| e.capability))
    }

    /// The heading. Says what the plugin will be *able* to do, not what it
    /// wants — "wants" invites the reader to grant it out of politeness.
    pub fn heading(&self) -> String {
        if self.effects.is_empty() {
            format!("{} runs code, and asks for no permissions.", self.name)
        } else {
            format!("{} will be able to:", self.name)
        }
    }

    /// The closing line, which is the one that stops the dialog reading as a
    /// gate. A user who clicks through has still not started anything.
    pub fn footer(&self) -> &'static str {
        if self.has_code {
            "It starts switched off. Turn it on from the Plugins page when you want it to run. \
             You can change any of these permissions there too, at any time."
        } else {
            "You can change any of these permissions from the Plugins page at any time."
        }
    }
}

/// The ways out that `capabilities` add up to, as one sentence, or `None`. A settings page
/// can ask for anything, so what matters is whether the answer can leave
/// ([ADR-096](../../../docs/adr/ADR-096-plugin-pages.md)).
pub fn outbound(capabilities: impl IntoIterator<Item = Capability>) -> Option<String> {
    let mut ways: Vec<&str> = Vec::new();
    for way in capabilities.into_iter().filter_map(Capability::outbound) {
        if !ways.contains(&way) {
            ways.push(way);
        }
    }
    let last = ways.pop()?;
    let list = if ways.is_empty() { last.to_string() } else { format!("{} and {last}", ways.join(", ")) };
    Some(format!("It could send what you enter in its settings out through {list}."))
}

/// Whether installing `plugin` should ask, and what. Gated on what the manifest holds, never on
/// which import button was pressed.
pub fn verdict(plugin: &Plugin) -> Verdict {
    if !plugin.has_code() && plugin.requested.is_empty() {
        return Verdict::Silent;
    }
    let name = if plugin.manifest.name.is_empty() { plugin.manifest.id.clone() } else { plugin.manifest.name.clone() };
    Verdict::Ask(Prompt {
        name,
        id: plugin.manifest.id.clone(),
        has_code: plugin.has_code(),
        // The enum's order (`BTreeSet`), not the manifest's, so a manifest cannot put the
        // alarming one last.
        effects: plugin.requested.iter().map(|c| Effect { capability: *c, description: c.consequence() }).collect(),
    })
}

/// Whether a fresh install should be written into `plugin-enabled.json` as off. **A plugin
/// with code starts disabled**, or, since absence means enabled, OK on the prompt would
/// both grant and start it.
pub fn starts_disabled(plugin: &Plugin) -> bool {
    plugin.has_code()
}

/// A built-in's first-appearance question, if due: the plugin is switched on (one that is
/// off has nothing to be silently denied), this profile has not been asked, and something
/// it requested is not granted. Writes no grant.
pub fn builtin_due(plugin: &Plugin, enabled: bool, granted: &BTreeSet<Capability>, asked: bool) -> Option<Prompt> {
    if asked || !enabled {
        return None;
    }
    if plugin.requested.iter().all(|c| granted.contains(c)) {
        return None;
    }
    match verdict(plugin) {
        Verdict::Ask(prompt) => Some(prompt),
        Verdict::Silent => None,
    }
}

/// Where a profile records which built-ins it has been asked about (ADR-013), since a
/// built-in has no install moment. Not the answer: declining is complete, not pending.
pub fn seen_path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("plugin-consent-seen.json")
}

fn load_seen(path: &Path) -> BTreeSet<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Whether `id` has already been asked about in this profile. A missing or malformed file reads as
/// not asked: an extra prompt is the harmless way to be wrong.
pub fn has_been_asked(path: &Path, id: &str) -> bool {
    load_seen(path).contains(id)
}

/// Record that `id` has been asked about, whichever way it was answered.
pub fn mark_asked(path: &Path, id: &str) -> std::io::Result<()> {
    let mut seen = load_seen(path);
    if !seen.insert(id.to_string()) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text =
        serde_json::to_string_pretty(&seen).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests;

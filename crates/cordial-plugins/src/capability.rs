//! What a plugin is allowed to do, and nothing else.
//!
//! Capabilities are named, granted per plugin and checked at the point of use. The list is closed:
//! none means "anything", so there is no `process.spawn`, filesystem path or memory access
//! ([ADR-003](../../../docs/adr/ADR-003-plugin-isolation.md)). A new one names a narrow effect,
//! never the access that would let a plugin arrange the effect itself.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    /// Read the resolved FastFlag set, including which layer set each value.
    FlagsRead,
    /// Contribute flags. Startup flags land in the plugin's own `flags.json` and
    /// take effect at the next launch; see ADR-005 for why that is not the same
    /// surface as changing one live.
    FlagsWrite,
    /// Change a `DFFlag`/`DFInt`/`DFString` while the client runs. Deliberately
    /// distinct from `FlagsWrite`: the static families cannot be changed live at
    /// all, and an API that accepted them here would silently do nothing.
    FlagsWriteDynamic,
    /// Emit log lines into Cordial's own output.
    Log,
    /// Observe client lifecycle events — launch, ready, shutdown.
    LifecycleRead,
    /// Read which experience and server the user is in, and as which user id.
    ///
    /// Separate from `LifecycleRead`: a plugin granted that for a Discord status must not get a
    /// picture of the user's evening with it. See [`crate::state::SessionState`] for what is left
    /// out.
    StateRead,
    /// Publish Discord Rich Presence.
    ///
    /// The effect, not the channel (ADR-007): Cordial owns the IPC socket, and the plugin cannot
    /// find it, read Discord's state or send arbitrary frames. Privacy-relevant.
    PresenceSet,
    /// Post a desktop notification through the freedesktop portal. Cordial owns the D-Bus
    /// connection: a plugin holding the bus could talk to every service on it.
    NotifySend,
    /// Open a URL in the user's browser, through the portal. `http` and `https` only, so it cannot
    /// reach `file://` or another registered handler.
    UrlOpen,
    /// Register one directory the plugin owns, checked ahead of the APK for a name match
    /// ([ADR-010](../../../docs/adr/ADR-010-plugin-asset-overlays.md)). It can neither write into
    /// the APK or anything extracted from it, nor read outside that root.
    AssetsOverride,
    /// Read the plugin's own settings document.
    ///
    /// Cordial holds the file (ADR-007). Which plugin's it is comes from Cordial's record of the
    /// process on the pipe, never from the request.
    SettingsRead,
    /// Replace the plugin's own settings document. Split from `SettingsRead`, so reading
    /// configuration does not imply being able to discard it.
    SettingsWrite,
    /// Register event types under the plugin's own namespace. See ADR-006.
    ///
    /// Separate from `EventsPublish`: declaring is what lets the registry check a type's origin.
    EventsDeclare,
    /// Broadcast on an event type the plugin declared, and only inside that namespace, so it
    /// cannot impersonate another plugin's events.
    EventsPublish,
    /// Receive events, including ones other plugins declared. Hearing is a lesser power than being
    /// believed, so it is separate from publishing.
    EventsSubscribe,
}

impl Capability {
    /// The wire name, which is what appears in a manifest.
    pub fn name(self) -> &'static str {
        match self {
            Capability::FlagsRead => "flags.read",
            Capability::FlagsWrite => "flags.write",
            Capability::FlagsWriteDynamic => "flags.write.dynamic",
            Capability::Log => "log",
            Capability::LifecycleRead => "lifecycle.read",
            Capability::StateRead => "state.read",
            Capability::PresenceSet => "presence.set",
            Capability::NotifySend => "notify.send",
            Capability::UrlOpen => "url.open",
            Capability::AssetsOverride => "assets.override",
            Capability::SettingsRead => "settings.read",
            Capability::SettingsWrite => "settings.write",
            Capability::EventsDeclare => "events.declare",
            Capability::EventsPublish => "events.publish",
            Capability::EventsSubscribe => "events.subscribe",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "flags.read" => Capability::FlagsRead,
            "flags.write" => Capability::FlagsWrite,
            "flags.write.dynamic" => Capability::FlagsWriteDynamic,
            "log" => Capability::Log,
            "lifecycle.read" => Capability::LifecycleRead,
            "state.read" => Capability::StateRead,
            "presence.set" => Capability::PresenceSet,
            "notify.send" => Capability::NotifySend,
            "url.open" => Capability::UrlOpen,
            "assets.override" => Capability::AssetsOverride,
            "settings.read" => Capability::SettingsRead,
            "settings.write" => Capability::SettingsWrite,
            "events.declare" => Capability::EventsDeclare,
            "events.publish" => Capability::EventsPublish,
            "events.subscribe" => Capability::EventsSubscribe,
            _ => return None,
        })
    }

    /// What granting this lets the plugin do, in the second person, with its limit stated.
    ///
    /// Here beside the enum, not in the shell, so a variant cannot be added without one. Each says
    /// the effect, then what somebody would be annoyed to discover later.
    pub fn consequence(self) -> &'static str {
        match self {
            Capability::FlagsRead => {
                "See which Roblox and Cordial settings are in effect, and which layer set each one. \
                 Reading only."
            }
            // Not "change some Roblox settings", which would mislead (ADR-020): the plugin layers
            // reach any `Cordial`-prefixed key, the graphics backend and present mode included,
            // and every future one.
            Capability::FlagsWrite => {
                "Change how Cordial itself renders and behaves. Sets Roblox FastFlags, and also \
                 Cordial's own settings including the graphics backend and present mode. Takes \
                 effect at the next launch. Your own choices in Settings still win."
            }
            Capability::FlagsWriteDynamic => {
                "Change a dynamic Roblox setting while you are playing, without a restart. Static \
                 settings are read once at startup and cannot be changed this way."
            }
            Capability::Log => {
                "Write lines into Cordial's own log. It stays on this machine unless you send somebody the log."
            }
            // The words follow what the *payloads* carry: the profile name (user-chosen, often
            // naming the account) and the Roblox build, not only timings (ADR-007). No "becomes
            // ready": nothing publishes `client.ready`, and a prompt must not promise it.
            Capability::LifecycleRead => {
                "Know when the client starts and stops, which of your profiles is running, and \
                 which Roblox build it loaded. Not what you play."
            }
            // The honest summary is not "read session state" but that the plugin can see what you
            // are doing.
            Capability::StateRead => {
                "See what you are playing: which experience, which server, and your Roblox user \
                 id. Reading only, and only while the client is running."
            }
            // ADR-007 calls this out as privacy-relevant and says the UI
            // should state what it publishes rather than merely that it is on.
            Capability::PresenceSet => {
                "Publish what you are playing to Discord, where your friends can see it. Cordial \
                 owns the connection; the plugin decides what it says."
            }
            Capability::NotifySend => "Show you desktop notifications.",
            Capability::UrlOpen => {
                "Open a web page in your browser. Only http and https addresses, and only when the \
                 plugin asks — it cannot browse on its own."
            }
            // The second sentence matters (ADR-010): a smaller or missing hitbox mesh is an
            // advantage, Cordial does not detect it, and the user is the one deciding.
            Capability::AssetsOverride => {
                "Replace Roblox's own textures, sounds, fonts and models with files it supplies. \
                 Nothing is written into Roblox's files and removing the plugin puts the originals \
                 back. Replacing a model can change more than appearance, and Cordial does not \
                 check which is which. It does not work with the macOS client."
            }
            Capability::SettingsRead => "Read what it previously saved for itself. Its own data only.",
            Capability::SettingsWrite => {
                "Replace what it saved for itself, including discarding all of it. Its own data only."
            }
            Capability::EventsDeclare => "Announce the kinds of message it can send to other plugins.",
            Capability::EventsPublish => {
                "Send messages to other plugins, under its own name only — it cannot speak as \
                 another plugin."
            }
            Capability::EventsSubscribe => "Receive messages other plugins send, including ones it did not declare.",
        }
    }

    /// Where granting this lets the plugin send something, in words that finish "it could send what
    /// you enter in its settings out through". `None` when what it does stays with the user.
    ///
    /// An exhaustive match, so a new capability has to be placed. What was decided about each, and
    /// why notifications and overlays are not here, is in
    /// [ADR-096](../../../docs/adr/ADR-096-plugin-pages.md).
    pub fn outbound(self) -> Option<&'static str> {
        match self {
            // A text flag can hold an address that Roblox then contacts.
            Capability::FlagsWrite | Capability::FlagsWriteDynamic => Some("Roblox's own settings"),
            Capability::PresenceSet => Some("your Discord status"),
            Capability::UrlOpen => Some("web pages it opens in your browser"),
            // Declaring counts: another plugin can find out which names exist.
            Capability::EventsDeclare | Capability::EventsPublish => Some("messages to other plugins"),
            Capability::FlagsRead
            | Capability::Log
            | Capability::LifecycleRead
            | Capability::StateRead
            | Capability::NotifySend
            | Capability::AssetsOverride
            | Capability::SettingsRead
            | Capability::SettingsWrite
            | Capability::EventsSubscribe => None,
        }
    }

    /// Every capability, so a UI can present the full set rather than a
    /// hand-maintained copy that drifts.
    pub fn all() -> &'static [Capability] {
        &[
            Capability::FlagsRead,
            Capability::FlagsWrite,
            Capability::FlagsWriteDynamic,
            Capability::Log,
            Capability::LifecycleRead,
            Capability::StateRead,
            Capability::PresenceSet,
            Capability::NotifySend,
            Capability::UrlOpen,
            Capability::AssetsOverride,
            Capability::SettingsRead,
            Capability::SettingsWrite,
            Capability::EventsDeclare,
            Capability::EventsPublish,
            Capability::EventsSubscribe,
        ]
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_capability_round_trips_through_its_wire_name() {
        // `name`, `parse` and `all` are hand-kept lists. A variant missing from `parse` would have
        // its grants refused as unknown.
        for c in Capability::all() {
            assert_eq!(Capability::parse(c.name()), Some(*c), "{c} does not parse back");
        }
        let names: BTreeSet<&str> = Capability::all().iter().map(|c| c.name()).collect();
        assert_eq!(names.len(), Capability::all().len(), "two capabilities share a wire name");
    }

    #[test]
    fn every_capability_says_what_it_actually_does() {
        // The compiler catches a missing arm; this catches an empty one.
        for c in Capability::all() {
            let text = c.consequence();
            assert!(!text.is_empty(), "{c} has no description");
            assert!(text.ends_with('.'), "{c}: a description is a sentence, not a label: {text:?}");
            // Only dotted names: `log` is an ordinary word the text may use.
            if c.name().contains('.') {
                assert!(
                    !text.contains(c.name()),
                    "{c}: the description must say what it does, not repeat its wire name: {text:?}"
                );
            }
        }
    }

    #[test]
    fn flags_write_says_it_changes_cordial_itself() {
        // It reaches every `Cordial`-prefixed key, so the text has to say so (ADR-020).
        let text = Capability::FlagsWrite.consequence();
        assert!(text.contains("Cordial"), "{text:?}");
        assert!(text.contains("graphics backend"), "{text:?}");
        assert!(text.contains("present mode"), "{text:?}");
    }

    #[test]
    fn reading_settings_is_not_writing_them() {
        // Split for the same reason declare and publish are split. A copied
        // arm returning the other's name here would make a grant of
        // settings.read parse as settings.write and silently widen it.
        assert_eq!(Capability::parse("settings.read"), Some(Capability::SettingsRead));
        assert_eq!(Capability::parse("settings.write"), Some(Capability::SettingsWrite));
        assert_ne!(Capability::SettingsRead, Capability::SettingsWrite);
    }
}

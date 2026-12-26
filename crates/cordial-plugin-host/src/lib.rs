//! Running plugins alongside the client. Discovery, grants, spawning and the
//! broker live in `cordial-plugins`; this serves the methods plugins call,
//! backed by Cordial's real state.
//!
//! One thread per plugin, each blocking on its plugin's stdout. [`Shared`] holds
//! what is shared between them: the event registry (ADR-006), every plugin's
//! writable stdin (delivering an event writes into another plugin's pipe from
//! the publisher's thread), and every plugin's core-event queue and grant, since
//! the core bus (ADR-026) is published by the client, on threads that never see
//! a plugin.

use cordial_plugins::broker::Broker;
use cordial_plugins::capability::Capability;
use cordial_plugins::core_events::{self, CoreEvent};
use cordial_plugins::events::EventRegistry;
use cordial_plugins::host::{authorise, kill_process_group, Delivered, Plugin as PluginProc, Pump, Writer};
use cordial_plugins::preferences;
use cordial_plugins::presence::{DiscordPresence, PresencePayload};
use cordial_plugins::protocol::{Push, Request, Response};
use cordial_plugins::settings::{self, Store};
use cordial_plugins::{denials, enablement, grants, manifest, notify, urlopen};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

mod core_bus;
mod dispatch;
mod env;
mod reconcile;
mod serve;
mod start;

pub use core_bus::*;
use dispatch::*;
pub use env::*;
pub use reconcile::*;
use serve::*;
pub use start::*;

#[cfg(test)]
mod tests;

/// One running plugin's end of the core bus. The grant is kept here because each
/// serving thread owns its own `Broker`, and a shared one would put a lock the
/// engine's threads contend for in front of read-only data.
struct Listener {
    /// An `Arc` so [`flush_core_events`] can copy it out and release the map
    /// lock before waiting, or every publisher would block behind the flush.
    pump: Arc<Pump>,
    granted: BTreeSet<Capability>,
}

/// What the hot-swap reconciler (ADR-038) knows about a running plugin, kept
/// apart from [`Listener`], which is `publish_core`'s address book.
struct RunningPlugin {
    /// The plugin process's pid, not an enclosing `bwrap`'s:
    /// `host::kill_process_group` signals the group it leads either way. A bare
    /// pid because the serving thread owns the `PluginProc`.
    pid: u32,
    /// Always the raw grants-file entry, never a restart's intersected set, which
    /// would read as a permanent `Regrant` (see
    /// `cordial_plugins::reconcile::Desired::snapshot`).
    snapshot: cordial_plugins::reconcile::Snapshot,
    /// What an updated plugin's new manifest asks for, which its grant may not
    /// exceed. `None` for a plugin that got its raw grant.
    ceiling: Option<BTreeSet<Capability>>,
}

/// State shared by every plugin's serving thread within one Cordial run, fresh
/// every launch.
#[derive(Clone)]
struct Shared {
    events: Arc<Mutex<EventRegistry>>,
    /// Every currently-running plugin's stdin, keyed by id, so a publisher's
    /// thread can push into a subscriber's pipe without becoming the thread
    /// that reads that subscriber's own stdout.
    writers: Arc<Mutex<BTreeMap<String, Writer>>>,
    /// The same plugins again, for [`publish_core`]: a core event goes through a
    /// `Pump` so the client never waits, while `events.publish` writes straight
    /// down a `Writer`.
    listeners: Arc<Mutex<BTreeMap<String, Listener>>>,
    /// The reconciler's view of what is running. An entry is added and removed
    /// together with those in `writers` and `listeners`, except that an unpacked
    /// plugin has none: it is Deno's to restart, and one that the reconciler does
    /// not find among the installed ones would be stopped.
    running: Arc<Mutex<BTreeMap<String, RunningPlugin>>>,
    /// Ids `stop_one` has signalled but not yet seen leave `running`. A kill can
    /// outlast the wait, and a plugin re-enabled meanwhile would otherwise read
    /// as unchanged and never start again (ADR-038). Such an id is left out of
    /// both sides of the next `diff`, since two processes must never share one,
    /// and `reconcile_tick` re-sends `SIGKILL` on every tick.
    stopping: Arc<Mutex<BTreeSet<String>>>,
    /// Wanted plugins that failed to start or have ended by themselves, and what
    /// they ran with, so they are not retried every second
    /// (`cordial_plugins::reconcile::Blocked`). Written by [`settle`] and
    /// [`note_ended`], and pruned for ids the profile no longer wants. A running
    /// plugin's record of earlier crashes stays, to count the next one with.
    blocked: Arc<Mutex<BTreeMap<String, BlockedEntry>>>,
    /// Plugins whose files changed during this run, whether they were running or
    /// had already ended. However many ticks it takes, one may only be started
    /// with the grant narrowed to what its new manifest requests: after the old
    /// process stops the next tick sees a plain `Start`, which would hand it the
    /// raw grant. Inserted before the old process is stopped, or when
    /// [`Shared::blocked`] shows an ended one was recorded with other files, and
    /// pruned for ids the profile no longer wants. Not removed when a spawn
    /// succeeds, because a plugin that crashes later is started again by the same
    /// plain `Start`.
    updating: Arc<Mutex<BTreeSet<String>>>,
}

/// One [`Shared::blocked`] record and whether the log has said so yet.
struct BlockedEntry {
    blocked: cordial_plugins::reconcile::Blocked,
    /// Whether [`announce_waiting`] has already listed this plugin, so a
    /// plugin waiting for Deno is named once and not on every pass.
    announced: bool,
}

/// What one attempt to bring a plugin up came to.
enum Spawn {
    Started,
    /// Did not start. `detail` is the one-line reason, already recorded in the
    /// plugin's health file for Settings; `kind` decides when to try again.
    Failed {
        kind: cordial_plugins::reconcile::BlockKind,
        detail: String,
    },
}

impl Shared {
    fn new() -> Self {
        Shared {
            events: Arc::new(Mutex::new(EventRegistry::new())),
            writers: Arc::new(Mutex::new(BTreeMap::new())),
            listeners: Arc::new(Mutex::new(BTreeMap::new())),
            running: Arc::new(Mutex::new(BTreeMap::new())),
            stopping: Arc::new(Mutex::new(BTreeSet::new())),
            blocked: Arc::new(Mutex::new(BTreeMap::new())),
            updating: Arc::new(Mutex::new(BTreeSet::new())),
        }
    }
}

/// The one `Shared` of this process. Global because the client publishes core
/// events long after `start_all` has returned, from threads holding none of its
/// locals (ADR-026).
static SHARED: OnceLock<Shared> = OnceLock::new();

fn shared() -> &'static Shared {
    SHARED.get_or_init(Shared::new)
}

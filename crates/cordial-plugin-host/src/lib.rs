//! Running plugins alongside the client.
//!
//! Discovery, grants, spawning and the broker live in `cordial-plugins`. This serves the
//! methods plugins call, backed by Cordial's real state.
//!
//! One thread per plugin, each blocking on its own plugin's stdout. The broker's decisions are
//! per plugin, but [`Shared`] holds what really is shared:
//!
//! - the event registry (ADR-006), since declaring, publishing and subscribing must agree about
//!   namespaces;
//! - every plugin's writable stdin, since delivering an event writes into another plugin's pipe
//!   from the publisher's thread (`cordial_plugins::host::Writer` allows that without sharing
//!   the read half); and
//! - every plugin's core-event queue and granted capabilities, since the core bus (ADR-026) is
//!   published by the *client*, from `bin/load/`, on threads that never see a plugin.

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

/// One running plugin's end of the core bus: where an event is queued for it,
/// and what it is allowed to hear.
///
/// The grant is kept here rather than looked up through a `Broker` because
/// every serving thread owns its own `Broker` holding exactly one plugin's
/// grant -- there is no shared broker to ask, and inventing one so the client
/// could ask it would put a lock the engine's threads contend for in front of
/// something that is only ever read.
struct Listener {
    /// Behind an `Arc` so [`flush_core_events`] can take a copy under the map
    /// lock and then *release* it before waiting. Holding the lock across a
    /// wait would put every publisher behind the flush, which is the blocking
    /// publish this whole design exists to prevent, arriving through the lock
    /// instead of through the pipe.
    pump: Arc<Pump>,
    granted: BTreeSet<Capability>,
}

/// What the hot-swap reconciler (ADR-038) needs to know about a plugin that
/// is currently running, kept separate from [`Listener`] because the two
/// exist for unrelated readers: `Listener` is `publish_core`'s address book,
/// consulted from whichever client thread just observed something worth
/// telling plugins about. This is `reconcile_tick`'s own bookkeeping,
/// consulted once a second from a thread that otherwise touches nothing else
/// here, and mixing the two would mean every future change to one has to
/// reason about whether it also disturbs the other.
struct RunningPlugin {
    /// The process's own pid, not the sandbox's -- `bwrap`, when present, is
    /// an ancestor of this pid rather than the pid itself, and
    /// `host::kill_process_group` signals the *group* it leads regardless.
    /// See `PluginProc::pid`'s own doc for why a bare pid rather than a
    /// handle: this plugin's `PluginProc` is owned by the thread serving it,
    /// not by anything the reconciler can reach.
    pid: u32,
    /// What `desired_state` would have to compute again to notice this
    /// plugin unchanged. Always the *raw* grants-file entry, never the
    /// intersected set a restart may have actually handed the broker -- see
    /// `cordial_plugins::reconcile::Desired::snapshot` for why recording the
    /// narrower set here would read as a permanent, spurious `Regrant`.
    snapshot: cordial_plugins::reconcile::Snapshot,
}

/// State shared by every plugin's serving thread within one Cordial run.
///
/// Fresh every launch, the same as `Broker` always is — nothing here persists
/// across a restart, and nothing here is visible outside this process.
#[derive(Clone)]
struct Shared {
    events: Arc<Mutex<EventRegistry>>,
    /// Every currently-running plugin's stdin, keyed by id, so a publisher's
    /// thread can push into a subscriber's pipe without becoming the thread
    /// that reads that subscriber's own stdout.
    writers: Arc<Mutex<BTreeMap<String, Writer>>>,
    /// The same plugins again, keyed the same way, for [`publish_core`].
    ///
    /// Separate from `writers` rather than folded into it because the two
    /// paths are deliberately different: `events.publish` writes straight down
    /// a `Writer` from the publishing plugin's own serving thread, and a core
    /// event goes through a `Pump` so the client never waits. See
    /// [`publish_core`] for why that distinction is the whole point.
    listeners: Arc<Mutex<BTreeMap<String, Listener>>>,
    /// The reconciler's own view of what is running -- see [`RunningPlugin`].
    /// A plugin started by `spawn_one` is inserted here at the same moment it
    /// joins `writers` and `listeners`; `serve`'s cleanup tail removes it at
    /// the same moment it removes the other two, so all three maps agree on
    /// "is this plugin running" for exactly as long as it actually is.
    running: Arc<Mutex<BTreeMap<String, RunningPlugin>>>,
    /// Ids `stop_one` has signalled but not yet seen leave `running`.
    ///
    /// A kill can outlast `stop_one`'s wait. Without this set, a plugin re-enabled meanwhile
    /// would compare as unchanged against its stale `running` entry and never be started again
    /// ([ADR-038](../../../docs/adr/ADR-038-plugin-hot-swap.md)).
    ///
    /// An id here is excluded from *both* sides of the next `diff`: not "unchanged", and not
    /// eligible for `Start` either, since two processes must never share an id.
    /// `reconcile_tick` re-sends `SIGKILL` to each on every tick first.
    stopping: Arc<Mutex<BTreeSet<String>>>,
    /// Plugins this profile wants that failed to start, and what they failed
    /// against -- see [`cordial_plugins::reconcile::Blocked`] for the bug
    /// (a retry every second, forever) this exists to prevent.
    ///
    /// Written by [`settle`] when a spawn fails, cleared when one succeeds,
    /// and pruned by `reconcile_tick` for ids the profile no longer wants, so
    /// disabling a plugin and enabling it again is a fresh attempt.
    blocked: Arc<Mutex<BTreeMap<String, BlockedEntry>>>,
    /// Plugins whose files changed while running and have not come back up since. Such a plugin
    /// may only be started with the profile's grant narrowed to what its new manifest requests,
    /// however many ticks it takes.
    ///
    /// Narrowing in the `Restart` branch alone is not enough: once the old process is stopped
    /// the next tick sees a plain `Start` (narrowed set empty, spawn failed and retried, or
    /// slow death) and would hand it the raw grant.
    ///
    /// Inserted before the old process is stopped, removed when a spawn succeeds, pruned for
    /// ids the profile no longer wants.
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

/// The one `Shared` this process runs, reachable from the client.
///
/// **This exists because the bug it fixes was that nothing reached the
/// client at all.** ADR-026's core bus landed with its only producer on
/// `cordial_plugins::host::Session`, which is constructed nowhere outside
/// that crate's own tests -- so `plugins/discord-presence` called
/// `lifecycle.subscribe`, was told `ok`, and then waited forever for a
/// `cordial/client.launch` no code path could ever publish. The client
/// publishes long after `start_all` has returned, from threads that hold none
/// of its locals, so the map has to be reachable by name rather than passed
/// down.
static SHARED: OnceLock<Shared> = OnceLock::new();

fn shared() -> &'static Shared {
    SHARED.get_or_init(Shared::new)
}

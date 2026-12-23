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

// ---- what the host needs from the process it is in --------------------------

/// One flag as a plugin sees it through `flags.list` and `flags.get`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagEntry {
    pub key: String,
    pub value: String,
    /// The layer that won, in the words `flags.list` has always used
    /// (`plugin:<id>`, `user`, and so on).
    pub source: String,
}

/// Everything this crate used to reach for by naming the Android runtime's
/// modules, behind one seam. It exists so the plugin host can run in a process
/// that has no engine, no AOSP linker and no GTK: `cordial-session` for
/// Rosemary, and `cordial-runtime` for Android, which supplies its own.
///
/// ADR-070. The host's globals (`SHARED`, the core queues) are per process, so
/// the environment is too: [`install`] once, before anything else here is
/// called. Every method is something the host already did before the seam
/// existed, with the same arguments; none of them is new behaviour.
pub trait HostEnv: Send + Sync + 'static {
    /// The profile directory grants, settings and the health file live in.
    fn profile(&self) -> PathBuf;
    /// Plugin roots in precedence order, system first.
    fn plugin_dirs(&self) -> Vec<PathBuf>;
    /// The flags in force, resolved across every layer.
    fn resolved_flags(&self) -> Vec<FlagEntry>;
    /// A plugin's contribution to its own `flags.json` (`flags.set`).
    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<(), String>;
    /// What `state.get` answers.
    fn session_state(&self) -> cordial_plugins::state::SessionState;
    /// An asset overlay root for a plugin. A runtime with no asset layer
    /// accepts and ignores it, which is honest: the plugin is told `ok` only
    /// because registration cannot fail, and nothing claims it took effect.
    fn register_overlay(&self, id: &str, dir: PathBuf);
    fn unregister_overlay(&self, id: &str);
    /// Told of every core event on its way past, so a launcher on the other
    /// end of `cordial.runtime/1` hears what the plugins do.
    fn mirror_core_event(&self, name: &str, payload: &serde_json::Value);
}

static ENV: OnceLock<Box<dyn HostEnv>> = OnceLock::new();

/// Install the process's environment. The first call wins and returns `true`;
/// a second is ignored, because two environments in one process would mean two
/// answers to "which profile" for plugins already running.
pub fn install(env: Box<dyn HostEnv>) -> bool {
    ENV.set(env).is_ok()
}

fn env() -> &'static dyn HostEnv {
    ENV.get().map(|b| b.as_ref()).expect("cordial_plugin_host::install must be called before the plugin host is used")
}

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

/// Start every approved plugin. Returns how many are running.
///
/// Never fails the launch. A plugin that will not start is reported and skipped:
/// the client working without a plugin is a much better outcome than a plugin
/// stopping the client.
pub fn start_all() -> usize {
    // **Both roots, and the system one first**: reading only the user root leaves every
    // built-in listed and granted but never started. System first also means a directory in a
    // writable location cannot take a first-party id (Cordial ships the web-view interceptor as
    // a plugin); `flags::collect` reads them in the same order, pinned by
    // `flags::tests::a_user_plugin_cannot_shadow_a_first_party_id`.
    let mut found = manifest::discover(&manifest::system_plugin_root());
    let builtin = found.len();
    for plugin in manifest::discover(&manifest::plugin_root()) {
        let id = plugin.manifest.id.clone();
        if found.iter().any(|p| p.manifest.id == id) {
            tracing::info!(
                target: "plugins",
                "plugin {id}: a built-in already has this id, so the copy at {} is not used",
                plugin.dir.display()
            );
            continue;
        }
        found.push(plugin);
    }
    if builtin > 0 {
        tracing::info!(target: "plugins", "{builtin} built-in, {} installed", found.len() - builtin);
    }
    // Developer-mode folders, loaded where they live (see `manifest::discover_unpacked`).
    //
    // **Deduplicated here**, because `discover`'s `seen_ids` is internal to one call. Two
    // processes under one id would share a grant set, a writer slot and an event namespace. The
    // installed one wins, and the loser is named so a developer knows why their copy is
    // ignored.
    for plugin in manifest::discover_unpacked() {
        let id = plugin.manifest.id.clone();
        if found.iter().any(|p| p.manifest.id == id) {
            tracing::info!(
                target: "plugins",
                "plugin {id}: an installed plugin already has this id, so the unpacked copy \
                 at {} is not used",
                plugin.dir.display()
            );
            continue;
        }
        found.push(plugin);
    }
    if found.is_empty() {
        return 0;
    }

    // Plugin *code* is installed once for the machine; what a plugin is
    // allowed to do, and anything it remembers, belong to the profile
    // (ADR-013). An approval given in a throwaway profile is not an approval
    // here, so the grants are read from this profile and nowhere else.
    let profile = env().profile();
    grants::migrate_legacy_into(&profile);
    let grants_path = grants::path_in(&profile);
    // Where a plugin that will not start says so, for the settings window to
    // read. See `cordial_plugins::health`: a plugin whose process fails is
    // otherwise indistinguishable in Settings from one that works and has not
    // done anything yet.
    let health_path = cordial_plugins::health::path_in(&profile);
    let approved = grants::load(&grants_path);
    let store = Store::new(&profile);
    // The process-global one rather than a local, because the client's own
    // `publish_core` calls arrive from `bin/load/` after this function has long
    // returned and can reach nothing this scope owns.
    let shared = shared().clone();
    let mut started = 0usize;

    for plugin in found {
        let id = plugin.manifest.id.clone();

        // Checked before anything about grants, and before the process is
        // spawned at all. The bug this fixes was `start_all` never reading
        // `plugin-enabled.json` in the first place, so Settings' switch wrote
        // a file nothing consulted; a plugin that started and then had every
        // request refused would still be the "stub that lies" shape AGENTS.md
        // warns about, just moved into a process. Absence in the file means
        // enabled — `enablement::is_enabled` already encodes that, and a
        // plugin nobody has an opinion about must keep running subject to its
        // grants, the same as before this change, or turning this bug off
        // would quietly turn a different one on.
        if !enabled_in_profile(&profile, &id) {
            tracing::debug!(target: "plugins", "plugin {id}: disabled in Settings, not started");
            continue;
        }

        // A plugin with no entry module is data — a texture pack, a flag
        // preset, a set of preferences — and there is nothing to spawn. Said
        // plainly rather than falling through to "no capabilities granted",
        // which would report a working asset pack as a failed plugin and send
        // its author looking for a permission that was never involved.
        // ADR-021: code is a property read off the manifest, not a category.
        if !plugin.has_code() {
            tracing::debug!(target: "plugins", "plugin {id}: data only, nothing to start");
            continue;
        }

        let granted = approved.get(&id).cloned().unwrap_or_default();

        // Say what was withheld. A plugin silently doing less than it asked for
        // is otherwise indistinguishable from a plugin that is broken.
        let withheld: Vec<_> = plugin.requested.iter().filter(|c| !granted.contains(c)).copied().collect();
        if !withheld.is_empty() {
            let names: Vec<_> = withheld.iter().map(|c| c.name()).collect();
            tracing::debug!(target: "plugins", "plugin {id}: not granted {}", names.join(", "));
        }
        if granted.is_empty() {
            tracing::info!(target: "plugins", "plugin {id}: no capabilities granted, not started");
            continue;
        }

        // **Unpacked plugins reload as they are edited; installed ones do
        // not.** An installed plugin does not change under a running client,
        // so watching one is a thread doing nothing; an unpacked one is by
        // definition the thing somebody is working on. Deno's own `--watch`
        // does the reloading -- see `sandbox::command`. It is also why an
        // unpacked plugin is invisible to the hot-swap reconciler below:
        // `reconcile::desired_state` never returns one, so this flag is the
        // one thing `spawn_one` cannot recompute from `plugin` alone and has
        // to be told.
        let unpacked = manifest::unpacked_dirs().contains(&plugin.dir);
        let want = cordial_plugins::reconcile::Desired {
            fingerprint: cordial_plugins::reconcile::fingerprint_of(&plugin),
            plugin: plugin.clone(),
            granted: granted.clone(),
        };
        let outcome =
            spawn_one(&plugin, granted.clone(), granted, unpacked, &grants_path, &health_path, &store, &shared);
        if settle(&shared, &want, outcome, unpacked, std::time::Instant::now(), &log_waiting) {
            started += 1;
        }
    }
    announce_waiting(&shared, &log_waiting);
    started
}

/// Turn one attempt's outcome into the bookkeeping the reconciler reads next tick, and log it.
/// Returns whether it started.
///
/// **The record is what stops a retry storm**: a failure goes into [`Shared::blocked`] and is
/// not retried until [`cordial_plugins::reconcile::Blocked::allows_retry`] says something
/// relevant changed. A plugin waiting for Deno is not reported here: [`announce_waiting`] names
/// them all in one line.
///
/// An unpacked plugin is reported every time and never recorded, since the reconciler never
/// sees it.
fn settle(
    shared: &Shared,
    want: &cordial_plugins::reconcile::Desired,
    outcome: Spawn,
    unpacked: bool,
    now: std::time::Instant,
    say: &dyn Fn(&str),
) -> bool {
    use cordial_plugins::reconcile::{BlockKind, Blocked};
    let id = want.plugin.manifest.id.clone();
    match outcome {
        Spawn::Started => {
            shared.blocked.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            shared.updating.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            true
        }
        Spawn::Failed { kind, detail } => {
            if unpacked {
                say(&format!("plugin {id}: {detail}"));
                return false;
            }
            let mut map = shared.blocked.lock().unwrap_or_else(|e| e.into_inner());
            let blocked = Blocked::record(kind.clone(), map.get(&id).map(|e| &e.blocked), want, now);
            match kind {
                BlockKind::RuntimeMissing => {}
                BlockKind::Permanent => {
                    say(&format!("plugin {id}: {detail}; not retrying until its files or grant change"))
                }
                BlockKind::Transient => {
                    say(&format!("plugin {id}: {detail}; retrying in {}s", blocked.wait().as_secs()))
                }
                BlockKind::NeedsApproval => say(&format!(
                    "plugin {id}: {detail}; not running it until that is approved in Settings or its files change"
                )),
            }
            map.insert(id, BlockedEntry { blocked, announced: false });
            false
        }
    }
}

/// Where [`settle`] and [`announce_waiting`] report: both only ever say that a
/// plugin is not running.
fn log_waiting(line: &str) {
    tracing::warn!(target: "plugins", "{line}");
}

/// Name every plugin currently waiting for Deno, once, when the set gains a
/// member the log has not yet mentioned.
///
/// **This is the only place that says "Deno is missing" in the log.** It
/// carries the advice, and the sentence about restarting is here because it is
/// checkable: `reconcile_tick` looks for the interpreter on every pass while
/// anything is waiting and starts those plugins the tick it appears, so
/// installing Deno needs no restart. It used to tell the user to restart,
/// which was true only because nothing had ever been tested the other way.
fn announce_waiting(shared: &Shared, say: &dyn Fn(&str)) {
    use cordial_plugins::reconcile::BlockKind;
    let mut map = shared.blocked.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = |e: &BlockedEntry| *e.blocked.kind() == BlockKind::RuntimeMissing;
    if !map.values().any(|e| waiting(e) && !e.announced) {
        return;
    }
    let ids: Vec<String> = map.iter().filter(|(_, e)| waiting(e)).map(|(id, _)| id.clone()).collect();
    for e in map.values_mut() {
        e.announced = true;
    }
    let how = if cordial_plugins::sandbox::in_flatpak() {
        "Open Settings \u{2192} Plugins and use Download to fetch it"
    } else {
        "Install your distribution's `deno` package, or from https://deno.com"
    };
    say(&format!(
        "plugins waiting for Deno (plugins are Deno programs, ADR-008): {}. {how}; they start by themselves within a few seconds of it appearing, no restart needed.",
        ids.join(", ")
    ));
}

/// Bring one plugin up: resolve its entry, spawn it, run the handshake, register it in every
/// map in [`Shared`] and start its serving thread. [`settle`] turns the result into bookkeeping
/// and log.
///
/// **Fresh launch and hot swap both use this**, so they cannot drift on what "started" means.
/// Deciding *whether* to call it (enabled, has code, holds a capability, grant intersection) is
/// the caller's job.
///
/// `effective_granted` is what the broker enforces. `tracked_granted` is what
/// `RunningPlugin::snapshot` remembers for the next tick's comparison with the raw grants file.
/// They differ only when a hot-swap restart gives the broker `intersect_for_restart`'s narrower
/// set; recording that instead would misfire every tick after (see [`RunningPlugin`]).
#[allow(clippy::too_many_arguments)]
fn spawn_one(
    plugin: &manifest::Plugin,
    effective_granted: BTreeSet<Capability>,
    tracked_granted: BTreeSet<Capability>,
    unpacked: bool,
    grants_path: &Path,
    health_path: &Path,
    store: &Store,
    shared: &Shared,
) -> Spawn {
    use cordial_plugins::reconcile::BlockKind;
    let id = plugin.manifest.id.clone();
    let entry = match plugin.entry_path() {
        Ok(e) => e,
        Err(e) => {
            // The same manifest gives the same answer every time, so this is
            // not worth a second attempt until the manifest changes.
            let detail = e.to_string();
            let _ = cordial_plugins::health::record(health_path, &id, &detail);
            return Spawn::Failed { kind: BlockKind::Permanent, detail };
        }
    };
    match PluginProc::spawn_with(&id, &entry, unpacked) {
        Ok(mut proc) => {
            // Captured before `proc` moves into the serving thread below --
            // see `RunningPlugin::pid` for why the reconciler needs a bare
            // pid rather than a handle on `proc` itself.
            let pid = proc.pid();

            // The handshake, before the plugin has asked for anything, so
            // that reading its own configuration — the first thing most
            // plugins do — costs no round trip. Best effort: a plugin that
            // died on startup is reported by its stdout closing, not here.
            let _ = proc.push(&settings::init_push(Some(store), &plugin.manifest.preferences, &id, &effective_granted));

            // Registered before the process is handed to its own thread:
            // another plugin's `events.publish` has to be able to find
            // this writer immediately, not only once this thread gets
            // around to inserting it, which would be a race against
            // whichever plugin started first getting to publish first.
            shared.writers.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), proc.writer());

            // The core bus's end of the same plugin, registered at the
            // same moment and for the same reason: a `client.launch`
            // published the instant `start_all` returns must find this
            // plugin, not race the thread that is about to serve it.
            //
            // A `Pump` rather than the `Writer` above -- see
            // `publish_core`. Its own thread does the blocking write, so
            // the client thread that published never touches this pipe.
            shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).insert(
                id.clone(),
                Listener { pump: Arc::new(Pump::start(proc.writer())), granted: effective_granted.clone() },
            );

            // The reconciler's own record. `fingerprint_of` reads the same
            // two small files `desired_state` already read to decide this
            // plugin was worth starting; a third read a moment later is the
            // price of `spawn_one` not being handed a `Desired` directly --
            // `start_all` has no such value, only a bare `manifest::Plugin`.
            shared.running.lock().unwrap_or_else(|e| e.into_inner()).insert(
                id.clone(),
                RunningPlugin {
                    pid,
                    snapshot: cordial_plugins::reconcile::Snapshot {
                        fingerprint: cordial_plugins::reconcile::fingerprint_of(plugin),
                        granted: tracked_granted,
                        version: plugin.manifest.version.clone(),
                    },
                },
            );

            let mut broker = Broker::new();
            broker.grant(&id, effective_granted);
            let store = store.clone();
            let shared = shared.clone();
            let plugin_dir = plugin.dir.clone();
            let declared = plugin.manifest.preferences.clone();
            let grants_path = grants_path.to_path_buf();
            std::thread::Builder::new()
                .name(format!("plugin:{id}"))
                .spawn(move || serve(proc, broker, store, shared, plugin_dir, declared, grants_path))
                .ok();
            tracing::debug!(target: "plugins", "plugin {id}: started");
            // **Clearing matters as much as recording.** A warning left
            // behind after the thing is fixed teaches people to ignore
            // warnings, which costs more than the one it was pointing at.
            // Writes nothing when there was nothing to clear.
            let _ = cordial_plugins::health::clear(health_path, &id);
            Spawn::Started
        }
        Err(e) => {
            // **Name Deno**, because a missing interpreter is the common case: only Arch
            // packages it, and the bare errno names no file.
            //
            // **Missing means "no interpreter anywhere", not "the spawn said ENOENT".** A
            // `NotFound` with an interpreter present is something else (a vanished `bwrap`, an
            // unreadable entry), and telling that user to install Deno would mislead.
            let missing = e.kind() == std::io::ErrorKind::NotFound && !cordial_plugins::sandbox::interpreter_present();
            let (kind, detail) = if missing {
                // Inside the Flatpak there is no route to a host package
                // manager or to https://deno.com's installer -- the
                // sandbox has no host filesystem access at all -- so the
                // native install advice is not something a Flatpak user
                // can act on. Settings already has a "Deno is not
                // installed" row with a Download button for exactly this
                // case (see `settings/plugins.rs`'s "Plugin runtime" group), so
                // point there instead. Neither says "restart": the
                // reconciler starts the plugin when Deno appears.
                let how = if cordial_plugins::sandbox::in_flatpak() {
                    "Open Settings \u{2192} Plugins and use Download to fetch it"
                } else {
                    "Install your distribution's `deno` package, or from https://deno.com"
                };
                (
                    BlockKind::RuntimeMissing,
                    format!(
                        "Deno is not installed; plugins are Deno programs (ADR-008). {how}; this plugin starts by itself once it is there."
                    ),
                )
            } else {
                (BlockKind::Transient, format!("could not start: {e}"))
            };
            let _ = cordial_plugins::health::record(health_path, &id, &detail);
            Spawn::Failed { kind, detail }
        }
    }
}

/// Register every enabled plugin's `overlay/` directory with the asset resolver, before the
/// engine asks for anything.
///
/// **A shipped overlay directory needs no capability**: like `flags.json` in `flags::collect`,
/// it is what the plugin *is*, and enabling it is the consent. `assets.override` gates
/// something else, a **running** process asking to register a directory of its choosing
/// (ADR-007). Without this, a data-only plugin could not overlay anything (ADR-021).
///
/// System root first, then user, sorted within each, matching `flags::collect` including that a
/// user plugin may not shadow a first-party id. Registration order is precedence order: last
/// wins.
pub fn register_static_overlays() -> usize {
    let profile = env().profile();
    let mut claimed: std::collections::BTreeSet<String> = Default::default();
    let mut registered = 0usize;
    for root in env().plugin_dirs() {
        for plugin in manifest::discover(&root) {
            let id = plugin.manifest.id.clone();
            if !claimed.insert(id.clone()) {
                continue;
            }
            if !enabled_in_profile(&profile, &id) {
                continue;
            }
            let overlay = plugin.dir.join("overlay");
            if !overlay.is_dir() {
                continue;
            }
            env().register_overlay(&id, overlay);
            registered += 1;
        }
    }
    registered
}

/// Whether `id` is allowed to run in `profile_dir`, per Settings' plugin
/// toggle (`cordial_plugins::enablement`).
///
/// A thin wrapper rather than calling `enablement::is_enabled` straight from
/// `start_all`, so this file's own tests can exercise the decision on a
/// scratch profile directory without going through manifest discovery and
/// process spawning to do it.
fn enabled_in_profile(profile_dir: &std::path::Path, id: &str) -> bool {
    enablement::is_enabled(profile_dir, id)
}

/// Start the hot-swap reconciler (ADR-038): a thread that notices when a
/// plugin was installed, removed, updated, enabled, disabled or granted
/// something new in this profile, and starts, stops or restarts exactly that
/// plugin so a running client matches what a fresh launch would.
///
/// Always started, whether or not `start_all` found anything to run --
/// installing the *first* plugin while Cordial is already open has to be
/// noticed too, and a thread that mostly sleeps costs nothing worth guarding
/// behind a flag most users would never think to set. `CORDIAL_PLUGIN_RECONCILE=0`
/// exists anyway, for the same reason `CORDIAL_DEV_CONTROL` is opt-out-able
/// rather than assumed safe: a developer chasing something else entirely
/// should be able to rule this out as the cause without reading its source
/// first.
pub fn start_reconciler() {
    if std::env::var("CORDIAL_PLUGIN_RECONCILE").as_deref() == Ok("0") {
        tracing::info!(target: "plugins", "hot-swap reconciler disabled (CORDIAL_PLUGIN_RECONCILE=0)");
        return;
    }
    // A poll, not `inotify`. `refresh_grant` above already established the
    // house pattern for "did this change under a running plugin" -- an
    // `mtime` check cheap enough to make on every request -- and this is
    // the same idea widened to a fixed interval instead of "whenever a
    // request happens to arrive", because unlike a grant change, a plugin
    // appearing, disappearing or being disabled has no in-flight request to
    // piggyback the check on. A dedicated interval env var rather than
    // reusing anything millisecond-shaped that already existed, so a test
    // can run this loop hundreds of times a second without also speeding up
    // something unrelated.
    let interval_ms: u64 =
        std::env::var("CORDIAL_PLUGIN_RECONCILE_INTERVAL_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
    let system_root = manifest::system_plugin_root();
    let user_root = manifest::plugin_root();
    let profile = env().profile();
    let grants_path = grants::path_in(&profile);
    let health_path = cordial_plugins::health::path_in(&profile);
    let store = Store::new(&profile);
    let shared = shared().clone();
    std::thread::Builder::new()
        .name("plugin-reconcile".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(interval_ms));
            reconcile_tick(&system_root, &user_root, &profile, &grants_path, &health_path, &store, &shared);
        })
        .ok();
}

/// One pass: compare what is running against what this profile now wants,
/// and start, stop or restart exactly the ids that differ.
///
/// Retries any kill a previous tick issued but has not yet seen finish, and
/// excludes those ids from this tick's `diff` entirely before doing anything
/// else -- see [`Shared::stopping`]'s doc for the bug a first version of this
/// function shipped without that guard, found live rather than reasoned out
/// in advance.
fn reconcile_tick(
    system_root: &Path,
    user_root: &Path,
    profile: &Path,
    grants_path: &Path,
    health_path: &Path,
    store: &Store,
    shared: &Shared,
) {
    reconcile_tick_with(
        system_root,
        user_root,
        profile,
        &Hooks {
            runtime_present: &cordial_plugins::sandbox::interpreter_present,
            spawn: &|plugin, effective, tracked| {
                spawn_one(plugin, effective, tracked, false, grants_path, health_path, store, shared)
            },
            say: &log_waiting,
            now: &std::time::Instant::now,
            health: &|id, message| {
                let _ = match message {
                    Some(m) => cordial_plugins::health::record(health_path, id, m),
                    None => cordial_plugins::health::clear(health_path, id),
                };
            },
        },
        shared,
    );
}

/// Start one plugin with the given effective and tracked grants.
type SpawnHook<'a> = dyn Fn(&manifest::Plugin, BTreeSet<Capability>, BTreeSet<Capability>) -> Spawn + 'a;

/// The three things `reconcile_tick` does to the outside world, so a test can
/// stand in for them: looking for the interpreter, starting a process, and
/// writing a log line.
struct Hooks<'a> {
    runtime_present: &'a dyn Fn() -> bool,
    spawn: &'a SpawnHook<'a>,
    say: &'a dyn Fn(&str),
    /// The clock, so a test can step through a backoff without waiting for it.
    now: &'a dyn Fn() -> std::time::Instant,
    /// Set (`Some`) or clear (`None`) a plugin's line in the health file
    /// Settings reads. `spawn_one` does this for a spawn that fails; this is
    /// for the states that never reach a spawn.
    health: &'a dyn Fn(&str, Option<&str>),
}

/// Leave `want` stopped because its update asks for nothing this profile has
/// granted, and say so where Settings will show it.
///
/// **Recorded, not just skipped.** Skipping this tick's start is not enough:
/// the plugin is absent from `running`, still in `desired`, and `diff` reads
/// that as `Start` on the next tick and every one after it. The
/// [`BlockKind::NeedsApproval`](cordial_plugins::reconcile::BlockKind)
/// record is what stops that, and it lifts by itself when the grant or the
/// files change.
fn wait_for_approval(want: &cordial_plugins::reconcile::Desired, shared: &Shared, hooks: &Hooks) {
    let detail = cordial_plugins::reconcile::approval_message(&want.plugin.requested, &want.granted);
    (hooks.health)(&want.plugin.manifest.id, Some(&detail));
    settle(
        shared,
        want,
        Spawn::Failed { kind: cordial_plugins::reconcile::BlockKind::NeedsApproval, detail },
        false,
        (hooks.now)(),
        hooks.say,
    );
}

fn reconcile_tick_with(system_root: &Path, user_root: &Path, profile: &Path, hooks: &Hooks, shared: &Shared) {
    // Cheap and idempotent: a process group that already died answers with
    // ESRCH, which `kill_process_group` already swallows, and a process
    // group still dying just gets signalled again -- SIGKILL cannot be
    // caught, so a second one changes nothing about a kill already in
    // flight, only shortens the wait for one that had not landed yet.
    {
        let running = shared.running.lock().unwrap_or_else(|e| e.into_inner());
        let stopping = shared.stopping.lock().unwrap_or_else(|e| e.into_inner());
        for id in stopping.iter() {
            if let Some(r) = running.get(id) {
                kill_process_group(r.pid);
            }
        }
    }

    let mut desired = cordial_plugins::reconcile::desired_state(system_root, user_root, profile);
    let mut previous: BTreeMap<String, cordial_plugins::reconcile::Snapshot> = shared
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(id, running)| (id.clone(), running.snapshot.clone()))
        .collect();
    // Frozen out of both sides of the diff, not left to compare as
    // "unchanged" -- an id whose kill has not been confirmed is not safely
    // re-startable (two processes could end up answering to the same id) and
    // must not be read as matching `desired_state` just because nothing on
    // disk has moved since it was asked to stop. It re-enters ordinary
    // diffing the moment `serve`'s cleanup tail actually removes it from
    // `shared.running`, which also clears it from `shared.stopping`.
    let busy = shared.stopping.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !busy.is_empty() {
        previous.retain(|id, _| !busy.contains(id));
        desired.retain(|id, _| !busy.contains(id));
    }

    // A plugin the profile no longer wants has nothing left to be blocked
    // on: disabling it and enabling it again is a fresh attempt.
    let dropped: Vec<String> = {
        let mut blocked = shared.blocked.lock().unwrap_or_else(|e| e.into_inner());
        let gone = blocked
            .iter()
            .filter(|(id, e)| {
                !desired.contains_key(*id) && *e.blocked.kind() == cordial_plugins::reconcile::BlockKind::NeedsApproval
            })
            .map(|(id, _)| id.clone())
            .collect();
        blocked.retain(|id, _| desired.contains_key(id));
        gone
    };
    // An approval notice left behind for a plugin nobody wants any more would
    // read, in Settings, as a fault on something that is not running.
    for id in &dropped {
        (hooks.health)(id, None);
    }
    shared
        .updating
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|id| desired.contains_key(id) || busy.contains(id));
    // Looked up at most once a tick, and only if something is waiting on it.
    let mut runtime_seen: Option<bool> = None;
    let mut runtime_present = || *runtime_seen.get_or_insert_with(|| (hooks.runtime_present)());

    for (id, change) in cordial_plugins::reconcile::diff(&previous, &desired) {
        match change {
            cordial_plugins::reconcile::Change::Start => {
                let Some(want) = desired.get(&id) else { continue };
                // **Not running is not, on its own, a reason to try.** `diff`
                // says `Start` for every wanted plugin that is not running,
                // including one whose last attempt failed a moment ago, and
                // acting on that once a second was a log flood and a wasted
                // spawn per plugin, for as long as the reason for the
                // failure stood. Only what the record says has changed
                // earns another attempt.
                let retry = shared
                    .blocked
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&id)
                    .is_none_or(|e| e.blocked.allows_retry(want, &mut runtime_present, (hooks.now)()));
                if !retry {
                    continue;
                }
                // An updated plugin that is being brought back up gets what
                // a restart would have given it, not the raw entry -- see
                // [`Shared::updating`].
                let effective = if shared.updating.lock().unwrap_or_else(|e| e.into_inner()).contains(&id) {
                    let narrowed =
                        cordial_plugins::reconcile::intersect_for_restart(&want.granted, &want.plugin.requested);
                    if narrowed.is_empty() {
                        wait_for_approval(want, shared, hooks);
                        continue;
                    }
                    narrowed
                } else {
                    want.granted.clone()
                };
                (hooks.say)(&format!(
                    "  plugin {id}: now wanted (installed, enabled or granted while running), starting"
                ));
                let outcome = (hooks.spawn)(&want.plugin, effective, want.granted.clone());
                settle(shared, want, outcome, false, (hooks.now)(), hooks.say);
            }
            cordial_plugins::reconcile::Change::Stop => {
                stop_one(&id, shared, "no longer wanted (removed, disabled, or nothing left granted)");
            }
            cordial_plugins::reconcile::Change::Restart { from_version, to_version } => {
                let Some(want) = desired.get(&id) else { continue };
                let reason = match (&from_version, &to_version) {
                    (Some(from), Some(to)) if from != to => format!("updated {from} \u{2192} {to}"),
                    _ => "updated (content changed)".to_string(),
                };
                // Before the stop, so no tick between here and the
                // replacement can start this plugin on the raw grant.
                shared.updating.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone());
                if !stop_one(&id, shared, &reason) {
                    // Its own teardown has not finished inside the wait
                    // `stop_one` gives it -- see that function's doc. Spawning
                    // the replacement anyway would race the old process's
                    // cleanup for the maps `spawn_one` is about to write into,
                    // so this tick leaves it and the next one tries again;
                    // `desired`'s fingerprint has not moved, so the next tick
                    // sees the same `Restart` and is not fooled into thinking
                    // nothing changed.
                    continue;
                }
                // ADR-038's safety rule, and the one place in this whole
                // module it applies: a plugin whose files just changed gets
                // only what its *new* manifest actually requests, never the
                // full raw grant a stale request list would otherwise still
                // read as approved. `want.granted` (used for `Start`, and for
                // `tracked_granted` below) stays the raw grants-file entry on
                // purpose -- see `intersect_for_restart`'s own doc.
                let effective =
                    cordial_plugins::reconcile::intersect_for_restart(&want.granted, &want.plugin.requested);
                if effective.is_empty() {
                    // Matches `start_all`'s own invariant, continuously: a
                    // plugin holding nothing does not run. It is left
                    // stopped and recorded as waiting for approval, because
                    // a bare `continue` here let the next tick start it on
                    // the raw grants-file entry -- the exact set this
                    // function exists to keep an update from inheriting.
                    wait_for_approval(want, shared, hooks);
                    continue;
                }
                let outcome = (hooks.spawn)(&want.plugin, effective, want.granted.clone());
                settle(shared, want, outcome, false, (hooks.now)(), hooks.say);
            }
            cordial_plugins::reconcile::Change::Regrant => {
                // No action: `refresh_grant` already carries this plugin's
                // own next request to the fresh grant it will find on its
                // own `mtime` check. Logged so the change is visible even if
                // the plugin is idle for a while, without pretending this
                // reconciler did anything to cause it.
                (hooks.say)(&format!("  plugin {id}: capability grant changed; already in effect for its next call"));
            }
        }
    }
    announce_waiting(shared, hooks.say);
}

/// Kill `id`'s process group and wait briefly for its serving thread to finish teardown (see
/// `serve`'s tail). Returns whether that was observed.
///
/// **`false` means "not yet", not failure.** `id` goes into [`Shared::stopping`] before the
/// kill and stays there on timeout, so `reconcile_tick` retries. The wait is only a latency
/// optimisation, letting a restart spawn the replacement in the same tick.
fn stop_one(id: &str, shared: &Shared, why: &str) -> bool {
    let pid = shared.running.lock().unwrap_or_else(|e| e.into_inner()).get(id).map(|r| r.pid);
    let Some(pid) = pid else {
        // Already gone -- another tick, or the plugin exiting on its own,
        // got there first. Nothing to signal and nothing to wait for, and
        // nothing to leave behind in `stopping` either.
        shared.stopping.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        return true;
    };
    tracing::info!(target: "plugins", "plugin {id}: {why}, stopping");
    shared.stopping.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string());
    kill_process_group(pid);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if !shared.running.lock().unwrap_or_else(|e| e.into_inner()).contains_key(id) {
            // `serve`'s own tail already cleared `stopping` for us.
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    tracing::warn!(target: "plugins", "plugin {id}: still tearing down after 2s; retrying next tick");
    false
}

fn serve(
    mut proc: PluginProc,
    mut broker: Broker,
    store: Store,
    shared: Shared,
    plugin_dir: PathBuf,
    declared: Vec<preferences::Declaration>,
    grants_path: PathBuf,
) {
    let id = proc.id.clone();
    // One Discord connection per plugin thread, held for the plugin's whole
    // run rather than opened fresh on every call — Session does the same for
    // the same reason: a plugin that calls presence.set on every tick must
    // not hand-shake with Discord that often.
    let mut presence = DiscordPresence::new();
    // `None` so the very first request always rereads and regrants, even
    // though `broker` already holds what `start_all` read moments earlier —
    // that one redundant read is cheaper than threading the mtime `start_all`
    // saw through the spawn, and it means this function has exactly one path
    // rather than a "first time" special case.
    let mut grants_seen: Option<std::time::SystemTime> = None;
    let denials_path = denials::path_in(store.profile_dir());
    // What this thread has already written to `denials_path`, so a plugin
    // retrying a call it does not have costs one disk write and not one per
    // retry. Reset only by the plugin actually being granted the capability
    // and calling again — `refresh_grant` below regrants but does not touch
    // this set, so a capability that is granted and then revoked again is
    // still recorded as denied rather than silently written twice.
    let mut denied_already: BTreeSet<Capability> = BTreeSet::new();
    while let Some(req) = proc.next_request() {
        let req = match req {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(target: "plugins", "plugin {id}: sent something unreadable ({e})");
                break;
            }
        };
        // Reread before deciding, not after: a grant written between two
        // requests must be in force for the request that arrives after it, or
        // "I turned the switch on and it still didn't work" is a fresh bug
        // wearing the clothes of the one that was just fixed. See
        // `refresh_grant`'s own comment for what this replaced.
        refresh_grant(&grants_path, &id, &mut broker, &shared, &mut grants_seen);
        let auth = authorise(&mut broker, &id, &req);
        if let Err(Response::Denied { capability, .. }) = &auth {
            if let Some(cap) = Capability::parse(capability) {
                if denied_already.insert(cap) {
                    if let Err(e) = denials::record(&denials_path, &id, cap) {
                        tracing::warn!(target: "plugins", "plugin {id}: could not record the {capability} denial: {e}");
                    }
                }
            }
        }
        let response = match auth {
            Err(refusal) => refusal,
            Ok(()) => dispatch(&id, &req, &store, &mut presence, &shared, &plugin_dir, &declared),
        };
        if proc.reply(&response).is_err() {
            break;
        }
    }
    // The plugin is gone; nothing should still be able to reach it. A
    // publish arriving after this looks up an id `writers` no longer has and
    // simply has one fewer subscriber to deliver to, and an asset overlay it
    // registered stops being consulted — falling straight back to whatever
    // would have resolved without it, because nothing was ever written to
    // undo (ADR-010). `unregister_plugin_root` is a no-op if this plugin
    // never registered one, so calling it unconditionally costs nothing.
    shared.writers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    // And its core-event queue, so a plugin that died does not accumulate: a
    // `Pump` whose plugin is gone would keep a queue, a thread and a grant
    // alive for the rest of the run, and every later `publish_core` would
    // count it as a recipient. Dropping the `Pump` closes its channel, which
    // is what ends that thread.
    shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    // And the reconciler's own record, so `reconcile_tick` stops seeing this
    // id as running the moment its ordinary teardown has actually finished
    // -- see `stop_one`, which waits on exactly this removal before treating
    // a stop as complete and, for a restart, before spawning the
    // replacement. Removing it here rather than in `stop_one` itself is what
    // keeps this a *normal* shutdown: a plugin that exits on its own, or
    // dies, or sends something unreadable, leaves the same way as one the
    // reconciler killed, through this one tail rather than a second one only
    // the hot-swap path runs.
    shared.running.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    // And any outstanding-kill marker `stop_one` left -- this plugin is
    // provably gone now, whatever put it here. A plugin that exits or
    // crashes on its own without ever having been asked to stop was never in
    // this set, and removing an absent id from a `BTreeSet` is a no-op.
    shared.stopping.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    env().unregister_overlay(&id);
    proc.kill();
}

/// Re-read `id`'s grant from `grants_path` if the file has changed, so a capability turned on
/// in Settings reaches a plugin that is already running.
///
/// Checked by `mtime`, since this runs on every request. A failed metadata read is `None`, so
/// the file appearing or disappearing both reload (the latter regrants nothing).
///
/// **Both snapshots must be updated.** `broker` gates the calls a plugin makes;
/// `flush_core_events` checks `Listener::granted`. Updating only the broker would let
/// `lifecycle.subscribe` succeed while the plugin never hears a core event.
fn refresh_grant(
    grants_path: &Path,
    id: &str,
    broker: &mut Broker,
    shared: &Shared,
    last_seen: &mut Option<std::time::SystemTime>,
) {
    let modified = std::fs::metadata(grants_path).and_then(|m| m.modified()).ok();
    if modified == *last_seen {
        return;
    }
    *last_seen = modified;
    let granted = grants::load(grants_path).get(id).cloned().unwrap_or_default();
    broker.grant(id, granted.clone());
    if let Some(listener) = shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
        listener.granted = granted;
    }
}

/// Serve one authorised request. The broker has already decided this may
/// proceed, so this only has to do the work.
fn dispatch(
    id: &str,
    req: &Request,
    store: &Store,
    presence: &mut DiscordPresence,
    shared: &Shared,
    plugin_dir: &Path,
    declared: &[preferences::Declaration],
) -> Response {
    match req.method.as_str() {
        // `id` is this thread's own plugin — the process on the other end of
        // its pipe — and it is the only id the settings broker is given. A
        // plugin naming another one in its params reads and writes its own
        // document; see cordial_plugins::settings.
        "settings.get" | "settings.set" => settings::serve(Some(store), id, req),
        // ADR-020. Read-only on purpose: the answers belong to the user, so
        // the launcher writes them and the plugin is only told. The
        // declarations come from this plugin's own manifest, held by the
        // serving thread rather than taken from the request, for the reason
        // `id` is -- a plugin that could name its own schema could claim a
        // range it does not have.
        "preferences.get" => {
            let prefs = preferences::Store::new(store.profile_dir());
            preferences::serve(Some(&prefs), declared, id, req)
        }
        // ADR-007's worked example, finally reachable from the host the
        // client actually runs: cordial-plugins already speaks Discord's IPC
        // framing (presence.rs) and cordial_plugins::host::Session already
        // wires it up, but Session is only ever constructed in that crate's
        // own tests. This is the same wiring, once, for the real host —
        // reusing DiscordPresence rather than re-opening the socket search
        // here, so there is exactly one place that knows where Discord's IPC
        // socket might be.
        "presence.set" => match PresencePayload::parse(&req.params) {
            Ok(payload) => respond(req.id, presence.set(&payload)),
            Err(message) => Response::Error { id: req.id, message },
        },
        "presence.clear" => respond(req.id, presence.clear()),
        // An acknowledgement only: delivery is gated on the capability, not on
        // this call. `publish_core` sends every core event to every plugin
        // holding its capability, subscribed or not.
        "lifecycle.subscribe" => Response::Ok { id: req.id, result: serde_json::Value::Null },
        // **A snapshot, so a plugin that starts mid-session is not blind.**
        // The core events say what changed; this says what is true now, and
        // both come from the same updates in `game_log` -- see
        // `cordial_plugins::state`, which argues why Cordial keeps this rather
        // than every plugin folding the event stream into a private copy.
        //
        // Cheap enough to poll: one lock and a clone of six `Option`s.
        "state.get" => Response::Ok {
            id: req.id,
            result: serde_json::to_value(env().session_state()).unwrap_or(serde_json::Value::Null),
        },
        "flags.list" => {
            let list: Vec<_> = env()
                .resolved_flags()
                .into_iter()
                .map(|f| serde_json::json!({ "key": f.key, "value": f.value, "source": f.source }))
                .collect();
            Response::Ok { id: req.id, result: serde_json::Value::Array(list) }
        }
        "flags.get" => {
            let key = req.params.get("key").and_then(|v| v.as_str()).unwrap_or_default();
            let value = env()
                .resolved_flags()
                .into_iter()
                .find(|f| f.key == key)
                .map(|f| serde_json::json!({ "value": f.value, "source": f.source }));
            Response::Ok { id: req.id, result: value.unwrap_or(serde_json::Value::Null) }
        }
        "log.write" => {
            let msg = req.params.get("message").and_then(|v| v.as_str()).unwrap_or("");
            for line in msg.lines() {
                tracing::info!(target: "plugins", "[{id}] {line}");
            }
            append_plugin_log(store.profile_dir(), id, msg);
            Response::Ok { id: req.id, result: serde_json::Value::Null }
        }
        // ADR-007's other two brokered effects: the plugin sends a payload,
        // Cordial owns the D-Bus connection. Neither call learns anything
        // about the bus it went over.
        "notify.send" => {
            let summary = req.params.get("summary").and_then(|v| v.as_str());
            let body = req.params.get("body").and_then(|v| v.as_str()).unwrap_or("");
            match summary {
                Some(summary) => respond(req.id, notify::send(summary, body)),
                None => Response::Error { id: req.id, message: "notify.send needs a summary".into() },
            }
        }
        "url.open" => match req.params.get("url").and_then(|v| v.as_str()) {
            Some(url) => respond(req.id, urlopen::open(url)),
            None => Response::Error { id: req.id, message: "url.open needs a url".into() },
        },
        // ADR-010: a subdirectory of the plugin's own installed directory,
        // never an arbitrary path — `resolve_within` refuses anything that
        // would name somewhere else, the same treatment `manifest::Plugin`
        // gives a manifest's `entry`. Registration only takes effect for as
        // long as this plugin's own thread is alive; `serve` unregisters it
        // unconditionally when the process ends, so a disabled or removed
        // plugin's overlay never outlives it.
        "assets.override" => {
            if req.params.get("clear").and_then(|v| v.as_bool()) == Some(true) {
                env().unregister_overlay(id);
                return Response::Ok { id: req.id, result: serde_json::Value::Null };
            }
            let rel = req.params.get("dir").and_then(|v| v.as_str()).unwrap_or("overlay");
            match resolve_within(plugin_dir, rel) {
                Ok(resolved) => {
                    let shown = resolved.display().to_string();
                    env().register_overlay(id, resolved);
                    Response::Ok { id: req.id, result: serde_json::json!({"registered": shown}) }
                }
                Err(message) => Response::Error { id: req.id, message },
            }
        }
        // `flags.write`: a plugin's contribution to its own, machine-global
        // `flags.json` (ADR-013's open question — this file stays global
        // regardless of which profile granted the capability). Takes effect
        // at the next launch only; there is no live counterpart here because
        // `FFlag`/`FInt`/`FString` are read once at startup (ADR-005), which
        // is the entire reason `flags.write` and `flags.write.dynamic` are
        // two separate capabilities rather than one.
        "flags.set" => {
            let Some(values) = req.params.get("values").and_then(|v| v.as_object()) else {
                return Response::Error { id: req.id, message: "flags.set needs a values object".into() };
            };
            let flat: BTreeMap<String, String> = values
                .iter()
                .map(|(k, v)| {
                    let s = match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    (k.clone(), s)
                })
                .collect();
            respond(req.id, env().write_plugin_flags(id, &flat))
        }
        // ADR-006. `id` namespaces `declare` and gates `publish` the same way
        // it gates `settings.*` above: it is Cordial's own record of which
        // process is on the pipe, never a field the request could set.
        "events.declare" => match req.params.get("name").and_then(|v| v.as_str()) {
            Some(name) => {
                let mut events = shared.events.lock().unwrap_or_else(|e| e.into_inner());
                match events.declare(id, name) {
                    Ok(event_type) => Response::Ok { id: req.id, result: serde_json::json!({"type": event_type}) },
                    Err(message) => Response::Error { id: req.id, message },
                }
            }
            None => Response::Error { id: req.id, message: "events.declare needs a name".into() },
        },
        "events.subscribe" => match req.params.get("type").and_then(|v| v.as_str()) {
            Some(event_type) => {
                let mut events = shared.events.lock().unwrap_or_else(|e| e.into_inner());
                match events.subscribe(id, event_type) {
                    Ok(()) => Response::Ok { id: req.id, result: serde_json::Value::Null },
                    Err(message) => Response::Error { id: req.id, message },
                }
            }
            None => Response::Error { id: req.id, message: "events.subscribe needs a type".into() },
        },
        "events.publish" => {
            let Some(event_type) = req.params.get("type").and_then(|v| v.as_str()) else {
                return Response::Error { id: req.id, message: "events.publish needs a type".into() };
            };
            let subscribers = {
                let events = shared.events.lock().unwrap_or_else(|e| e.into_inner());
                if !events.may_publish(id, event_type) {
                    return Response::Error {
                        id: req.id,
                        message: format!(
                            "{id:?} may not publish on {event_type:?}; it must declare that type before publishing on it"
                        ),
                    };
                }
                events.subscribers(event_type).into_iter().map(str::to_string).collect::<Vec<_>>()
            };
            let payload = req.params.get("payload").cloned().unwrap_or(serde_json::Value::Null);
            // **Straight down the `Writer`, not through the `Pump` the core
            // bus uses, and that asymmetry is deliberate.** The reason a core
            // event may never block is that its publisher is a thread the
            // client is waiting on; the publisher here is a plugin's own
            // serving thread, which exists to wait for exactly this plugin
            // and blocks nothing else in the process. Widening this to the
            // pump would make one plugin's publish lossy to buy a property
            // this path does not need. See `publish_core`.
            // Cloned out so that no write happens under the map's lock. A
            // subscriber that stops reading fills its pipe, and every plugin
            // start, exit and publish then waited behind this one.
            let writers: Vec<_> = {
                let writers = shared.writers.lock().unwrap_or_else(|e| e.into_inner());
                subscribers.iter().filter_map(|subscriber| writers.get(subscriber).cloned()).collect()
            };
            for writer in writers {
                // Best effort, the same as every other push in this
                // project: a subscriber that has already died is not a
                // reason to fail the publisher's call, and the write
                // error here would only repeat what that subscriber's own
                // thread is about to discover reading its closed stdout.
                let _ = writer.push(&Push { event: event_type.to_string(), payload: payload.clone() });
            }
            Response::Ok { id: req.id, result: serde_json::Value::Null }
        }
        // Authorised but not implemented yet. Distinct from `denied`, which
        // would send an author looking for a permission that was never the
        // problem. `flags.setDynamic` lands here permanently rather than
        // temporarily: it needs a live write into the running engine's own
        // `DFFlag` table, and nothing in this project has ever reached into
        // the engine process to do that — ADR-001 and ADR-003 rule out the
        // in-process access that would take, so this is not a gap waiting to
        // be filled, it is a capability whose effect has nowhere to live.
        other => Response::Error { id: req.id, message: format!("{other} is not implemented yet") },
    }
}

/// `plugin.log` past this is renamed to `plugin.log.1`, replacing any earlier
/// one, so a plugin that logs in a loop costs a profile two of these at most.
const PLUGIN_LOG_BYTES: u64 = 1024 * 1024;

/// Append one `log.write` message to `plugin.log` in the plugin's own profile, because a packaged
/// or Flatpak launch has no terminal for the log line to reach.
///
/// Deliberately not a logging subsystem: one size cap, no levels. Best effort: a plugin must not
/// stop because its log file could not be opened.
fn append_plugin_log(profile_dir: &Path, id: &str, message: &str) {
    append_plugin_log_capped(profile_dir, id, message, PLUGIN_LOG_BYTES);
}

fn append_plugin_log_capped(profile_dir: &Path, id: &str, message: &str, most: u64) {
    use std::io::Write;
    // Every plugin is served on its own thread. One `write_all` keeps a message
    // whole: `writeln!` on a bare file is a write per fragment, and two plugins
    // logging at once left lines starting `[[`. The lock is for the rename.
    static LOG: Mutex<()> = Mutex::new(());
    let mut text: String = message.lines().map(|line| format!("[{id}] {line}\n")).collect();
    // One request may be 4 MiB, which would make the cap a fiction.
    if text.len() as u64 > most {
        let end = (0..most as usize).rev().find(|&end| text.is_char_boundary(end)).unwrap_or(0);
        text.truncate(end);
        text.push('\n');
    }
    let path = profile_dir.join("plugin.log");
    let _one_at_a_time = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if std::fs::metadata(&path).is_ok_and(|m| m.len() + text.len() as u64 > most) {
        let _ = std::fs::rename(&path, profile_dir.join("plugin.log.1"));
    }
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = file.write_all(text.as_bytes());
}

/// A subdirectory of `base`, refusing anything that would name somewhere
/// else. `rel` comes from a plugin's own `assets.override` call and is
/// treated as attacker-controlled the same way `manifest::Plugin::entry_path`
/// treats a manifest's `entry` — both cross a trust boundary from a process
/// Cordial does not control, and both get the same refusal rather than a
/// path that is quietly rewritten into something safe.
fn resolve_within(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() || rel_path.components().any(|c| c.as_os_str() == "..") {
        return Err(format!("{rel:?} must be a path inside the plugin's own directory"));
    }
    Ok(base.join(rel_path))
}

/// Turn a broker effect's plain `Result` into the wire `Response` — the
/// success case carries nothing back, so this only exists to spell the
/// error case the same way every time. Copied from
/// `cordial_plugins::host::respond` rather than imported: it is three lines,
/// and pulling it in would mean making it `pub` in a crate whose own doc
/// comment says `Session` is the only thing with a real broker for this.
fn respond(id: u64, result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Response::Ok { id, result: serde_json::Value::Null },
        Err(message) => Response::Error { id, message },
    }
}

/// Tell every plugin entitled to hear it that Cordial observed `name`, a `&'static str` from
/// `cordial_plugins::core_events`.
///
/// **Called from the client's own threads, so it never blocks**: each plugin has a `Pump` with
/// a bounded queue, and a full queue drops the event and counts it
/// ([ADR-026](../../../docs/adr/ADR-026-the-core-event-bus.md)).
///
/// **Gated per event family**: the capability comes from the closed table
/// `core_events::capability_for`, so an event with no entry reaches nobody (a test in
/// `core_events.rs` asserts it).
///
/// Returns how many heard it and how many were too slow.
pub fn publish_core(name: &'static str, payload: serde_json::Value) -> Delivered {
    // The launcher hears the same facts the plugins do, over `cordial.runtime/1`
    // (ADR-055). Mirrored here because every producer already comes through this
    // function, so what the launcher is told cannot drift from what a plugin is.
    // It never waits: the event goes into a bounded queue and a thread of its
    // own writes it.
    env().mirror_core_event(name, &payload);
    let Some(needed) = core_events::capability_for(name) else {
        tracing::warn!(target: "plugins", "plugin core event {name:?} is not in the capability table, so nobody receives it");
        return Delivered::default();
    };
    let event = CoreEvent::new(name, payload);
    let push = Push { event: event.wire_name(), payload: event.payload };

    let listeners = shared().listeners.lock().unwrap_or_else(|e| e.into_inner());
    let mut delivered = Delivered::default();
    for listener in listeners.values() {
        if !listener.granted.contains(&needed) {
            continue;
        }
        // Holding the map's lock across `offer` is safe precisely because
        // every holder of it, this one included, only ever does bounded work
        // under it: `offer` is a `try_send` that never waits, `start_all` and
        // a serving thread on its way out do one map insertion or removal,
        // and `flush_core_events` copies the pumps out and drops the lock
        // before it waits on any of them. An earlier version of this comment
        // claimed the flush was not a user of this lock at all, which was
        // wrong and was the sentence that would have hidden the day somebody
        // published a core event from the engine's own looper thread and
        // found it queued behind a 500 ms shutdown wait.
        if listener.pump.offer(push.clone()) {
            delivered.sent += 1;
        } else {
            delivered.dropped += 1;
        }
    }
    delivered
}

/// Wait for queued core events to reach every plugin, within `limit` in total. Returns the
/// plugins whose queue had not drained.
///
/// **Call this before Cordial exits**, or an exit wins the race and `client.shutdown` is never
/// heard.
///
/// **`limit` is the whole budget, not per plugin.** [`Pump::flush`] takes a fresh deadline per
/// call, so a naive loop would let the number of installed plugins stretch shutdown. The lock
/// is released before waiting.
pub fn flush_core_events(limit: std::time::Duration) -> Vec<String> {
    let deadline = std::time::Instant::now() + limit;
    let pumps: Vec<(String, Arc<Pump>)> = shared()
        .listeners
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(id, l)| (id.clone(), l.pump.clone()))
        .collect();

    let mut stuck = Vec::new();
    for (id, pump) in pumps {
        // Whatever is left of the shared budget. A plugin reached with none of
        // it left is still asked: `Pump::flush` returns true immediately for a
        // queue that is already empty, so only a plugin that genuinely has
        // something outstanding is named.
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if !pump.flush(left) {
            stuck.push(id);
        }
    }
    stuck
}

/// One plugin's core events that never arrived, and which of the two reasons
/// it was.
pub struct Undelivered {
    pub id: String,
    pub events: u64,
    /// The plugin had stopped reading -- its pump's channel was disconnected,
    /// which happens when a write to its stdin failed -- rather than merely
    /// falling behind.
    ///
    /// **Separated because the report is the only place these numbers are
    /// read, and it used to assert the wrong one.** It said "its queue was
    /// full" for every drop, which sends the reader to `QUEUE_DEPTH` and to
    /// the plugin's read loop for a plugin that had in fact crashed. That is
    /// the instrument reporting a cause it cannot see, which is the failure
    /// AGENTS.md opens with.
    pub plugin_gone: bool,
}

/// How many core events each plugin never received, and why.
///
/// Only plugins that actually missed something appear. The count exists so a
/// drop is not silent -- `native/opensles.cpp` reports failure rather than
/// handing back a dead engine object for the same reason -- and nothing else
/// in this process would ever print it.
///
/// A plugin that has already exited is not listed: `serve` drops its `Listener`
/// on the way out and the count goes with the queue. Said plainly rather than
/// left to be discovered, because "nothing was missed" is a weaker claim than
/// it looks for a plugin that died mid-run.
pub fn undelivered_core_events() -> Vec<Undelivered> {
    shared()
        .listeners
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(id, l)| Undelivered { id: id.clone(), events: l.pump.dropped(), plugin_gone: l.pump.plugin_gone() })
        .filter(|u| u.events > 0)
        .collect()
}

/// Where plugins are installed, exposed so the loader can report it.
pub fn root() -> PathBuf {
    manifest::plugin_root()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(method: &str, params: serde_json::Value) -> Request {
        Request { id: 1, method: method.into(), params }
    }

    fn scratch_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("cordial-plugin-host-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Store::new(dir)
    }

    /// A plugin's own installed directory, standing in for `plugin.dir` —
    /// `assets.override` resolves relative to this.
    fn scratch_plugin_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cordial-plugin-host-dir-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // XDG_RUNTIME_DIR is process-wide, and cargo runs this file's tests on
    // multiple threads by default; presence.rs's own tests take the same
    // lock for the same reason. Held for as long as the env var points at a
    // scratch directory, so the two tests below cannot race each other's
    // socket search.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn presence_set_fails_honestly_when_discord_is_not_running() {
        // AGENTS.md: a stub must never claim success it did not have. With
        // no Discord IPC socket present, dispatch must answer Error, not Ok
        // — the exact failure this dispatch arm exists to reach past the
        // "not implemented yet" catch-all in dispatch's `other` arm, and the
        // failure it must still report honestly now that it does.
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-plugin-host-no-discord-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);

        let store = scratch_store("presence-set");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("presence-set");
        let req =
            call("presence.set", serde_json::json!({"client_id": "1234567890123456", "details": "Playing Baseplate"}));
        let res = dispatch("discord-presence", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("not running"), "{message}"),
            other => panic!("expected an honest failure with no Discord listening, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn presence_clear_is_a_quiet_no_op_when_nothing_was_ever_set() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-plugin-host-clear-noop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);

        let store = scratch_store("presence-clear");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("presence-clear");
        let req = call("presence.clear", serde_json::Value::Null);
        let res = dispatch("discord-presence", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(matches!(res, Response::Ok { .. }), "{res:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_malformed_presence_payload_is_an_error_not_a_panic() {
        let store = scratch_store("presence-bad-payload");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("presence-bad-payload");
        let req = call("presence.set", serde_json::json!({"client_id": "not-a-snowflake"}));
        let res = dispatch("discord-presence", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("snowflake"), "{message}"),
            other => panic!("expected a parse error, got {other:?}"),
        }
    }

    #[test]
    fn lifecycle_subscribe_acknowledges_the_capability() {
        let store = scratch_store("lifecycle-subscribe");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("lifecycle-subscribe");
        let req = call("lifecycle.subscribe", serde_json::Value::Null);
        let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(matches!(res, Response::Ok { .. }), "{res:?}");
    }

    #[test]
    fn an_unimplemented_method_still_says_so_rather_than_pretending() {
        // The catch-all this change carves presence and lifecycle.subscribe
        // out of must still hold for everything else `Session` answers that
        // this host does not yet wire up.
        let store = scratch_store("unimplemented");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("unimplemented");
        // `flags.setDynamic` is the one capability with nowhere to route to:
        // it would need a live write into the running engine's own `DFFlag`
        // table, which nothing in this project reaches into (ADR-001,
        // ADR-003). Every other method this test used to check here —
        // notify.send, url.open, events.*, assets.override, flags.set — is
        // wired for real below and is no longer a stand-in for "not written
        // yet".
        let req = call("flags.setDynamic", serde_json::json!({"key": "DFFlagX", "value": "true"}));
        let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("not implemented yet"), "{message}"),
            other => panic!("expected the not-implemented-yet stub, got {other:?}"),
        }
    }

    #[test]
    fn notify_send_without_a_summary_is_refused_before_touching_the_bus() {
        // The one part of `notify.send` this file can check without a real
        // session bus — the shape check happens before `notify::send` ever
        // opens a connection, matching `notify.rs`'s own coverage of the
        // same rule.
        let store = scratch_store("notify-no-summary");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("notify-no-summary");
        let req = call("notify.send", serde_json::json!({"body": "no summary here"}));
        let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("summary"), "{message}"),
            other => panic!("expected a shape refusal, got {other:?}"),
        }
    }

    #[test]
    fn url_open_refuses_a_non_http_scheme_through_the_real_dispatch() {
        // The exact case ADR-007's doc comment on `UrlOpen` calls out, proven
        // past the capability gate this time — a granted-but-malicious call
        // reaching the real host's dispatch, not only `urlopen.rs`'s own
        // unit tests.
        let store = scratch_store("url-open-bad-scheme");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("url-open-bad-scheme");
        let req = call("url.open", serde_json::json!({"url": "file:///etc/passwd"}));
        let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("refused"), "{message}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// Stands in for the runtime. Installed once for the whole test binary,
    /// since the host's environment is process-global.
    struct Fake {
        overlays: Mutex<BTreeMap<String, PathBuf>>,
        flag_writes: Mutex<Vec<(String, BTreeMap<String, String>)>>,
    }

    impl HostEnv for Fake {
        fn profile(&self) -> PathBuf {
            std::env::temp_dir().join("cordial-plugin-host-test-profile")
        }
        fn plugin_dirs(&self) -> Vec<PathBuf> {
            Vec::new()
        }
        fn resolved_flags(&self) -> Vec<FlagEntry> {
            vec![FlagEntry { key: "FFlagFoo".into(), value: "true".into(), source: "user".into() }]
        }
        fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<(), String> {
            self.flag_writes.lock().unwrap().push((id.to_string(), values.clone()));
            Ok(())
        }
        fn session_state(&self) -> cordial_plugins::state::SessionState {
            Default::default()
        }
        fn register_overlay(&self, id: &str, dir: PathBuf) {
            self.overlays.lock().unwrap().insert(id.to_string(), dir);
        }
        fn unregister_overlay(&self, id: &str) {
            self.overlays.lock().unwrap().remove(id);
        }
        fn mirror_core_event(&self, _: &str, _: &serde_json::Value) {}
    }

    static FAKE: OnceLock<&'static Fake> = OnceLock::new();

    /// Install the fake on first use and hand back a handle to it. `install`
    /// takes a `Box`, so the handle is a second reference to a leaked copy
    /// rather than a downcast.
    fn fake() -> &'static Fake {
        FAKE.get_or_init(|| {
            struct Forward(&'static Fake);
            impl HostEnv for Forward {
                fn profile(&self) -> PathBuf {
                    self.0.profile()
                }
                fn plugin_dirs(&self) -> Vec<PathBuf> {
                    self.0.plugin_dirs()
                }
                fn resolved_flags(&self) -> Vec<FlagEntry> {
                    self.0.resolved_flags()
                }
                fn write_plugin_flags(&self, id: &str, v: &BTreeMap<String, String>) -> Result<(), String> {
                    self.0.write_plugin_flags(id, v)
                }
                fn session_state(&self) -> cordial_plugins::state::SessionState {
                    self.0.session_state()
                }
                fn register_overlay(&self, id: &str, d: PathBuf) {
                    self.0.register_overlay(id, d)
                }
                fn unregister_overlay(&self, id: &str) {
                    self.0.unregister_overlay(id)
                }
                fn mirror_core_event(&self, n: &str, p: &serde_json::Value) {
                    self.0.mirror_core_event(n, p)
                }
            }
            let f: &'static Fake = Box::leak(Box::new(Fake {
                overlays: Mutex::new(BTreeMap::new()),
                flag_writes: Mutex::new(Vec::new()),
            }));
            install(Box::new(Forward(f)));
            f
        })
    }

    #[test]
    fn assets_override_registers_a_root_inside_the_plugins_own_directory() {
        fake();
        let store = scratch_store("assets-register");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("assets-register");
        std::fs::create_dir_all(plugin_dir.join("overlay/textures")).unwrap();
        std::fs::write(plugin_dir.join("overlay/textures/wood.png"), b"fake texture bytes").unwrap();

        let req = call("assets.override", serde_json::json!({}));
        let res = dispatch("themer", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(matches!(res, Response::Ok { .. }), "{res:?}");

        assert_eq!(
            fake().overlays.lock().unwrap().get("themer"),
            Some(&plugin_dir.join("overlay")),
            "the environment should be handed the plugin's own overlay directory"
        );

        // And clearing it falls straight back to nothing being overlaid —
        // there was never a write to undo (ADR-010).
        let clear = call("assets.override", serde_json::json!({"clear": true}));
        let res = dispatch("themer", &clear, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(matches!(res, Response::Ok { .. }), "{res:?}");
        assert_eq!(fake().overlays.lock().unwrap().get("themer"), None);
    }

    #[test]
    fn assets_override_refuses_a_directory_that_would_escape_the_plugin() {
        let store = scratch_store("assets-escape");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("assets-escape");

        for bad in ["../../etc", "/etc"] {
            let req = call("assets.override", serde_json::json!({"dir": bad}));
            let res = dispatch("themer", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
            match res {
                Response::Error { message, .. } => assert!(message.contains("inside"), "{bad}: {message}"),
                other => panic!("{bad:?} should have been refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_plugin_removed_from_the_writer_map_stops_receiving_its_overlay() {
        fake();
        // `serve` unregisters unconditionally when a plugin's process ends;
        // this exercises the same call `serve` makes, proving the overlay
        // genuinely stops resolving rather than lingering because nothing
        // ever tore it down.
        let store = scratch_store("assets-teardown");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("assets-teardown");
        std::fs::create_dir_all(plugin_dir.join("overlay")).unwrap();
        std::fs::write(plugin_dir.join("overlay/sound.ogg"), b"fake sound bytes").unwrap();

        let req = call("assets.override", serde_json::json!({}));
        dispatch("sound-pack", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(fake().overlays.lock().unwrap().contains_key("sound-pack"));

        env().unregister_overlay("sound-pack");
        assert_eq!(fake().overlays.lock().unwrap().get("sound-pack"), None);
    }

    #[test]
    fn flags_set_hands_the_plugins_values_to_the_environment() {
        let store = scratch_store("flags-set");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("flags-set");
        fake();

        let req = call("flags.set", serde_json::json!({"values": {"FFlagFoo": "true", "FIntBar": 3}}));
        let res = dispatch("tuner", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(matches!(res, Response::Ok { .. }), "{res:?}");

        let writes = fake().flag_writes.lock().unwrap();
        let (id, values) =
            writes.iter().rev().find(|(id, _)| id == "tuner").expect("the write should reach the environment");
        assert_eq!(id, "tuner");
        assert_eq!(values["FFlagFoo"], "true");
        assert_eq!(values["FIntBar"], "3", "a non-string value is sent as its JSON text");
    }

    #[test]
    fn events_publish_is_refused_before_a_declare_through_the_real_dispatch() {
        // The same refusal `cordial_plugins::host::Session` proves in its own
        // tests, checked here against the real host's `dispatch` and its
        // shared registry, not the test-only `Session` construct.
        let store = scratch_store("events-undeclared");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("events-undeclared");
        let req = call("events.publish", serde_json::json!({"type": "flag-manager/profile-changed", "payload": {}}));
        let res = dispatch("evil", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("may not publish"), "{message}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_plugin_may_declare_then_publish_on_its_own_type_through_the_real_dispatch() {
        let store = scratch_store("events-declare-publish");
        let mut presence = DiscordPresence::new();
        let shared = Shared::new();
        let plugin_dir = scratch_plugin_dir("events-declare-publish");

        let declared = dispatch(
            "flag-manager",
            &call("events.declare", serde_json::json!({"name": "profile-changed"})),
            &store,
            &mut presence,
            &shared,
            &plugin_dir,
            &[],
        );
        let event_type = match declared {
            Response::Ok { result, .. } => result["type"].as_str().unwrap().to_string(),
            other => panic!("expected declare to succeed, got {other:?}"),
        };
        assert_eq!(event_type, "flag-manager/profile-changed");

        let published = dispatch(
            "flag-manager",
            &call("events.publish", serde_json::json!({"type": event_type, "payload": {"slot": 2}})),
            &store,
            &mut presence,
            &shared,
            &plugin_dir,
            &[],
        );
        // No subscriber is registered in `shared.writers` at all here, and
        // that must not be an error: publishing to nobody is exactly what a
        // plugin does before anything has subscribed yet.
        assert!(matches!(published, Response::Ok { .. }), "{published:?}");
    }

    /// The property the `Shared`/`Writer` refactor exists for, proven against
    /// a real Deno process and the exact `dispatch` a running Cordial calls —
    /// not `cordial_plugins::host::Session::handle`, which is still
    /// constructed nowhere outside that crate's own tests and still never
    /// serves a request inside the real client. (Its `Pump` now does: the
    /// core bus below reuses it rather than growing a second one. `Session`
    /// itself remains test-only.) If this regressed, `events.publish` would
    /// answer `Ok` while silently reaching nobody: exactly the "recorded but
    /// not enforced" shape this file's wiring exists to close.
    #[test]
    fn a_published_event_reaches_a_real_subscriber_through_the_shared_writer_map() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }

        let shared = Shared::new();
        let store = scratch_store("events-cross-process");
        let plugin_dir = scratch_plugin_dir("events-cross-process");

        // The publisher is simulated from the Rust side — declaring and
        // publishing are pure `dispatch` calls with no process behind
        // them — the same choice `cordial-plugins`' own
        // `events_integration.rs` makes, and for the same reason: a second
        // Deno process that only ever declares and publishes would test
        // nothing this file does not already exercise by calling `dispatch`
        // directly.
        let mut publisher_presence = DiscordPresence::new();
        let declared = dispatch(
            "flag-manager",
            &call("events.declare", serde_json::json!({"name": "profile-changed"})),
            &store,
            &mut publisher_presence,
            &shared,
            &plugin_dir,
            &[],
        );
        let event_type = match declared {
            Response::Ok { result, .. } => result["type"].as_str().unwrap().to_string(),
            other => panic!("flag-manager should have been able to declare its own type, got {other:?}"),
        };

        // The subscriber has to be a real process: receiving a push over
        // stdio, from a thread that made no request for it, is the part that
        // cannot be faked without a genuine second pipe on the other end.
        // Reuses `cordial-plugins`' own fixture rather than a copy of it —
        // it declares nothing this crate does, only what a subscriber-only
        // plugin does.
        let entry =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/events_subscriber.ts");
        let mut launcher = PluginProc::spawn("launcher", &entry).expect("deno should start");
        shared.writers.lock().unwrap().insert("launcher".to_string(), launcher.writer());

        let mut launcher_presence = DiscordPresence::new();
        let mut logs: Vec<String> = Vec::new();
        let mut published = false;
        while let Some(Ok(req)) = launcher.next_request() {
            if req.method == "log.write" {
                let message = req.params["message"].as_str().unwrap_or_default().to_string();
                launcher.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
                logs.push(message);
                if logs.len() >= 2 {
                    break;
                }
                continue;
            }

            let res = dispatch("launcher", &req, &store, &mut launcher_presence, &shared, &plugin_dir, &[]);
            let subscribed_ok = req.method == "events.subscribe" && matches!(res, Response::Ok { .. });
            launcher.reply(&res).unwrap();

            if subscribed_ok && !published {
                published = true;
                // Now that the subscriber is actually registered, publish —
                // this is the call that should write a `Push` into
                // `launcher`'s stdin from a completely different thread's
                // point of view than the one reading it here.
                let pub_res = dispatch(
                    "flag-manager",
                    &call("events.publish", serde_json::json!({"type": event_type, "payload": {"slot": 3}})),
                    &store,
                    &mut publisher_presence,
                    &shared,
                    &plugin_dir,
                    &[],
                );
                assert!(matches!(pub_res, Response::Ok { .. }), "publish should succeed: {pub_res:?}");
            }
        }
        launcher.kill();

        assert!(published, "the test should have reached the point of publishing");
        let joined = logs.join("\n");
        assert!(joined.contains("subscribed: ok"), "got:\n{joined}");
        assert!(joined.contains("push: flag-manager/profile-changed"), "got:\n{joined}");
        assert!(joined.contains(r#""slot":3"#), "got:\n{joined}");
    }

    #[test]
    fn a_subscriber_that_stops_reading_does_not_hold_the_writers_lock() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }
        let shared = Shared::new();
        let store = scratch_store("events-stalled");
        let plugin_dir = scratch_plugin_dir("events-stalled");
        let entry = plugin_dir.join("deaf.ts");
        std::fs::write(&entry, "setTimeout(() => {}, 30_000);\n").unwrap();
        let mut presence = DiscordPresence::new();
        let declare = call("events.declare", serde_json::json!({"name": "changed"}));
        let event_type = match dispatch("talker", &declare, &store, &mut presence, &shared, &plugin_dir, &[]) {
            Response::Ok { result, .. } => result["type"].as_str().unwrap().to_string(),
            other => panic!("declare failed: {other:?}"),
        };
        let subscribe = call("events.subscribe", serde_json::json!({"type": event_type}));
        let subscribed = dispatch("deaf", &subscribe, &store, &mut presence, &shared, &plugin_dir, &[]);
        assert!(matches!(subscribed, Response::Ok { .. }), "{subscribed:?}");
        let mut deaf = PluginProc::spawn("deaf", &entry).expect("deno should start");
        shared.writers.lock().unwrap().insert("deaf".to_string(), deaf.writer());

        // Far more than a pipe holds, so the write cannot finish.
        let publish = call("events.publish", serde_json::json!({"type": event_type, "payload": "x".repeat(1 << 22)}));
        let writers = shared.writers.clone();
        let publisher = std::thread::spawn(move || {
            dispatch("talker", &publish, &store, &mut presence, &shared, &plugin_dir, &[]);
        });
        std::thread::sleep(std::time::Duration::from_secs(2));
        let (stalled, free) = (!publisher.is_finished(), writers.try_lock().is_ok());
        deaf.kill();
        let _ = publisher.join();
        assert!(stalled, "the publish was meant to be stuck on a full pipe");
        assert!(free, "the writers lock was held across the write");
    }

    /// The process-global `SHARED` is one map for the whole test binary, and
    /// `cargo test` runs these on parallel threads. A second test registering
    /// a listener holding `lifecycle.read` while the first counts recipients
    /// would make `sent` two -- a failure that has nothing to do with what
    /// either test is about and would appear only sometimes. Every test that
    /// touches the global map takes this first.
    static GLOBAL_MAP: Mutex<()> = Mutex::new(());

    /// A core event published through `publish_core` reaches a real Deno subscriber, using
    /// `cordial-plugins`' fixture that reports every push it receives.
    ///
    /// **The control is the second plugin**, granted everything except `lifecycle.read`;
    /// without it a bus that delivered to everybody would pass.
    #[test]
    fn a_core_event_reaches_the_plugin_holding_its_capability_and_no_other() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }

        let _serialised = GLOBAL_MAP.lock().unwrap_or_else(|e| e.into_inner());
        let store = scratch_store("core-events");
        let plugin_dir = scratch_plugin_dir("core-events");
        let entry =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/events_subscriber.ts");

        let mut listener = PluginProc::spawn("core-listener", &entry).expect("deno should start");
        let mut deaf = PluginProc::spawn("core-deaf", &entry).expect("deno should start");

        // Everything except lifecycle.read for the control, so the only
        // difference between the two plugins is the one capability under
        // test. Granting it nothing at all would leave "it was ignored
        // because it holds nothing" as an alternative explanation.
        let hearing: BTreeSet<Capability> = [Capability::LifecycleRead, Capability::Log].into_iter().collect();
        let deafened: BTreeSet<Capability> =
            Capability::all().iter().copied().filter(|c| *c != Capability::LifecycleRead).collect();

        register_for_test("core-listener", &listener, hearing);
        register_for_test("core-deaf", &deaf, deafened);

        // The client's own call, by name, exactly as `bin/load/` makes it.
        let delivered =
            publish_core(cordial_plugins::core_events::CLIENT_LAUNCH, serde_json::json!({"profile": "default"}));
        assert_eq!(
            delivered,
            Delivered { sent: 1, dropped: 0 },
            "exactly the plugin holding lifecycle.read should have been offered it"
        );
        assert!(
            flush_core_events(std::time::Duration::from_secs(5)).is_empty(),
            "the queue should have drained well inside five seconds"
        );

        // Written after the flush, so it cannot overtake the core event on
        // the way down either pipe — which is what lets the control below
        // assert an absence rather than merely a timeout. It also guarantees
        // both processes say *something*, so a regression fails this test
        // rather than hanging it on a `next_request` that never returns.
        let sentinel = Push { event: "test/sentinel".into(), payload: serde_json::Value::Null };
        for id in ["core-listener", "core-deaf"] {
            let writers = shared().writers.lock().unwrap_or_else(|e| e.into_inner());
            writers.get(id).expect("registered above").push(&sentinel).unwrap();
        }

        let heard = drive_until_sentinel(&mut listener, "core-listener", &store, &plugin_dir);
        let ignored = drive_until_sentinel(&mut deaf, "core-deaf", &store, &plugin_dir);

        listener.kill();
        deaf.kill();
        let mut listeners = shared().listeners.lock().unwrap_or_else(|e| e.into_inner());
        let mut writers = shared().writers.lock().unwrap_or_else(|e| e.into_inner());
        for id in ["core-listener", "core-deaf"] {
            listeners.remove(id);
            writers.remove(id);
        }
        drop(listeners);
        drop(writers);

        let heard = heard.join("\n");
        assert!(heard.contains("push: cordial/client.launch"), "got:\n{heard}");
        assert!(heard.contains(r#""profile":"default""#), "got:\n{heard}");

        let ignored = ignored.join("\n");
        assert!(
            !ignored.contains("cordial/client.launch"),
            "a plugin without lifecycle.read must hear nothing, got:\n{ignored}"
        );
        assert!(ignored.contains("push: test/sentinel"), "the control should still be alive, got:\n{ignored}");
    }

    /// The direction `core_events.rs` asserts, held to at this end too: an
    /// event with no entry in the closed table requires a capability nobody
    /// holds, so it reaches nobody — rather than falling through to a prefix
    /// check that happens to pass. Needs no plugin at all, which is the
    /// point: the refusal happens before anything is looked up.
    #[test]
    fn a_core_event_missing_from_the_capability_table_reaches_nobody() {
        fake();
        assert_eq!(publish_core("network.connected", serde_json::json!({"host": "example"})), Delivered::default());
    }

    /// Publishing stays bounded on the path the client calls, against a wedged plugin. The
    /// `cordial-plugins` test of the same shape drives `Session`, so a regression here (the
    /// direct `Writer` in place of the `Pump`, or waiting on the listeners lock) would leave it
    /// green.
    ///
    /// `deaf_plugin.ts` holds the pipe open and never reads, so the pipe fills and the pump
    /// blocks. A reading fixture would drain the queue and prove nothing.
    #[test]
    fn publishing_a_core_event_is_bounded_time_however_far_behind_the_plugin_is() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }
        let _serialised = GLOBAL_MAP.lock().unwrap_or_else(|e| e.into_inner());

        let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/deaf_plugin.ts");
        let mut behind = PluginProc::spawn("core-behind", &entry).expect("deno should start");
        register_for_test("core-behind", &behind, [Capability::LifecycleRead, Capability::Log].into_iter().collect());

        // Comfortably more than QUEUE_DEPTH and more than a pipe will take,
        // with a payload big enough that it cannot all be buffered.
        let big = serde_json::json!({ "pad": "x".repeat(4096) });
        let started = std::time::Instant::now();
        let mut dropped = 0usize;
        for _ in 0..4000 {
            dropped += publish_core(cordial_plugins::core_events::CLIENT_LAUNCH, big.clone()).dropped;
        }
        let took = started.elapsed();

        let reported = undelivered_core_events();
        behind.kill();
        shared().listeners.lock().unwrap_or_else(|e| e.into_inner()).remove("core-behind");
        shared().writers.lock().unwrap_or_else(|e| e.into_inner()).remove("core-behind");

        assert!(
            took < std::time::Duration::from_secs(10),
            "publishing 4000 core events took {took:?}; the client's cost is tracking \
             the plugin's speed, which is the one property ADR-026 says this bus must have"
        );
        assert!(dropped > 0, "a plugin this far behind should have missed something");
        // And the loss is counted rather than silent, by name, which is what
        // the shutdown report reads.
        assert_eq!(
            reported.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
            vec!["core-behind"],
            "the drop should be attributed to the plugin that could not keep up"
        );
        eprintln!("published 4000 in {took:?}, {dropped} dropped");
    }

    /// **The shutdown budget is the whole budget, not each plugin's share.**
    ///
    /// `Pump::flush` takes a fresh deadline per call, so the obvious loop over
    /// it costs `limit` times however many plugins are running -- a number the
    /// user chooses by installing plugins -- while `bin/load/` prints a line
    /// promising 500 ms. That is a bound the code could not keep, and this is
    /// the test that would notice it coming back: two plugins that cannot take
    /// what they were sent, one budget, and an elapsed time closer to one
    /// budget than to two.
    ///
    /// The margin is wide on purpose. What it has to separate is 400 ms from
    /// 800 ms, so a slow machine has to be twice as slow before this becomes
    /// a false failure, and the sleep inside `Pump::flush` is 2 ms.
    #[test]
    fn the_shutdown_flush_is_bounded_once_rather_than_once_per_plugin() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }
        let _serialised = GLOBAL_MAP.lock().unwrap_or_else(|e| e.into_inner());

        let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/deaf_plugin.ts");
        let hearing: BTreeSet<Capability> = [Capability::LifecycleRead, Capability::Log].into_iter().collect();
        let mut procs: Vec<PluginProc> = Vec::new();
        for id in ["core-stuck-a", "core-stuck-b"] {
            let proc = PluginProc::spawn(id, &entry).expect("deno should start");
            register_for_test(id, &proc, hearing.clone());
            procs.push(proc);
        }

        // Enough to fill both pipes and both queues, so each has something
        // outstanding when the flush runs. Against `events_subscriber.ts` this
        // drained in 35 ms and the test proved nothing: it reads as fast as the
        // pump writes. `deaf_plugin.ts` never reads at all, which is what puts
        // and keeps a queue in the state being measured.
        let big = serde_json::json!({ "pad": "x".repeat(4096) });
        for _ in 0..1000 {
            publish_core(cordial_plugins::core_events::CLIENT_LAUNCH, big.clone());
        }

        let budget = std::time::Duration::from_millis(400);
        let started = std::time::Instant::now();
        let stuck = flush_core_events(budget);
        let took = started.elapsed();

        for mut proc in procs {
            proc.kill();
        }
        let mut listeners = shared().listeners.lock().unwrap_or_else(|e| e.into_inner());
        let mut writers = shared().writers.lock().unwrap_or_else(|e| e.into_inner());
        for id in ["core-stuck-a", "core-stuck-b"] {
            listeners.remove(id);
            writers.remove(id);
        }
        drop(listeners);
        drop(writers);

        assert_eq!(stuck, vec!["core-stuck-a", "core-stuck-b"], "both should be named, and by name");
        assert!(
            took < std::time::Duration::from_millis(600),
            "the flush took {took:?} against a 400 ms budget for two plugins; a deadline \
             per plugin rather than one shared is what that looks like"
        );
    }

    /// Register a spawned fixture on both shared maps the way `start_all`
    /// does, so the test exercises the real `publish_core` rather than a
    /// stand-in for it.
    fn register_for_test(id: &str, proc: &PluginProc, granted: BTreeSet<Capability>) {
        shared().writers.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), proc.writer());
        shared()
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), Listener { pump: Arc::new(Pump::start(proc.writer())), granted });
    }

    /// Serve `proc` until it reports the sentinel push, returning every log
    /// line it produced. Terminates whether or not the core event arrived,
    /// which is what keeps a regression a failure rather than a hang.
    fn drive_until_sentinel(proc: &mut PluginProc, id: &str, store: &Store, plugin_dir: &Path) -> Vec<String> {
        let mut presence = DiscordPresence::new();
        let mut logs: Vec<String> = Vec::new();
        while let Some(Ok(req)) = proc.next_request() {
            if req.method == "log.write" {
                let message = req.params["message"].as_str().unwrap_or_default().to_string();
                let done = message.contains("test/sentinel");
                proc.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
                logs.push(message);
                if done {
                    break;
                }
                continue;
            }
            let res = dispatch(id, &req, store, &mut presence, shared(), plugin_dir, &[]);
            if proc.reply(&res).is_err() {
                break;
            }
        }
        logs
    }

    #[test]
    fn resolve_within_refuses_a_path_that_would_escape_the_base() {
        let base = std::env::temp_dir().join("cordial-plugin-host-resolve-within-test");
        for bad in ["..", "../elsewhere", "/etc/passwd", "a/../../b"] {
            assert!(resolve_within(&base, bad).is_err(), "{bad:?} should have been refused");
        }
        assert_eq!(resolve_within(&base, "overlay").unwrap(), base.join("overlay"));
        assert_eq!(resolve_within(&base, "a/b").unwrap(), base.join("a/b"));
    }

    // The bug this file exists to fix: `start_all` discovered every plugin
    // with a nonempty grant and never once asked `enablement::is_enabled`,
    // so Settings' switch wrote `plugin-enabled.json` and nothing read it
    // back. These exercise the same decision `start_all` now makes —
    // `enabled_in_profile`, called before a plugin's grants are even looked
    // at — on a scratch profile directory, rather than against real
    // discovered plugins and spawned processes, which is what `start_all`
    // itself talks to and is not something a unit test should stand up.

    fn scratch_profile(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cordial-plugin-host-enablement-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_plugin_explicitly_disabled_does_not_start() {
        let dir = scratch_profile("disabled");
        enablement::set_enabled(&dir, "flag-inspector", false).unwrap();
        assert!(!enabled_in_profile(&dir, "flag-inspector"), "Settings turned this off; start_all must not spawn it");
    }

    #[test]
    fn a_plugin_explicitly_enabled_does_start() {
        let dir = scratch_profile("enabled");
        // Written explicitly rather than left absent, so this test is
        // distinct from the absence case below: this covers the entry
        // reading `true`, not merely "nobody wrote anything".
        enablement::set_enabled(&dir, "flag-inspector", false).unwrap();
        enablement::set_enabled(&dir, "flag-inspector", true).unwrap();
        assert!(enabled_in_profile(&dir, "flag-inspector"));
    }

    #[test]
    fn a_plugin_absent_from_the_file_defaults_to_enabled() {
        // The design question this change had to answer: an installed
        // plugin the user has never touched must not be silently disabled
        // by wiring `start_all` up to enablement. `enablement.rs`'s own
        // contract is "absence means enabled" (see its module docs and
        // `is_enabled`); this asserts that `start_all`'s call site actually
        // gets that answer, rather than assuming the wrapper forwards it
        // correctly.
        let dir = scratch_profile("absent");
        assert!(!std::path::Path::new(&enablement::path_in(&dir)).exists());
        assert!(enabled_in_profile(&dir, "a-plugin-nobody-has-an-opinion-about"));
    }

    #[test]
    fn a_grant_written_after_the_broker_was_built_still_reaches_it() {
        // The bug: `start_all` used to read the grants file exactly once and
        // never again, so a capability switched on in Settings while a
        // plugin was already running had no effect until the next launch.
        // This pins `refresh_grant`, the fix, against exactly that sequence:
        // build a broker with nothing granted, write a grant afterwards, and
        // check the broker sees it without being told to.
        let dir = scratch_profile("live-grant");
        let path = grants::path_in(&dir);
        let mut broker = Broker::new();
        let shared = Shared::new();
        let mut last_seen = None;
        refresh_grant(&path, "discord-presence", &mut broker, &shared, &mut last_seen);
        assert!(!broker.allows("discord-presence", Capability::PresenceSet));

        // Sleep past filesystem mtime resolution before writing, or a grant
        // fast enough to land in the same tick as the first read could keep
        // the same `mtime` and be missed by the very check this test exists
        // to prove works.
        std::thread::sleep(std::time::Duration::from_millis(1050));
        grants::set(&path, "discord-presence", Capability::PresenceSet, true).unwrap();

        refresh_grant(&path, "discord-presence", &mut broker, &shared, &mut last_seen);
        assert!(
            broker.allows("discord-presence", Capability::PresenceSet),
            "a grant written after the broker existed must still reach it"
        );
    }

    // `refresh_grant` also updates `shared`'s `Listener` for this plugin, so
    // that a live grant reaches `flush_core_events`'s gate and not only
    // `broker`'s -- see the function's own doc comment for why the second
    // snapshot matters as much as the first. That half is exercised by
    // review rather than by a test here: constructing a `Listener` needs a
    // real `Writer`, which this crate can only obtain from a spawned Deno
    // process (`PluginProc::spawn`), and every test in this file that pays
    // that cost already does so to test something Deno-shaped -- adding one
    // solely to observe a `BTreeSet` field copy would be the heaviest
    // possible test for the smallest possible claim. The two tests below
    // cover the `broker` half, which shares the same `modified != last_seen`
    // gate and the same `grants::load` call as the `Listener` half.
    #[test]
    fn refresh_grant_does_nothing_when_the_file_has_not_changed() {
        // The other half of the same fix: this runs on every request a
        // plugin makes, so it must not re-read and re-grant when nothing
        // changed — that would be a stat and a parse on every call for no
        // reason, and `Broker::grant` replaces rather than accumulates, so a
        // spurious regrant would at least be harmless but is still work this
        // function exists to avoid doing needlessly.
        let dir = scratch_profile("live-grant-unchanged");
        let path = grants::path_in(&dir);
        grants::set(&path, "p", Capability::Log, true).unwrap();
        let mut broker = Broker::new();
        let shared = Shared::new();
        let mut last_seen = None;
        refresh_grant(&path, "p", &mut broker, &shared, &mut last_seen);
        assert!(broker.allows("p", Capability::Log));
        let seen_after_first = last_seen;

        refresh_grant(&path, "p", &mut broker, &shared, &mut last_seen);
        assert_eq!(last_seen, seen_after_first, "no write happened, so the recorded mtime must not move");
    }

    #[test]
    fn a_denial_is_recorded_once_even_if_the_call_is_retried() {
        // `denials::record` is idempotent on disk, but this pins the other
        // half: the serving loop's own `denied_already` set must stop it
        // from opening and rewriting the file for a plugin that keeps
        // asking for something it does not have, which is exactly what a
        // plugin retrying a refused call would do.
        let dir = scratch_profile("denial-once");
        let path = denials::path_in(&dir);
        let mut denied_already: BTreeSet<Capability> = BTreeSet::new();

        for _ in 0..3 {
            if denied_already.insert(Capability::PresenceSet) {
                denials::record(&path, "discord-presence", Capability::PresenceSet).unwrap();
            }
        }
        assert_eq!(denials::load(&path)["discord-presence"].len(), 1);
    }

    #[test]
    fn a_log_line_is_appended_for_a_terminal_that_is_not_there_to_read_it() {
        // Stderr is invisible on a packaged or Flatpak launch with no
        // terminal attached — this pins the file that exists so a plugin's
        // own report of what it did survives that launch too.
        let dir = scratch_profile("plugin-log");
        append_plugin_log(&dir, "discord-presence", "presence.set on launch came back: ok");
        append_plugin_log(&dir, "discord-presence", "presence.set on ready came back: ok");
        let text = std::fs::read_to_string(dir.join("plugin.log")).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("[discord-presence] presence.set on launch came back: ok"));
    }

    #[test]
    fn plugins_logging_at_once_do_not_share_a_line() {
        let dir = scratch_profile("plugin-log-threads");
        std::thread::scope(|s| {
            for id in ["one", "two", "three", "four"] {
                let dir = &dir;
                s.spawn(move || (0..500).for_each(|_| append_plugin_log(dir, id, "first\nsecond")));
            }
        });
        let text = std::fs::read_to_string(dir.join("plugin.log")).unwrap();
        assert_eq!(text.lines().count(), 4 * 500 * 2);
        for line in text.lines() {
            let (id, rest) = line.split_once("] ").unwrap_or_else(|| panic!("garbled: {line:?}"));
            assert!(["[one", "[two", "[three", "[four"].contains(&id), "garbled: {line:?}");
            assert!(["first", "second"].contains(&rest), "garbled: {line:?}");
        }
    }

    #[test]
    fn a_full_plugin_log_is_moved_aside_and_only_one_is_kept() {
        let dir = scratch_profile("plugin-log-cap");
        for n in 0..100 {
            append_plugin_log_capped(&dir, "chatty", &format!("line {n:03}"), 200);
        }
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert!(read("plugin.log").ends_with("[chatty] line 099\n"));
        // A single message larger than the cap is cut to it.
        append_plugin_log_capped(&dir, "chatty", &"x\n".repeat(1000), 200);
        assert!(read("plugin.log").len() <= 200 && read("plugin.log.1").len() <= 200);
        // One long line too, and not in the middle of a character.
        append_plugin_log_capped(&dir, "chatty", &"é".repeat(1000), 200);
        let cut = read("plugin.log");
        assert!(cut.len() <= 200 && cut.starts_with("[chatty] éé") && cut.ends_with("é\n"), "{cut:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    // ---- the reconciler must not retry a start that cannot succeed --------
    //
    // Measured live: three plugins and no Deno gave a "now wanted, starting"
    // attempt and a failure line for every plugin every second, for the
    // whole session. These drive `reconcile_tick_with` with a stand-in for
    // the spawn, the interpreter lookup and the log, so what is being counted
    // is the reconciler's decision and not a process.

    use std::cell::{Cell, RefCell};

    /// A root with one installed plugin, granted `log`, in a profile that
    /// has nothing else in it.
    fn reconcile_fixture(tag: &str, ids: &[&str]) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("cordial-plugin-host-reconcile-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        let system = root.join("system");
        let user = root.join("user");
        let profile = root.join("profile");
        for d in [&system, &user, &profile] {
            std::fs::create_dir_all(d).unwrap();
        }
        let mut grants = serde_json::Map::new();
        for id in ids {
            let dir = user.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("plugin.json"),
                format!(r#"{{"id":"{id}","entry":"main.ts","capabilities":["log"]}}"#),
            )
            .unwrap();
            std::fs::write(dir.join("main.ts"), "// v1\n").unwrap();
            grants.insert((*id).into(), serde_json::json!(["log"]));
        }
        std::fs::write(grants::path_in(&profile), serde_json::Value::Object(grants).to_string()).unwrap();
        (root, system, user, profile)
    }

    /// What a successful spawn leaves behind for the next tick to compare
    /// against, without a process.
    fn pretend_running(shared: &Shared, plugin: &manifest::Plugin, granted: BTreeSet<Capability>) {
        shared.running.lock().unwrap().insert(
            plugin.manifest.id.clone(),
            RunningPlugin {
                pid: 0,
                snapshot: cordial_plugins::reconcile::Snapshot {
                    fingerprint: cordial_plugins::reconcile::fingerprint_of(plugin),
                    granted,
                    version: plugin.manifest.version.clone(),
                },
            },
        );
    }

    #[test]
    fn a_missing_runtime_is_tried_once_and_reported_once() {
        let (root, system, user, profile) = reconcile_fixture("no-runtime", &["alpha", "beta"]);
        let shared = Shared::new();
        let attempts = Cell::new(0usize);
        let log = RefCell::new(Vec::<String>::new());
        let hooks = Hooks {
            runtime_present: &|| false,
            spawn: &|_, _, _| {
                attempts.set(attempts.get() + 1);
                Spawn::Failed {
                    kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing,
                    detail: "Deno is not installed".into(),
                }
            },
            say: &|line| log.borrow_mut().push(line.to_string()),
            now: &std::time::Instant::now,
            health: &|_, _| {},
        };

        for _ in 0..25 {
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }

        assert_eq!(attempts.get(), 2, "one attempt per plugin over 25 ticks, not one per tick");
        let log = log.borrow();
        let starting = log.iter().filter(|l| l.contains("now wanted")).count();
        let waiting: Vec<_> = log.iter().filter(|l| l.contains("waiting for Deno")).collect();
        assert_eq!(starting, 2, "{log:#?}");
        assert_eq!(waiting.len(), 1, "one line for all of them: {log:#?}");
        assert!(waiting[0].contains("alpha") && waiting[0].contains("beta"), "{}", waiting[0]);
        assert_eq!(log.len(), 3, "nothing else is said: {log:#?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_next_tick_after_the_runtime_appears_starts_the_plugin() {
        let (root, system, user, profile) = reconcile_fixture("runtime-appears", &["alpha"]);
        let shared = Shared::new();
        let present = Cell::new(false);
        let attempts = Cell::new(0usize);
        let log = RefCell::new(Vec::<String>::new());
        let hooks = Hooks {
            runtime_present: &|| present.get(),
            spawn: &|plugin, _, tracked| {
                attempts.set(attempts.get() + 1);
                if present.get() {
                    pretend_running(&shared, plugin, tracked);
                    Spawn::Started
                } else {
                    Spawn::Failed {
                        kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing,
                        detail: "Deno is not installed".into(),
                    }
                }
            },
            say: &|line| log.borrow_mut().push(line.to_string()),
            now: &std::time::Instant::now,
            health: &|_, _| {},
        };

        for _ in 0..5 {
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }
        assert_eq!(attempts.get(), 1);
        assert!(shared.blocked.lock().unwrap().contains_key("alpha"));

        present.set(true);
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        assert_eq!(attempts.get(), 2, "the tick after Deno appears must start it: {:#?}", log.borrow());
        assert!(shared.running.lock().unwrap().contains_key("alpha"));
        assert!(shared.blocked.lock().unwrap().is_empty(), "started, so no longer waiting");

        for _ in 0..5 {
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }
        assert_eq!(attempts.get(), 2, "running, so left alone");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failure_the_same_files_cannot_get_past_waits_for_the_files_to_change() {
        let (root, system, user, profile) = reconcile_fixture("permanent", &["alpha"]);
        let shared = Shared::new();
        let attempts = Cell::new(0usize);
        let log = RefCell::new(Vec::<String>::new());
        let hooks = Hooks {
            runtime_present: &|| true,
            spawn: &|_, _, _| {
                attempts.set(attempts.get() + 1);
                Spawn::Failed {
                    kind: cordial_plugins::reconcile::BlockKind::Permanent,
                    detail: "entry must be a path inside the plugin directory".into(),
                }
            },
            say: &|line| log.borrow_mut().push(line.to_string()),
            now: &std::time::Instant::now,
            health: &|_, _| {},
        };

        for _ in 0..10 {
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }
        assert_eq!(attempts.get(), 1);
        assert_eq!(log.borrow().iter().filter(|l| l.contains("not retrying")).count(), 1);

        // Editing the plugin is a different plugin, and gets its attempt.
        std::fs::write(user.join("alpha").join("main.ts"), "// v2\n").unwrap();
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        assert_eq!(attempts.get(), 2);
        for _ in 0..10 {
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }
        assert_eq!(attempts.get(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_passing_spawn_error_backs_off_instead_of_retrying_every_tick() {
        let (root, system, user, profile) = reconcile_fixture("transient", &["alpha"]);
        let shared = Shared::new();
        let attempts = Cell::new(0usize);
        let t0 = std::time::Instant::now();
        let clock = Cell::new(t0);
        let hooks = Hooks {
            runtime_present: &|| true,
            spawn: &|_, _, _| {
                attempts.set(attempts.get() + 1);
                Spawn::Failed {
                    kind: cordial_plugins::reconcile::BlockKind::Transient,
                    detail: "could not start: Resource temporarily unavailable".into(),
                }
            },
            say: &|_| {},
            now: &|| clock.get(),
            health: &|_, _| {},
        };
        // A second at a time, the way the real thread ticks: attempts land at
        // 0s, then 2s later, then 4s after that, not once per tick.
        for second in 0..=6u64 {
            clock.set(t0 + std::time::Duration::from_secs(second));
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }
        assert_eq!(attempts.get(), 3, "attempts at 0s, 2s and 6s out of seven ticks");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn disabling_and_re_enabling_a_waiting_plugin_is_a_fresh_attempt() {
        let (root, system, user, profile) = reconcile_fixture("toggle", &["alpha"]);
        let shared = Shared::new();
        let attempts = Cell::new(0usize);
        let hooks = Hooks {
            runtime_present: &|| false,
            spawn: &|_, _, _| {
                attempts.set(attempts.get() + 1);
                Spawn::Failed {
                    kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing,
                    detail: "Deno is not installed".into(),
                }
            },
            say: &|_| {},
            now: &std::time::Instant::now,
            health: &|_, _| {},
        };
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        assert_eq!(attempts.get(), 1);

        std::fs::write(enablement::path_in(&profile), r#"{"alpha": false}"#).unwrap();
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        assert!(shared.blocked.lock().unwrap().is_empty(), "no longer wanted, so nothing to wait on");

        std::fs::write(enablement::path_in(&profile), r#"{"alpha": true}"#).unwrap();
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        assert_eq!(attempts.get(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Stand-in for `serve`'s cleanup tail: while alive, removes from
    /// `running` and `stopping` any id `stop_one` has asked to stop, which is
    /// what lets a test run a real `Restart` without a process to kill.
    struct Reaper {
        done: Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Reaper {
        fn start(shared: &Shared) -> Reaper {
            let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = done.clone();
            let shared = shared.clone();
            let thread = std::thread::spawn(move || {
                while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                    let ids: Vec<String> = shared.stopping.lock().unwrap().iter().cloned().collect();
                    for id in ids {
                        shared.running.lock().unwrap().remove(&id);
                        shared.stopping.lock().unwrap().remove(&id);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            });
            Reaper { done, thread: Some(thread) }
        }
    }

    impl Drop for Reaper {
        fn drop(&mut self) {
            self.done.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Rewrite `id`'s manifest to request exactly `caps` at `version`.
    fn rewrite_manifest(user: &Path, id: &str, version: &str, caps: &[&str]) {
        let caps = caps.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(",");
        std::fs::write(
            user.join(id).join("plugin.json"),
            format!(r#"{{"id":"{id}","entry":"main.ts","version":"{version}","capabilities":[{caps}]}}"#),
        )
        .unwrap();
    }

    fn grant(profile: &Path, id: &str, caps: &[&str]) {
        std::fs::write(grants::path_in(profile), serde_json::json!({ id: caps }).to_string()).unwrap();
    }

    /// One plugin, `alpha`, running with `running` granted and holding
    /// `granted` in the profile, then rewritten to request `requested` at
    /// 2.0.0. The stand-in spawn records what it was given and reports
    /// success.
    struct Update {
        root: PathBuf,
        system: PathBuf,
        user: PathBuf,
        profile: PathBuf,
        shared: Shared,
        _reaper: Reaper,
        spawned: RefCell<Vec<(BTreeSet<Capability>, BTreeSet<Capability>)>>,
        health: RefCell<Vec<(String, Option<String>)>>,
        log: RefCell<Vec<String>>,
    }

    impl Update {
        fn new(tag: &str, granted: &[&str], requested: &[&str]) -> Update {
            let (root, system, user, profile) = reconcile_fixture(tag, &["alpha"]);
            grant(&profile, "alpha", granted);
            let shared = Shared::new();
            let plugin = manifest::discover(&user).remove(0);
            pretend_running(&shared, &plugin, granted.iter().filter_map(|c| Capability::parse(c)).collect());
            let _reaper = Reaper::start(&shared);
            rewrite_manifest(&user, "alpha", "2.0.0", requested);
            Update {
                root,
                system,
                user,
                profile,
                shared,
                _reaper,
                spawned: RefCell::new(Vec::new()),
                health: RefCell::new(Vec::new()),
                log: RefCell::new(Vec::new()),
            }
        }

        fn tick(&self, times: usize) {
            let hooks = Hooks {
                runtime_present: &|| true,
                spawn: &|plugin, effective, tracked| {
                    self.spawned.borrow_mut().push((effective, tracked.clone()));
                    pretend_running(&self.shared, plugin, tracked);
                    Spawn::Started
                },
                say: &|line| self.log.borrow_mut().push(line.to_string()),
                now: &std::time::Instant::now,
                health: &|id, message| self.health.borrow_mut().push((id.to_string(), message.map(str::to_string))),
            };
            for _ in 0..times {
                reconcile_tick_with(&self.system, &self.user, &self.profile, &hooks, &self.shared);
            }
        }

        fn running(&self) -> bool {
            self.shared.running.lock().unwrap().contains_key("alpha")
        }
    }

    impl Drop for Update {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn caps(names: &[&str]) -> BTreeSet<Capability> {
        names.iter().filter_map(|c| Capability::parse(c)).collect()
    }

    /// The bypass: an update asking only for something never granted was
    /// stopped by the `Restart` branch and then started by the very next
    /// tick's `Start`, on the raw grants-file entry.
    #[test]
    fn an_update_requesting_nothing_granted_does_not_start_on_a_later_tick() {
        let t = Update::new("update-bypass", &["log"], &["url.open"]);
        t.tick(8);
        assert!(
            t.spawned.borrow().is_empty(),
            "an update the profile has not approved was started with {:?}",
            t.spawned.borrow()
        );
        assert!(!t.running());
    }

    #[test]
    fn an_update_waiting_for_approval_says_what_it_needs_once() {
        let t = Update::new("update-message", &["log"], &["url.open"]);
        t.tick(8);
        assert_eq!(
            t.health.borrow().as_slice(),
            [("alpha".to_string(), Some("Update needs approval: url.open".to_string()))],
            "one health entry, written when it was decided"
        );
        let log = t.log.borrow();
        assert_eq!(log.iter().filter(|l| l.contains("Update needs approval")).count(), 1, "{log:#?}");
        let entry = t.shared.blocked.lock().unwrap();
        assert_eq!(*entry["alpha"].blocked.kind(), cordial_plugins::reconcile::BlockKind::NeedsApproval);
    }

    #[test]
    fn approving_what_the_update_asks_for_starts_it_with_the_approved_grant() {
        let t = Update::new("update-approved", &["log", "flags.read"], &["url.open"]);
        t.tick(3);
        assert!(t.spawned.borrow().is_empty());

        // Approved in Settings: the grants file now holds what the update
        // asks for. It gets that, and not the `log` and `flags.read` it
        // never asked for again.
        grant(&t.profile, "alpha", &["log", "flags.read", "url.open"]);
        t.tick(1);
        assert_eq!(t.spawned.borrow().as_slice(), [(caps(&["url.open"]), caps(&["log", "flags.read", "url.open"]))]);
        assert!(t.running());
        assert!(t.shared.blocked.lock().unwrap().is_empty());
        assert!(t.shared.updating.lock().unwrap().is_empty());

        t.tick(5);
        assert_eq!(t.spawned.borrow().len(), 1, "running, so left alone");
    }

    #[test]
    fn granting_something_the_update_does_not_ask_for_does_not_start_it() {
        let t = Update::new("update-unrelated-grant", &["log"], &["url.open"]);
        t.tick(2);
        grant(&t.profile, "alpha", &["log", "notify.send"]);
        t.tick(6);
        assert!(t.spawned.borrow().is_empty(), "started with {:?}", t.spawned.borrow());
        assert!(!t.running());
    }

    #[test]
    fn a_further_update_that_asks_for_something_granted_lifts_the_wait() {
        let t = Update::new("update-fixed-again", &["log"], &["url.open"]);
        t.tick(3);
        assert!(t.spawned.borrow().is_empty());
        rewrite_manifest(&t.user, "alpha", "2.0.1", &["log"]);
        t.tick(1);
        assert_eq!(t.spawned.borrow().as_slice(), [(caps(&["log"]), caps(&["log"]))]);
    }

    #[test]
    fn an_update_asking_for_nothing_new_restarts_as_before() {
        let t = Update::new("update-normal", &["log", "flags.read"], &["log"]);
        t.tick(1);
        // Narrowed to the new manifest's request, tracked as the profile's
        // grant, exactly as before this change.
        assert_eq!(t.spawned.borrow().as_slice(), [(caps(&["log"]), caps(&["log", "flags.read"]))]);
        assert!(t.running());
        assert!(t.shared.blocked.lock().unwrap().is_empty());
        assert!(t.health.borrow().is_empty(), "nothing to warn about");
        t.tick(5);
        assert_eq!(t.spawned.borrow().len(), 1);
    }

    /// The same hole from the other side: the replacement was allowed to
    /// restart, its spawn failed for a passing reason, and the retry went
    /// through `Start` on the raw grant.
    #[test]
    fn a_retried_update_is_still_narrowed_to_its_new_manifest() {
        let (root, system, user, profile) = reconcile_fixture("update-retry", &["alpha"]);
        grant(&profile, "alpha", &["log", "flags.read"]);
        let shared = Shared::new();
        let plugin = manifest::discover(&user).remove(0);
        pretend_running(&shared, &plugin, caps(&["log", "flags.read"]));
        let _reaper = Reaper::start(&shared);
        rewrite_manifest(&user, "alpha", "2.0.0", &["log", "url.open"]);

        let t0 = std::time::Instant::now();
        let clock = Cell::new(t0);
        let spawned = RefCell::new(Vec::<BTreeSet<Capability>>::new());
        let hooks = Hooks {
            runtime_present: &|| true,
            spawn: &|plugin, effective, tracked| {
                spawned.borrow_mut().push(effective);
                if spawned.borrow().len() == 1 {
                    Spawn::Failed {
                        kind: cordial_plugins::reconcile::BlockKind::Transient,
                        detail: "could not start: Resource temporarily unavailable".into(),
                    }
                } else {
                    pretend_running(&shared, plugin, tracked);
                    Spawn::Started
                }
            },
            say: &|_| {},
            now: &|| clock.get(),
            health: &|_, _| {},
        };
        for second in 0..=4u64 {
            clock.set(t0 + std::time::Duration::from_secs(second));
            reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
        }
        assert_eq!(
            spawned.borrow().as_slice(),
            [caps(&["log"]), caps(&["log"])],
            "the retry must not widen to the raw grant"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_plugin_no_longer_wanted_takes_its_approval_notice_with_it() {
        let t = Update::new("update-disabled", &["log"], &["url.open"]);
        t.tick(2);
        std::fs::write(enablement::path_in(&t.profile), r#"{"alpha": false}"#).unwrap();
        t.tick(1);
        assert_eq!(t.health.borrow().last(), Some(&("alpha".to_string(), None)));
        assert!(t.shared.blocked.lock().unwrap().is_empty());
        assert!(t.shared.updating.lock().unwrap().is_empty());
    }

    #[test]
    fn the_waiting_message_does_not_send_anyone_to_restart() {
        let shared = Shared::new();
        let (root, _system, user, _profile) = reconcile_fixture("message", &["alpha"]);
        let plugin = manifest::discover(&user).remove(0);
        let want = cordial_plugins::reconcile::Desired {
            fingerprint: cordial_plugins::reconcile::fingerprint_of(&plugin),
            plugin,
            granted: BTreeSet::from([Capability::Log]),
        };
        let lines = RefCell::new(Vec::<String>::new());
        settle(
            &shared,
            &want,
            Spawn::Failed { kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing, detail: "x".into() },
            false,
            std::time::Instant::now(),
            &|l| lines.borrow_mut().push(l.to_string()),
        );
        assert!(lines.borrow().is_empty(), "settle leaves the announcement to announce_waiting");
        announce_waiting(&shared, &|l| lines.borrow_mut().push(l.to_string()));
        announce_waiting(&shared, &|l| lines.borrow_mut().push(l.to_string()));
        let lines = lines.borrow();
        assert_eq!(lines.len(), 1, "announced once: {lines:#?}");
        assert!(lines[0].contains("alpha") && lines[0].contains("no restart needed"), "{}", lines[0]);
        assert!(!lines[0].contains("then restart"), "{}", lines[0]);
        let _ = std::fs::remove_dir_all(root);
    }
}

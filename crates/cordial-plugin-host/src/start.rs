use super::*;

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
pub(super) fn settle(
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
pub(super) fn log_waiting(line: &str) {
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
pub(super) fn announce_waiting(shared: &Shared, say: &dyn Fn(&str)) {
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
pub(super) fn spawn_one(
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
pub(super) fn enabled_in_profile(profile_dir: &std::path::Path, id: &str) -> bool {
    enablement::is_enabled(profile_dir, id)
}

/// Where plugins are installed, exposed so the loader can report it.
pub fn root() -> PathBuf {
    manifest::plugin_root()
}

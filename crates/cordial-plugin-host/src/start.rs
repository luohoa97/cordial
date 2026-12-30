use super::*;

/// Start every approved plugin and return how many are running. Never fails the
/// launch: a plugin that will not start is reported and skipped.
pub fn start_all() -> usize {
    // Both roots, the system one first, so that a directory in a writable
    // location cannot take a first-party id. `flags::collect` reads them in the
    // same order (`flags::tests::a_user_plugin_cannot_shadow_a_first_party_id`).
    let [system_root, user_root] = env().plugin_dirs();
    let mut found = manifest::discover(&system_root);
    let builtin = found.len();
    for plugin in manifest::discover(&user_root) {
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
    // Developer-mode folders (`manifest::discover_unpacked`), deduplicated here
    // because two processes under one id would share a grant set, writer slot
    // and event namespace. The installed one wins.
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

    // Code is installed once per machine, but grants belong to the profile
    // (ADR-013), so they are read from this one only.
    let profile = env().profile();
    grants::migrate_legacy_into(&profile);
    let grants_path = grants::path_in(&profile);
    // Where a plugin that will not start says so, for Settings
    // (`cordial_plugins::health`).
    let health_path = cordial_plugins::health::path_in(&profile);
    let approved = grants::load(&grants_path);
    let store = Store::new(&profile);
    // The process-global one rather than a local, because the client's own
    // `publish_core` calls arrive from `bin/cordial-run/` after this function has long
    // returned and can reach nothing this scope owns.
    let shared = shared().clone();
    let mut started = 0usize;

    for plugin in found {
        let id = plugin.manifest.id.clone();

        // Checked before grants and before spawning. Absence in
        // `plugin-enabled.json` means enabled (`enablement::is_enabled`).
        if !enabled_in_profile(&profile, &id) {
            tracing::debug!(target: "plugins", "plugin {id}: disabled in Settings, not started");
            continue;
        }

        // No entry module means data only (a texture pack, a flag preset), which
        // is not a failed plugin (ADR-021).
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

        // Unpacked plugins reload as they are edited, by Deno's `--watch`
        // (`sandbox::command`). The reconciler never sees them, so `spawn_one`
        // has to be told.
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

/// Turn one attempt's outcome into what the reconciler reads next tick, log it,
/// and return whether it started. A failure goes into [`Shared::blocked`] and is
/// not retried until [`cordial_plugins::reconcile::Blocked::allows_retry`] says
/// so. Plugins waiting for Deno are reported by [`announce_waiting`] instead,
/// and unpacked ones are reported but never recorded.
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
            let mut blocked = shared.blocked.lock().unwrap_or_else(|e| e.into_inner());
            if blocked.get(&id).is_some_and(|e| *e.blocked.kind() != BlockKind::Transient) {
                blocked.remove(&id);
            }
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
                BlockKind::RuntimeMissing | BlockKind::Finished => {}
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

/// How long a plugin has to run for a crash to count as the first and not the next.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(60);

/// Record that a plugin ended without being asked to, `after` it started, so
/// that the next tick does not start it again. Called before `serve` takes it
/// out of [`Shared::running`]. Nothing for a plugin that is being stopped, or
/// that the reconciler does not run.
pub(super) fn note_ended(shared: &Shared, id: &str, finished: bool, after: std::time::Duration, health_path: &Path) {
    use cordial_plugins::reconcile::{BlockKind, Blocked};
    if shared.stopping.lock().unwrap_or_else(|e| e.into_inner()).contains(id) {
        return;
    }
    let Some(snapshot) =
        shared.running.lock().unwrap_or_else(|e| e.into_inner()).get(id).map(|running| running.snapshot.clone())
    else {
        return;
    };
    let kind = if finished { BlockKind::Finished } else { BlockKind::Transient };
    let mut map = shared.blocked.lock().unwrap_or_else(|e| e.into_inner());
    let earlier = map.get(id).filter(|_| after < SETTLED).map(|e| &e.blocked);
    let blocked = Blocked::record_running(kind, earlier, &snapshot, std::time::Instant::now());
    if finished {
        tracing::info!(target: "plugins", "plugin {id}: finished; not starting it again until its files or grant change");
    } else {
        let wait = blocked.wait().as_secs();
        tracing::warn!(target: "plugins", "plugin {id}: stopped unexpectedly; starting it again in {wait}s");
        let _ = cordial_plugins::health::record(
            health_path,
            id,
            "It stopped unexpectedly. Cordial starts it again by itself, waiting longer each time.",
        );
    }
    map.insert(id.to_string(), BlockedEntry { blocked, announced: false });
}

/// Where [`settle`] and [`announce_waiting`] report: both only ever say that a
/// plugin is not running.
pub(super) fn log_waiting(line: &str) {
    tracing::warn!(target: "plugins", "{line}");
}

/// Name every plugin waiting for Deno, when the set gains a member. It is the
/// only place the log says Deno is missing, and no restart is needed:
/// `reconcile_tick` looks for the interpreter while anything waits.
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

/// Bring one plugin up: spawn it, run the handshake, register it in every map in
/// [`Shared`] and start its serving thread. Fresh launch and hot swap both use
/// this; deciding whether to call it is the caller's job.
///
/// `effective_granted` is what the broker enforces. `tracked_granted` is what
/// `RunningPlugin::snapshot` remembers, and differs only on a hot-swap restart
/// (see [`RunningPlugin`]).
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
    // They differ only for an update that asks for less than was granted.
    let ceiling = (effective_granted != tracked_granted).then(|| plugin.requested.clone());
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
        Ok(proc) => {
            // Captured before `proc` moves into the serving thread below --
            // see `RunningPlugin::pid` for why the reconciler needs a bare
            // pid rather than a handle on `proc` itself.
            let pid = proc.pid();

            // The handshake, so the plugin's first read of its configuration
            // costs no round trip. Best effort. It goes through the `Pump` and
            // goes first: this is client start-up, and a direct write of a
            // large settings document blocked it for as long as the plugin did
            // not read its stdin.
            let pump = Pump::start(proc.writer());
            pump.offer(settings::init_push(Some(store), &plugin.manifest.preferences, &id, &effective_granted));

            // Registered before the process goes to its thread, so another
            // plugin's `events.publish` cannot race it, and after the settings are
            // on their way, since a publish does not go through the `Pump`.
            shared.writers.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), proc.writer());

            // The core bus's end, registered now so a `client.launch` published
            // as soon as `start_all` returns finds it. A `Pump`, so the
            // publishing client thread never touches the pipe.
            shared
                .listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), Listener { pump: Arc::new(pump), granted: effective_granted.clone() });

            // The reconciler's own record, fingerprinted afresh because
            // `start_all` has no `Desired` to hand over.
            if !unpacked {
                shared.running.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    id.clone(),
                    RunningPlugin {
                        pid,
                        snapshot: cordial_plugins::reconcile::Snapshot {
                            fingerprint: cordial_plugins::reconcile::fingerprint_of(plugin),
                            granted: tracked_granted,
                            version: plugin.manifest.version.clone(),
                        },
                        ceiling: ceiling.clone(),
                    },
                );
            }

            let mut broker = Broker::new();
            broker.grant(&id, effective_granted);
            let store = store.clone();
            let served = shared.clone();
            let plugin_dir = plugin.dir.clone();
            let declared = plugin.manifest.preferences.clone();
            let grants_path = grants_path.to_path_buf();
            let serving = std::thread::Builder::new()
                .name(format!("plugin:{id}"))
                .spawn(move || serve(proc, broker, store, served, plugin_dir, declared, grants_path, ceiling));
            if let Err(e) = serving {
                // The process ended with the closure that held it.
                shared.writers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                shared.running.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                let detail = format!("could not start: {e}");
                let _ = cordial_plugins::health::record(health_path, &id, &detail);
                return Spawn::Failed { kind: BlockKind::Transient, detail };
            }
            tracing::debug!(target: "plugins", "plugin {id}: started");
            // Clear the old warning, or people learn to ignore warnings.
            let _ = cordial_plugins::health::clear(health_path, &id);
            Spawn::Started
        }
        Err(e) => {
            // Name Deno, the common case (only Arch packages it). Missing means
            // no interpreter anywhere, not merely `NotFound`, which could be a
            // vanished `bwrap`.
            let missing = e.kind() == std::io::ErrorKind::NotFound && !cordial_plugins::sandbox::interpreter_present();
            let (kind, detail) = if missing {
                // The Flatpak sandbox has no route to a host package manager or
                // installer, so point at Settings' Download button
                // (`settings/plugins.rs`). No restart is needed.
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

/// Register every enabled plugin's `overlay/` with the asset resolver before the
/// engine asks for anything. A shipped overlay needs no capability, because
/// enabling the plugin is the consent; `assets.override` gates a running process
/// registering a directory of its choosing (ADR-007, ADR-021).
///
/// Same order as `flags::collect`, system then user, sorted, no shadowing of
/// first-party ids. Later registrations win.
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
            if !plugin.dir.join("overlay").is_dir() {
                continue;
            }
            match resolve_within(&plugin.dir, "overlay").and_then(|dir| env().register_overlay(&id, dir)) {
                Ok(()) => registered += 1,
                Err(e) => tracing::warn!(target: "plugin", "{id}: overlay/ not applied: {e}"),
            }
        }
    }
    registered
}

/// Whether Settings' toggle lets `id` run in `profile_dir`, apart so tests need
/// no discovery or spawning.
pub(super) fn enabled_in_profile(profile_dir: &std::path::Path, id: &str) -> bool {
    enablement::is_enabled(profile_dir, id)
}

/// Where plugins are installed, exposed so the loader can report it.
pub fn root() -> PathBuf {
    manifest::plugin_root()
}

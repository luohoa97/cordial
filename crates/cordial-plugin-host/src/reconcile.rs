use super::*;

/// Start the hot-swap reconciler (ADR-038): a thread that starts, stops or
/// restarts exactly the plugins that changed in this profile, so a running
/// client matches what a fresh launch would. Started even with no plugins, to
/// notice the first install. `CORDIAL_PLUGIN_RECONCILE=0` turns it off.
pub fn start_reconciler() {
    if std::env::var("CORDIAL_PLUGIN_RECONCILE").as_deref() == Ok("0") {
        tracing::info!(target: "plugins", "hot-swap reconciler disabled (CORDIAL_PLUGIN_RECONCILE=0)");
        return;
    }
    // A poll, not `inotify`: a plugin appearing or disappearing has no request to
    // piggyback a check on. The interval has its own variable so tests can run
    // the loop fast.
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

/// One pass: start, stop or restart the ids where what runs differs from what
/// the profile wants. Kills not yet seen to finish are retried first and their
/// ids left out of the `diff`, see [`Shared::stopping`].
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
pub(super) struct Hooks<'a> {
    pub(super) runtime_present: &'a dyn Fn() -> bool,
    pub(super) spawn: &'a SpawnHook<'a>,
    pub(super) say: &'a dyn Fn(&str),
    /// The clock, so a test can step through a backoff without waiting for it.
    pub(super) now: &'a dyn Fn() -> std::time::Instant,
    /// Set (`Some`) or clear (`None`) a plugin's line in the health file
    /// Settings reads. `spawn_one` does this for a spawn that fails; this is
    /// for the states that never reach a spawn.
    pub(super) health: &'a dyn Fn(&str, Option<&str>),
}

/// Leave `want` stopped because its update asks for nothing this profile has
/// granted, and say so in Settings. Recorded, not just skipped: otherwise the
/// next tick's `diff` says `Start`. The record
/// ([`BlockKind::NeedsApproval`](cordial_plugins::reconcile::BlockKind)) lifts
/// when the grant or files change.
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

pub(super) fn reconcile_tick_with(
    system_root: &Path,
    user_root: &Path,
    profile: &Path,
    hooks: &Hooks,
    shared: &Shared,
) {
    // Idempotent: a dead group answers ESRCH, which `kill_process_group`
    // swallows.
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
    // An unconfirmed kill is out of both sides of the diff: restarting it could
    // put two processes on one id. It rejoins once `serve`'s cleanup removes it.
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
                // `diff` says `Start` for every wanted plugin not running, one that
                // just failed included, so retry only when what the record
                // holds has changed.
                let (retry, files_changed) =
                    shared.blocked.lock().unwrap_or_else(|e| e.into_inner()).get(&id).map_or((true, false), |e| {
                        let retry = e.blocked.allows_retry(want, &mut runtime_present, (hooks.now)());
                        (retry, e.blocked.files_changed(want))
                    });
                if !retry {
                    continue;
                }
                // Updated after it had ended, so no tick saw the `Restart`. Without
                // this a plugin could exit just before its update and keep the raw
                // grant.
                if files_changed {
                    shared.updating.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone());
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
                    // Teardown not finished: spawning now would race its cleanup
                    // of the shared maps. The next tick sees the same `Restart`.
                    continue;
                }
                // ADR-038's safety rule: a plugin whose files changed gets only
                // what its new manifest requests, never the raw grant.
                // `want.granted` stays raw on purpose, see
                // `intersect_for_restart`.
                let effective =
                    cordial_plugins::reconcile::intersect_for_restart(&want.granted, &want.plugin.requested);
                if effective.is_empty() {
                    // A plugin holding nothing does not run. A bare `continue`
                    // would let the next tick start it on the raw grant.
                    wait_for_approval(want, shared, hooks);
                    continue;
                }
                let outcome = (hooks.spawn)(&want.plugin, effective, want.granted.clone());
                settle(shared, want, outcome, false, (hooks.now)(), hooks.say);
            }
            cordial_plugins::reconcile::Change::Regrant => {
                // `refresh_grant` picks the grant up on the plugin's next request,
                // which an idle one may never make.
                if let Some(want) = desired.get(&id) {
                    regrant(&id, &want.granted, shared);
                }
                (hooks.say)(&format!("  plugin {id}: capability grant changed; already in effect for its next call"));
            }
        }
    }
    announce_waiting(shared, hooks.say);
}

/// Record a running plugin's new grant, or every later tick would report it
/// again, and apply it to the events it is sent.
fn regrant(id: &str, granted: &BTreeSet<Capability>, shared: &Shared) {
    let effective = {
        let mut running = shared.running.lock().unwrap_or_else(|e| e.into_inner());
        let Some(plugin) = running.get_mut(id) else { return };
        plugin.snapshot.granted = granted.clone();
        match &plugin.ceiling {
            Some(ceiling) => cordial_plugins::reconcile::intersect_for_restart(granted, ceiling),
            None => granted.clone(),
        }
    };
    if let Some(listener) = shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
        listener.granted = effective;
    }
}

/// Kill `id`'s process group and wait briefly for its serving thread's teardown.
/// `false` means "not yet": `id` stays in [`Shared::stopping`] and
/// `reconcile_tick` retries. The wait only lets a restart spawn in the same tick.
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

use super::*;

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

pub(super) fn reconcile_tick_with(
    system_root: &Path,
    user_root: &Path,
    profile: &Path,
    hooks: &Hooks,
    shared: &Shared,
) {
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

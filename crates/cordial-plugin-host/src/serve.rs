use super::*;

pub(super) fn serve(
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
pub(super) fn refresh_grant(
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

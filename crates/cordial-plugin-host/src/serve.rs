use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn serve(
    mut proc: PluginProc,
    mut broker: Broker,
    store: Store,
    shared: Shared,
    plugin_dir: PathBuf,
    declared: Vec<preferences::Declaration>,
    grants_path: PathBuf,
    ceiling: Option<BTreeSet<Capability>>,
) {
    let id = proc.id.clone();
    // One Discord connection for the plugin's whole run, so a plugin setting
    // presence every tick does not hand-shake that often.
    let mut presence = DiscordPresence::new();
    // `None` so the first request always rereads the grant.
    let mut grants_seen: Option<std::time::SystemTime> = None;
    let denials_path = denials::path_in(store.profile_dir());
    // See `note_denial`.
    let mut denied_already: BTreeSet<Capability> = BTreeSet::new();
    while let Some(req) = proc.next_request() {
        let req = match req {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(target: "plugins", "plugin {id}: sent something unreadable ({e})");
                break;
            }
        };
        // Reread before deciding, so a grant written between two requests is in
        // force for the second.
        refresh_grant(&grants_path, &id, ceiling.as_ref(), &mut broker, &shared, &mut grants_seen);
        let auth = authorise(&mut broker, &id, &req);
        if let Err(Response::Denied { capability, .. }) = &auth {
            note_denial(&mut denied_already, &denials_path, &id, capability);
        }
        let response = match auth {
            Err(refusal) => refusal,
            Ok(()) => dispatch(&id, &req, &store, &mut presence, &shared, &plugin_dir, &declared),
        };
        if proc.reply(&response).is_err() {
            break;
        }
    }
    // The plugin is gone, so nothing may still reach it. An asset overlay it
    // registered just stops being consulted (ADR-010).
    shared.writers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    // And its core-event queue: dropping the `Pump` closes its channel and ends
    // its thread.
    shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    // And the reconciler's record. `stop_one` waits for this removal before a
    // restart spawns the replacement. Removed here so that a plugin exiting on
    // its own takes the same path as a killed one.
    shared.running.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    // And any outstanding-kill marker: the plugin is provably gone.
    shared.stopping.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    env().unregister_overlay(&id);
    proc.kill();
}

/// Record a refused capability in `path`, the first time only, so a plugin
/// retrying the call costs one disk write. `seen` is never cleared, even if the
/// capability is granted and revoked again.
pub(super) fn note_denial(seen: &mut BTreeSet<Capability>, path: &Path, id: &str, capability: &str) {
    let Some(cap) = Capability::parse(capability) else { return };
    if seen.insert(cap) {
        if let Err(e) = denials::record(path, id, cap) {
            tracing::warn!(target: "plugins", "plugin {id}: could not record the {capability} denial: {e}");
        }
    }
}

/// Re-read `id`'s grant if the file's `mtime` changed (a failed metadata read is
/// `None`, so the file appearing or going also reloads), so a capability turned
/// on in Settings reaches a running plugin.
///
/// **Both snapshots must be updated.** `broker` gates the plugin's calls and
/// `Listener::granted` what `publish_core` sends it.
///
/// `ceiling` is what an updated plugin's manifest asks for. The file still holds what the old
/// version was granted, so without it the first call undid ADR-038's narrowing.
pub(super) fn refresh_grant(
    grants_path: &Path,
    id: &str,
    ceiling: Option<&BTreeSet<Capability>>,
    broker: &mut Broker,
    shared: &Shared,
    last_seen: &mut Option<std::time::SystemTime>,
) {
    let modified = std::fs::metadata(grants_path).and_then(|m| m.modified()).ok();
    if modified == *last_seen {
        return;
    }
    *last_seen = modified;
    let mut granted = grants::load(grants_path).get(id).cloned().unwrap_or_default();
    if let Some(ceiling) = ceiling {
        granted = cordial_plugins::reconcile::intersect_for_restart(&granted, ceiling);
    }
    broker.grant(id, granted.clone());
    if let Some(listener) = shared.listeners.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
        listener.granted = granted;
    }
}

use super::*;

/// Tell every plugin entitled to hear it that Cordial observed `name`, a
/// `&'static str` from `cordial_plugins::core_events`.
///
/// Called from the client's own threads, so it **never blocks**: each plugin has
/// a `Pump` with a bounded queue, and a full queue drops and counts the event
/// ([ADR-026](../../../docs/adr/ADR-026-the-core-event-bus.md)). The capability
/// for an event comes from the closed table `core_events::capability_for`, so an
/// event with no entry reaches nobody.
///
/// Returns how many heard it and how many were too slow.
pub fn publish_core(name: &'static str, payload: serde_json::Value) -> Delivered {
    // The launcher hears the same facts over `cordial.runtime/1` (ADR-055).
    // Mirrored here so the two cannot drift, through a queue with a thread of its
    // own, so it never waits.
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
        // Holding the map's lock across `offer` is safe only because every holder
        // does bounded work under it: `offer` is a `try_send`, and
        // `flush_core_events` drops the lock before waiting.
        if listener.pump.offer(push.clone()) {
            delivered.sent += 1;
        } else {
            delivered.dropped += 1;
        }
    }
    delivered
}

/// Wait for queued core events to reach every plugin, and return those whose
/// queue had not drained. **Call before Cordial exits**, or `client.shutdown` is
/// never heard.
///
/// `limit` is the whole budget, not per plugin, because [`Pump::flush`] takes a
/// fresh deadline per call.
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
        // A plugin reached with no budget left is still asked: an empty queue
        // flushes immediately, so only a stuck one is named.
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
    /// The plugin had stopped reading (a write to its stdin failed) rather than
    /// falling behind, so the report does not blame a full queue for a crash.
    pub plugin_gone: bool,
}

/// How many core events each plugin never received, and why, so that drops are
/// not silent. A plugin that already exited is not listed, because its queue
/// and count went with it.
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

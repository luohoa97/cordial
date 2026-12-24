use super::*;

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

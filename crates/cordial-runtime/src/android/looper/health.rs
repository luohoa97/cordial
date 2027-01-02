//! The health line in the log every 30 seconds, and the check that tells the
//! engine's idle throttle from a stall.

use std::sync::atomic::Ordering;

/// A present count every 30 s, always: freezes happen when nobody is
/// measuring, and `freeze_watch` only catches presents stopping dead.
/// About 1800 is 60/s with input, about 30 is the engine's healthy idle
/// throttle, 0 is stopped.
pub(super) struct Heartbeat {
    at: std::time::Instant,
    presents: u64,
}

impl Heartbeat {
    pub(super) fn new() -> Heartbeat {
        Heartbeat { at: std::time::Instant::now(), presents: 0 }
    }

    pub(super) fn tick(&mut self) {
        if self.at.elapsed() < std::time::Duration::from_secs(30) {
            return;
        }
        crate::android::hitch::watch();
        // OpenGL ES swaps instead, and an XR engine does neither.
        let now = crate::android::glcount::QUEUE_PRESENT.load(Ordering::Relaxed)
            + crate::android::glcount::SWAP_BUFFERS.load(Ordering::Relaxed)
            + xr_frames();
        let secs = self.at.elapsed().as_secs_f64();
        let drawn = now.saturating_sub(self.presents);
        let prefs = crate::profile::engine_data().join("files/appData/GlobalBasicSettings_13.xml");
        let asked = crate::frame_cap::health(&prefs, cordial_native::game_activity::in_experience());
        tracing::info!(
            target: "health",
            "{}",
            health_line(
                drawn,
                secs,
                now,
                crate::android::frame_pacing::summary().as_deref(),
                Some(&asked),
                crate::android::frame_pacing::take_hitches().as_deref(),
                memory_summary().as_deref(),
            )
        );
        self.at = std::time::Instant::now();
        self.presents = now;
    }
}

/// Frames given to an OpenXR runtime, which are not presents.
pub(super) fn xr_frames() -> u64 {
    #[cfg(all(feature = "vr", target_arch = "x86_64"))]
    return crate::guest::xr::END_FRAMES.load(Ordering::Relaxed);
    #[cfg(not(all(feature = "vr", target_arch = "x86_64")))]
    0
}

/// The periodic health line. It carries the frame-interval distribution because a
/// mean cannot show stutter: 34/s reads the same for even pacing and for uneven
/// pairs. The suffix is left out, not zeroed, until there are enough frames. The
/// distribution covers the last 1024 frames; `hitches` and their causes
/// ([`crate::android::hitch`]) cover all since the previous line.
pub(super) fn health_line(
    drawn: u64,
    secs: f64,
    total: u64,
    pacing: Option<&str>,
    asked: Option<&str>,
    hitches: Option<&str>,
    memory: Option<&str>,
) -> String {
    format!(
        "[cordial] health: {drawn} presents in {secs:.0}s ({:.1}/s), {total} total{}{}{}{}{}",
        drawn as f64 / secs,
        if drawn == 0 { " -- nothing was drawn" } else { "" },
        pacing.map(|p| format!("; {p}")).unwrap_or_default(),
        // Ahead of the hitches, whose causes can make the line long enough to be cut.
        asked.map(|a| format!("; {a}")).unwrap_or_default(),
        hitches.map(|h| format!("; {h}")).unwrap_or_default(),
        memory.map(|m| format!("; {m}")).unwrap_or_default(),
    )
}

/// This process's resident memory and what the machine has left. The kernel's
/// out-of-memory killer sends SIGKILL, which no crash handler sees, so the last
/// of these is the only hint a log can carry.
pub(super) fn memory_summary() -> Option<String> {
    let mib = |path: &str, key| proc_mib(&std::fs::read_to_string(path).ok()?, key);
    let rss = mib("/proc/self/status", "VmRSS:")?;
    let avail = mib("/proc/meminfo", "MemAvailable:")?;
    Some(format!("mem rss={rss}MiB avail={avail}MiB"))
}

/// One `Key:  123 kB` field, the shape `/proc/self/status` and `/proc/meminfo`
/// share. Both are already in kB, so the page size does not come into it.
pub(super) fn proc_mib(text: &str, key: &str) -> Option<u64> {
    let value = text.lines().find_map(|l| l.strip_prefix(key))?;
    Some(value.trim().strip_suffix(" kB")?.parse::<u64>().ok()? / 1024)
}

/// Says when the engine's idle throttle engages and releases (#240). Scored on
/// the present rate, not a timer since the last mouse move: the collapse takes
/// about 13 s in an idle launch but about 1 s after steady moves stop
/// ([`crate::android::input::idle_keepalive`]). That the throttle caused the drop is
/// `INFERRED`, so the line carries the rate and the gap.
#[derive(Default)]
pub(super) struct ThrottleWatch {
    engaged: bool,
    /// Consecutive samples at the throttled rate, and their summed rate.
    slow: u32,
    slow_rate: f64,
    /// The gap since the last mouse move when the first of them was taken.
    gap: Option<std::time::Duration>,
}

impl ThrottleWatch {
    /// The throttle holds 1.0/s, which a one-second sample reads as 0, 1 or 2.
    const THROTTLED_RATE: f64 = 3.0;
    /// One slow second is a loading hitch; three in a row is a state.
    const SAMPLES: u32 = 3;

    /// Feed one sample; a line comes back only when the state changed.
    pub(super) fn observe(
        &mut self,
        rate: f64,
        since_move: Option<std::time::Duration>,
        focused: Option<bool>,
        visible: Option<bool>,
    ) -> Option<String> {
        let window = format!("focused={focused:?} visible={visible:?}");
        if rate > Self::THROTTLED_RATE {
            self.slow = 0;
            self.slow_rate = 0.0;
            return std::mem::take(&mut self.engaged)
                .then(|| format!("throttle: released, {rate:.1} presents/s ({window})"));
        }
        if self.engaged {
            return None;
        }
        // Slow while moves are arriving is a slow client, not an idle one.
        if since_move.is_some_and(|d| d < std::time::Duration::from_secs(1)) {
            self.slow = 0;
            self.slow_rate = 0.0;
            return None;
        }
        // No presents at all is a stall, which the pump reports separately, or
        // one sample falling between two throttled presents.
        if rate == 0.0 {
            return None;
        }
        if self.slow == 0 {
            self.gap = since_move;
        }
        self.slow += 1;
        self.slow_rate += rate;
        if self.slow < Self::SAMPLES {
            return None;
        }
        self.engaged = true;
        let gap = match self.gap {
            Some(d) => format!("after {:.1}s without a mouse move", d.as_secs_f64()),
            None => "with no mouse move sent yet".to_string(),
        };
        Some(format!("throttle: engaged {gap}, {:.1} presents/s ({window})", self.slow_rate / f64::from(self.slow)))
    }
}

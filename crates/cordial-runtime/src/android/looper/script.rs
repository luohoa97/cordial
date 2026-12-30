//! Driving and measuring a run by hand, off unless `CORDIAL_INSTR` is set:
//! `CORDIAL_SCRIPT`'s timeline, and a line a second on what the client is doing.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::health::ThrottleWatch;
use super::{census, POLLS};
use crate::android::{self, input::ThrottleWhen};

pub(super) struct Script {
    /// `CORDIAL_INSTR` is set. Nothing below matters without it.
    pub(super) on: bool,
    start: Instant,
    /// `CORDIAL_SCRIPT=60:fullscreen,90:windowed,120:motion-off`: a timeline, run
    /// only under `CORDIAL_INSTR`, of things a human would otherwise do by hand,
    /// with the next one last. Nothing in it injects input at the compositor.
    steps: Vec<(f64, String)>,
    /// Turns of the pump, and the last report's time and counts.
    pub(super) iters: u64,
    tick: Instant,
    p0: u64,
    q0: u64,
    i0: u64,
    throttle: ThrottleWatch,
    /// Latched by the `redraw` action and sent by the pump, where the AGDK handle
    /// is.
    pub(super) redraw_requested: bool,
    pub(super) focus_override: Option<bool>,
    /// The same override for visibility.
    pub(super) visible_override: Option<bool>,
    motion: bool,
    /// `touch-*` and `look-*` drive the two halves of `motion-on` separately, to
    /// find which one the idle throttle watches.
    motion_touch: bool,
    motion_look: bool,
    motion_ping: bool,
    /// Down-time of the key held by `key-on`/`keyrepeat-on`, so `-off` reports it.
    key_down_ms: Option<i64>,
    /// `keyrepeat-on` resends that key every tick.
    keyrepeat: bool,
}

impl Script {
    pub(super) fn from_env() -> Script {
        let mut steps: Vec<(f64, String)> = std::env::var("CORDIAL_SCRIPT")
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| s.split_once(':'))
            .filter_map(|(t, a)| Some((t.trim().parse().ok()?, a.trim().to_string())))
            .collect();
        steps.reverse();
        let start = Instant::now();
        Script {
            on: std::env::var_os("CORDIAL_INSTR").is_some(),
            start,
            steps,
            iters: 0,
            tick: start,
            p0: 0,
            q0: 0,
            i0: 0,
            throttle: ThrottleWatch::default(),
            redraw_requested: false,
            focus_override: None,
            visible_override: None,
            motion: false,
            motion_touch: false,
            motion_look: false,
            motion_ping: false,
            key_down_ms: None,
            keyrepeat: false,
        }
    }

    /// Seconds into the run, for the log.
    pub(super) fn seconds(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// Do every action that has come due, then keep up what the last ones hold.
    pub(super) fn run(&mut self, handle: Option<i64>) {
        let t = self.seconds();
        while self.steps.last().is_some_and(|(at, _)| t >= *at) {
            let (_, action) = self.steps.pop().expect("just peeked");
            tracing::info!(target: "instr", "t={t:5.1}s script: {action}");
            self.act(&action, t, handle);
        }
        self.keep_moving(t, handle);
    }

    fn act(&mut self, action: &str, t: f64, handle: Option<i64>) {
        match action {
            "fullscreen" => android::backend_set_fullscreen(true),
            "windowed" => android::backend_set_fullscreen(false),
            // Asks GTK about Cordial's own window: clicking the real
            // control would mean injecting into the developer's session.
            "minimise" => android::wayland::instr_set_minimised(true),
            "unminimise" => android::wayland::instr_set_minimised(false),
            "visible-off" => self.visible_override = Some(false),
            "visible-on" => self.visible_override = Some(true),
            "visible-real" => self.visible_override = None,
            // One `onSurfaceRedrawNeededNative`, which nothing else
            // sends at cold start (mocktail's bring-up does,
            // `src/legacy/legacy_runtime.cc`, Apache-2.0, read there and
            // not copied). Aimed at the freeze where presents stop at 1.
            // A script action because the timing matters: too early and
            // there is no renderer, too late and it has wedged.
            "redraw" => self.redraw_requested = true,
            "focus-off" => self.focus_override = Some(false),
            "focus-on" => self.focus_override = Some(true),
            "focus-real" => self.focus_override = None,
            "motion-on" => self.motion = true,
            "motion-off" => self.motion = false,
            "touch-on" => self.motion_touch = true,
            "touch-off" => self.motion_touch = false,
            "look-on" => self.motion_look = true,
            "look-off" => self.motion_look = false,
            // `pass_mouse_move` every tick at a fixed position, so deltas
            // are zero: does the idle throttle need the camera to move,
            // or only the call to keep landing?
            "ping-on" => self.motion_ping = true,
            "ping-off" => self.motion_ping = false,
            // One down (or up) event, as Wayland delivers a held key
            // today: does the throttle need a stream of input, or is a
            // held key enough? evdev 17 / AKEYCODE 51 is W.
            "key-on" => {
                if let Some(handle) = handle {
                    let ms = (t * 1000.0) as i64;
                    android::input::deliver_key(handle, true, 51, 17, 0, 0, 'w' as i32, ms, ms);
                    android::input::pass_key_event(true, 17, 0);
                    self.key_down_ms = Some(ms);
                }
            }
            "key-off" => {
                if let Some(handle) = handle {
                    let ms = (t * 1000.0) as i64;
                    let down_ms = self.key_down_ms.take().unwrap_or(ms);
                    android::input::deliver_key(handle, false, 51, 17, 0, 0, 'w' as i32, ms, down_ms);
                    android::input::pass_key_event(false, 17, 0);
                }
            }
            // A probe, not real key repeat: a down event every tick, to
            // see whether any live key signal holds the throttle off or
            // only pointer events do.
            "keyrepeat-on" => {
                self.key_down_ms = Some((t * 1000.0) as i64);
                self.keyrepeat = true;
            }
            "keyrepeat-off" => {
                self.keyrepeat = false;
                if let (Some(handle), Some(down_ms)) = (handle, self.key_down_ms.take()) {
                    let ms = (t * 1000.0) as i64;
                    android::input::deliver_key(handle, false, 51, 17, 0, 0, 'w' as i32, ms, down_ms);
                    android::input::pass_key_event(false, 17, 0);
                }
            }
            // The close button without a button.
            // `CORDIAL_NO_CLOSE_EXIT=1` should make it a no-op.
            "close" => android::backend_close_window(),
            // Hold only this thread, which is the freeze `freeze_watch`
            // describes. SIGSTOP would stop the watcher too.
            _ if action.starts_with("block:") => {
                let secs = action["block:".len()..].parse().unwrap_or(0);
                std::thread::sleep(Duration::from_secs(secs));
            }
            // A click and a keystroke through Cordial's own input path
            // (see `input::script_click`). Coordinates are `640x382`: a
            // comma separates timeline entries, so `click:640,382`
            // silently clicks at (640, 0).
            _ if action.starts_with("click:") => {
                if let Some(handle) = handle {
                    let mut it = action["click:".len()..].split(&[',', 'x'][..]);
                    let x: f32 = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
                    let y: f32 = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
                    android::input::script_click(handle, x, y, (t * 1000.0) as i64);
                }
            }
            _ if action.starts_with("type:") => {
                if let Some(handle) = handle {
                    let text = &action["type:".len()..];
                    let n = android::input::script_type(handle, text, (t * 1000.0) as i64);
                    tracing::info!(target: "instr", "typed {n}/{} characters into a focused box", text.chars().count());
                }
            }
            // `paste` and `copy:text`, the two halves of the clipboard
            // bridge. See `clipboard`, and what `publish_probe`
            // does not establish.
            "paste" => {
                if let Some(handle) = handle {
                    match android::clipboard::paste_into_engine(handle) {
                        Ok(0) => tracing::info!(target: "instr", "paste: no box has focus"),
                        Ok(n) => tracing::info!(target: "instr", "pasted {n} characters into a focused box"),
                        Err(e) => tracing::info!(target: "instr", "paste failed: {e}"),
                    }
                }
            }
            _ if action.starts_with("copy:") => {
                match android::clipboard::publish_probe(&action["copy:".len()..]) {
                    Ok(()) => tracing::info!(target: "instr", "published a setClipboardText on the bus"),
                    Err(e) => tracing::info!(target: "instr", "publishing setClipboardText failed: {e}"),
                }
            }
            other => tracing::info!(target: "instr", "unknown script action {other}"),
        }
    }

    /// The motion and the held key that `motion-on`, `touch-on`, `look-on`,
    /// `ping-on` and `keyrepeat-on` ask for, once a turn.
    fn keep_moving(&self, t: f64, handle: Option<i64>) {
        if self.motion {
            // Wiggle the pointer through Cordial's own input path, never the
            // compositor (`docs/analysis/working-notes.md`).
            if let Some(handle) = handle {
                let (x, y) = (640.0 + 100.0 * (t as f32).sin(), 360.0 + 100.0 * (t as f32).cos());
                let ms = (t * 1000.0) as i64;
                android::input::deliver_mouse(handle, android::input::ACTION_HOVER_MOVE, x, y, 0, 0, ms, 0);
                android::input::pass_mouse_move(x, y);
            }
        }
        if self.motion_touch && let Some(handle) = handle {
            let (x, y) = (640.0 + 100.0 * (t as f32).sin(), 360.0 + 100.0 * (t as f32).cos());
            let ms = (t * 1000.0) as i64;
            android::input::deliver_mouse(handle, android::input::ACTION_HOVER_MOVE, x, y, 0, 0, ms, 0);
        }
        if self.motion_look && handle.is_some() {
            let (x, y) = (640.0 + 100.0 * (t as f32).sin(), 360.0 + 100.0 * (t as f32).cos());
            android::input::pass_mouse_move(x, y);
        }
        if self.motion_ping {
            // `pass_mouse_move`, not `_delta`, so Cordial's last position
            // stays what the engine was told.
            if handle.is_some() {
                android::input::pass_mouse_move(640.0, 360.0);
            }
        }
        if self.keyrepeat {
            // `repeat_count` rising at 33 ms steps: the shape of a repeat,
            // not a claim about the real cadence.
            if let (Some(handle), Some(down_ms)) = (handle, self.key_down_ms) {
                let ms = (t * 1000.0) as i64;
                let repeat = ((ms - down_ms) / 33).max(0) as i32;
                android::input::deliver_key(handle, true, 51, 17, 0, repeat, 'w' as i32, ms, down_ms);
                android::input::pass_key_event(true, 17, 0);
            }
        }
    }

    /// The rates since the last report, at most once a second.
    pub(super) fn report(&mut self, policy: ThrottleWhen) {
        if self.tick.elapsed() < Duration::from_secs(1) {
            return;
        }
        let dt = self.tick.elapsed().as_secs_f64();
        self.tick = Instant::now();
        let p = android::glcount::QUEUE_PRESENT.load(Ordering::Relaxed);
        let q = POLLS.load(Ordering::Relaxed);
        tracing::info!(
            target: "instr",
            "t={:5.1}s presents/s={:6.1} looperpolls/s={:9.0} pumps/s={:6.0} {}",
            self.seconds(),
            (p - self.p0) as f64 / dt,
            (q - self.q0) as f64 / dt,
            (self.iters - self.i0) as f64 / dt,
            android::backend_instr_geometry(),
        );
        tracing::info!(
            target: "instr",
            "t={:5.1}s focus={:?} visible={:?} toplevel={} policy={:?}",
            self.seconds(),
            android::backend_focused(),
            android::backend_visible(),
            android::wayland::instr_toplevel_state(),
            policy,
        );
        if let Some(line) = self.throttle.observe(
            (p - self.p0) as f64 / dt,
            android::input::since_last_mouse_move(),
            android::backend_focused(),
            android::backend_visible(),
        ) {
            tracing::info!(target: "instr", "t={:5.1}s {line}", self.seconds());
        }
        // Per-thread breakdown of the poll rate above; see `census`.
        for line in census::report(dt).lines() {
            tracing::info!(target: "instr", "{line}");
        }
        self.p0 = p;
        self.q0 = q;
        self.i0 = self.iters;
    }
}

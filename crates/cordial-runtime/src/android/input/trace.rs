//! Trace targets, the switches that turn an input path off, and the pump stall note.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

use super::keyboard::KEYS_HELD;

/// `CORDIAL_LOG=input::touch=trace`: every contact, both calls and their answers.
/// Its own target so a mouse on the same machine does not bury which path carried
/// a touch.
pub fn trace_touch() -> bool {
    tracing::enabled!(target: "input::touch", tracing::Level::TRACE)
}

/// `CORDIAL_LOG=input::gamepad=trace`. Its own target rather than riding on
/// `input::mouse`, because a pad at rest still emits a steady trickle of
/// axis noise and mixing that into the mouse trace would bury it.
pub fn trace_gamepad() -> bool {
    tracing::enabled!(target: "input::gamepad", tracing::Level::TRACE)
}

/// Longest gap between two input pumps that is not worth a line.
const PUMP_STALL_MS: u64 = 1000;

/// Whether a gap between two input pumps is one to report: long enough to
/// matter, and not during start-up, when the loop is legitimately busy loading
/// the engine for tens of seconds. A gap that began in a game always counts: a
/// join can be a few seconds after the first pump. Pure so the cases are tested.
pub(super) fn pump_gap_is_a_stall(gap_ms: u64, since_first_pump_ms: u64, began_in_game: bool) -> bool {
    gap_ms >= PUMP_STALL_MS && (began_in_game || since_first_pump_ms >= 60_000)
}

/// Called once per input pump by both backends; logs when the pump has not run
/// for a second or more. Input held up in the compositor's queue looks to the
/// player like input dropped (#108), and this line tells the two apart.
pub fn note_pump_tick() {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(u64::MAX);
    static LAST_IN_GAME: AtomicBool = AtomicBool::new(false);
    let start = *START.get_or_init(std::time::Instant::now);
    let now = start.elapsed().as_millis() as u64;
    let last = LAST_MS.swap(now, Ordering::Relaxed);
    let began_in_game = LAST_IN_GAME.swap(cordial_native::game_activity::in_experience(), Ordering::Relaxed);
    if last != u64::MAX && pump_gap_is_a_stall(now.saturating_sub(last), now, began_in_game) {
        tracing::warn!(
            target: "input",
            "input pump: the loop that delivers input did not run for {} ms; keys and \
             mouse that arrived meanwhile were queued and are being delivered now, none were dropped{}",
            now - last,
            pump_phase_note(now - last)
        );
    }
}

/// How long the last input pump spent inside GTK's main loop, and in all.
/// Zero until a pump has finished one.
static LAST_PUMP_GTK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PUMP_TOTAL_MS: AtomicU64 = AtomicU64::new(0);

/// Recorded at the end of each pump so a stall line can say whether the time went
/// inside GTK's main loop (which runs every timer and D-Bus callback) or outside
/// it.
pub fn note_pump_phases(gtk_ms: u64, total_ms: u64) {
    LAST_PUMP_GTK_MS.store(gtk_ms, Ordering::Relaxed);
    LAST_PUMP_TOTAL_MS.store(total_ms, Ordering::Relaxed);
}

/// The sentence appended to a stall line: where the previous pump's time went.
/// The previous pump is the one a gap is measured from, so a stall inside GTK's
/// loop shows up here and one outside the pump shows up as a small total.
fn pump_phase_note(gap_ms: u64) -> String {
    pump_phase_sentence(gap_ms, LAST_PUMP_GTK_MS.load(Ordering::Relaxed), LAST_PUMP_TOTAL_MS.load(Ordering::Relaxed))
}

pub(super) fn pump_phase_sentence(gap_ms: u64, gtk_ms: u64, total_ms: u64) -> String {
    format!(
        "; the pump before it ran for {total_ms} ms ({gtk_ms} ms of that in GTK's main loop), \
         so {} ms of the gap were outside the pump",
        gap_ms.saturating_sub(total_ms)
    )
}

/// `CORDIAL_LOG=input::mouse=trace`: every pointer call Cordial makes into the
/// engine, to tell hover being ignored from hover never being sent.
///
/// `nativePassMouseMove(FFFF)` as `(x, y, dx, dy)` is `INFERRED`; if hover events
/// arrive and do nothing, doubt that first.
pub fn trace_mouse() -> bool {
    tracing::enabled!(target: "input::mouse", tracing::Level::TRACE)
}

/// `CORDIAL_LOG=input::wheel=trace`: what Cordial sent for the wheel.
pub fn trace_wheel() -> bool {
    tracing::enabled!(target: "input::wheel", tracing::Level::TRACE)
}

/// `CORDIAL_NO_AGDK_TOUCH=1`: deliver pointer input only through
/// `NativeInputInterface`, not also AGDK's `onTouchEventNative`. The engine
/// consumes both, so a click arrives twice. Kept as a control; it is not why
/// text focus bounced.
pub(super) fn no_agdk_touch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_AGDK_TOUCH").is_some())
}

/// `CORDIAL_NO_PASS_INPUT=1` -- touch goes only through AGDK's
/// `onTouchEventNative`, not also through `nativePassInput`. With
/// `CORDIAL_NO_AGDK_TOUCH=1` for the other arm, three runs under
/// `CORDIAL_LOG=input::touch=trace` say which native a touchscreen crash is in (#36).
pub(super) fn no_pass_input() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_PASS_INPUT").is_some())
}

/// Which of the two key paths carries a keystroke. **AGDK's `onKeyDownNative` is
/// off by default**, and `CORDIAL_AGDK_KEY=1` puts it back.
///
/// The engine reads `NativeGLInterface.nativePassKeyEvent`, not AGDK's key queue,
/// and sending both loses keys in a client started without keyboard focus
/// (`docs/analysis/log-platform.md`). AGDK delivery is kept because a future
/// engine build may start reading it.
pub(super) fn no_agdk_key() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_AGDK_KEY").is_none())
}

pub(super) fn no_pass_key() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_PASS_KEY").is_some())
}

/// `CORDIAL_LOG=input::text=trace`: text entry, chiefly what the host saw.
pub fn trace_text() -> bool {
    tracing::enabled!(target: "input::text", tracing::Level::TRACE)
}

/// `CORDIAL_LOG=input::keys=trace`: one line for every key handed to the engine
/// and every key withheld, with the native's result, without the editor state
/// that `input::text` prints (GitHub #29).
///
/// **It records every key, including ones typed into a password box.** See the
/// troubleshooting page before attaching a log to an issue.
pub fn trace_keys() -> bool {
    tracing::enabled!(target: "input::keys", tracing::Level::TRACE)
}

/// One `input::keys` line, pure so the format is tested.
///
/// `path` is `native` for `nativePassKeyEvent`, `agdk` for `onKeyDownNative`,
/// `gate` for a key the Wayland keyboard-focus gate dropped before either.
/// `evdev` is absent on the AGDK path, whose callers pass different scan codes
/// (X11 passes evdev plus eight). `t` is milliseconds since the first key line.
// One argument per field of the log line.
#[allow(clippy::too_many_arguments)]
fn key_trace_line(
    path: &str,
    down: bool,
    evdev: Option<i32>,
    android: Option<i32>,
    mods: i32,
    result: &str,
    held: &[i32],
    t_ms: u128,
) -> String {
    let n = |v: Option<i32>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
    let held: Vec<String> = held.iter().map(|c| c.to_string()).collect();
    format!(
        "key path={path} down={} evdev={} android={} mods={mods:#x} \
         result={result} held=[{}] t={t_ms}",
        down as u8,
        n(evdev),
        n(android),
        held.join(","),
    )
}

/// Print one key line if `input::keys` is traced. Callers check
/// [`trace_keys`] first so that building `result` costs nothing when it is off.
pub(super) fn emit_key_trace(
    path: &str,
    down: bool,
    evdev: Option<i32>,
    android: Option<i32>,
    mods: i32,
    result: &str,
) {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    let t = T0.get_or_init(std::time::Instant::now).elapsed().as_millis();
    let held = KEYS_HELD.lock().unwrap_or_else(|e| e.into_inner()).clone();
    tracing::trace!(target: "input::keys", "{}", key_trace_line(path, down, evdev, android, mods, result, &held, t));
}

/// A key the Wayland focus gate dropped, for `input::keys`. Public
/// because the gate lives in `wayland.rs`, where nothing else is told.
pub fn trace_gated_key(down: bool, evdev: i32) {
    if trace_keys() {
        emit_key_trace("gate", down, Some(evdev), None, 0, "gated");
    }
}

/// `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS=1`: print what was typed, not only how
/// much. Off because the text is often a password, typed or pasted, and byte
/// counts and caret positions answer what the trace is for. Turn it on only for
/// something like a mangled multi-byte character.
fn trace_text_contents() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_TRACE_TEXT_SHOW_PASSWORDS").is_some())
}

/// How to describe a piece of text in a trace line: its size, or — only when
/// [`trace_text_contents`] is on — the text itself.
pub fn redacted(text: &str) -> String {
    if trace_text_contents() {
        format!("{text:?}")
    } else {
        format!("<{} bytes, {} chars>", text.len(), text.chars().count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_line_does_not_carry_the_text_by_default() {
        // The switch is read from the environment once per process, so this
        // asserts the default shape rather than flipping it: a password must
        // not be reconstructible from what this returns.
        let line = redacted("hunter2");
        assert!(!line.contains("hunter2"), "trace line leaked the text: {line}");
        assert!(line.contains('7'), "trace line should still carry the size: {line}");
    }

    #[test]
    fn a_key_trace_line_names_every_field() {
        assert_eq!(
            key_trace_line("native", true, Some(17), None, 0, "ok", &[17, 42], 1250),
            "key path=native down=1 evdev=17 android=- mods=0x0 \
             result=ok held=[17,42] t=1250"
        );
        assert_eq!(
            key_trace_line("agdk", false, None, Some(51), 0x1, "err:no handle", &[], 0),
            "key path=agdk down=0 evdev=- android=51 mods=0x1 \
             result=err:no handle held=[] t=0"
        );
    }
}

//! Trace targets, the switches that turn an input path off, and the pump stall note.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use super::keyboard::KEYS_HELD;

/// `CORDIAL_LOG=input::touch=trace` -- every contact, both calls, and what
/// each answered.
///
/// Its own target rather than riding on `input::mouse`, because the
/// question a touch trace answers is which of the two paths carried the
/// gesture, and on a machine with both a touchscreen and a mouse a shared
/// target would bury exactly that.
pub fn trace_touch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing::enabled!(target: "input::touch", tracing::Level::TRACE))
}

/// `CORDIAL_LOG=input::gamepad=trace`. Its own target rather than riding on
/// `input::mouse`, because a pad at rest still emits a steady trickle of
/// axis noise and mixing that into the mouse trace would bury it.
pub fn trace_gamepad() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing::enabled!(target: "input::gamepad", tracing::Level::TRACE))
}

/// Longest gap between two input pumps that is not worth a line.
const PUMP_STALL_MS: u64 = 1000;

/// Whether a gap between two input pumps is one to report: long enough to
/// matter, and not during start-up, when the loop is legitimately busy loading
/// the engine for tens of seconds. Pure so the cases are tested.
pub(super) fn pump_gap_is_a_stall(gap_ms: u64, since_first_pump_ms: u64) -> bool {
    gap_ms >= PUMP_STALL_MS && since_first_pump_ms >= 60_000
}

/// Called once per input pump by both display backends. Says so, once per
/// occurrence, when the loop that delivers input did not run for a second or
/// more.
///
/// "My character keeps walking and nothing I press does anything" (#108) has
/// two very different causes: input that is dropped, and a loop that is not
/// running so that input waits in the compositor's queue and is delivered, late
/// and all at once, afterwards. Nothing in the log could tell them apart, and
/// the symptom is identical from the player's chair. This line is the second
/// cause's footprint; its absence next to a reported freeze points at the
/// first.
pub fn note_pump_tick() {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(u64::MAX);
    let start = *START.get_or_init(std::time::Instant::now);
    let now = start.elapsed().as_millis() as u64;
    let last = LAST_MS.swap(now, Ordering::Relaxed);
    if last != u64::MAX && pump_gap_is_a_stall(now.saturating_sub(last), now) {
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

/// Recorded by the display backend at the end of each pump, so that a stall can
/// say which half it was in.
///
/// The stall line named a 3,057 ms gap (#108) and nothing about where it went:
/// the pump runs GTK's main loop, which also runs every timer and D-Bus
/// callback the process has registered, and a slow one of those is
/// indistinguishable from the engine's thread being held up somewhere outside
/// the pump entirely. Two integers per pump, not a profile.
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

/// `CORDIAL_LOG=input::wheel=trace`. Its own target for the same reason
/// `input::text` has one: the question is what Cordial *sent*, and the
/// general trace is documented as ABI-unsafe and aborts the engine.
/// `CORDIAL_LOG=input::mouse=trace` — every pointer call Cordial makes into the engine.
///
/// Added because hovering a game card shows a Play button on Sober and does not
/// here, and nothing could say whether the hover events were arriving at all.
/// `nativePassMouseMove` had never been traced, so "the engine ignores hover"
/// and "the engine is never told about hover" looked identical from outside —
/// the same ambiguity that made the keyboard take days, where four theories all
/// assumed a delivery problem and the answer was an interpretation one.
///
/// Note the argument meaning of `nativePassMouseMove(FFFF)` is INFERRED as
/// `(x, y, dx, dy)`. Four floats and no tell to disambiguate them, unlike
/// `nativePassKeyEvent`, whose missing scan-code slot said what vocabulary it
/// wanted once anyone read it. If hover events arrive and still do nothing, that
/// inference is the first thing to doubt.
pub fn trace_mouse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing::enabled!(target: "input::mouse", tracing::Level::TRACE))
}

pub fn trace_wheel() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing::enabled!(target: "input::wheel", tracing::Level::TRACE))
}

/// `CORDIAL_LOG=input::text=trace`. Text entry is the one path where the
/// interesting question is what the host *saw*, not what the engine did, so it
/// gets its own target rather than riding on the general trace — which is documented as
/// ABI-unsafe and aborts the engine.
/// `CORDIAL_NO_AGDK_TOUCH=1` — deliver pointer input only through Roblox's own
/// `NativeInputInterface`, not also through AGDK's `onTouchEventNative`.
///
/// Both paths are real and the engine consumes both, so one physical click
/// arrives twice. Kept as a control: it was the first suspect for text focus
/// bouncing and was measured *not* to be the cause, and that result is worth
/// being able to reproduce.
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

/// Which of the two key paths carries a keystroke. **AGDK's is off by default**,
/// and `CORDIAL_AGDK_KEY=1` puts it back.
///
/// ## Settled by measurement, 2026-08-19
///
/// Every key press used to go to the engine twice, and the comment here used to
/// say that nobody had ever observed one path in isolation. Both have now been
/// run alone against a real session:
///
/// | configuration | result |
/// |---|---|
/// | `nativePassKeyEvent` alone | **works** |
/// | AGDK `onKeyDownNative` alone | **nothing works at all** |
/// | both, focused at startup | works |
/// | both, not focused at startup | only `SPACE` arrives |
///
/// So the engine reads `NativeInputInterface.nativePassKeyEvent` and does not
/// read AGDK's key queue — one of the four numbering schemes this module agonises
/// over was never being consulted. And sending both is not merely redundant: the
/// last row is the bug it caused, where a client started without keyboard focus
/// (a scripted launch, `tools/join-run.sh`) lost everything but the one key that
/// happened to survive.
///
/// That also retires the old note in `keyboard` about `D` being the only key that moved
/// the character and Alt causing a jump. Two deliveries of one press, interpreted
/// differently, was exactly the variable nobody had removed, and removing it is
/// the fix rather than another mapping table.
///
/// AGDK delivery is kept behind the flag rather than deleted because it is the
/// standard Android path and a future engine build may start reading it. It is
/// not carrying anything today.
///
/// **Every key press is delivered to the engine twice**, through AGDK's
/// `onKeyDownNative` and through `NativeInputInterface.nativePassKeyEvent`, and
/// until now there was no way to run either alone. The touch path has had that
/// control since the focus-bounce investigation; the key path never did, so
/// nobody has ever observed one in isolation.
///
/// That matters because the symptom does not look like a mapping error. Both
/// natives are registered, both are called, both receive the correct Android
/// keycodes, and both report the engine consumed them — measured — and yet only
/// `D` moves the character, and Ctrl+Alt makes it *jump*. Jump is `SPACE`, and
/// no encoding of Ctrl or Alt is anywhere near `SPACE` in any of the four
/// numbering schemes in play here, so this is not an off-by-N. Two deliveries
/// of one press, interpreted differently, is the variable nobody has removed.
///
pub(super) fn no_agdk_key() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // Inverted: the default is now *not* to send. `CORDIAL_NO_AGDK_KEY` is still
    // honoured so anything scripted against it keeps working.
    *ON.get_or_init(|| std::env::var_os("CORDIAL_AGDK_KEY").is_none())
}

pub(super) fn no_pass_key() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_PASS_KEY").is_some())
}

pub fn trace_text() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing::enabled!(target: "input::text", tracing::Level::TRACE))
}

/// `CORDIAL_LOG=input::keys=trace` -- one line for every key Cordial hands to the engine,
/// and one for every key it withholds.
///
/// Its own target rather than more of `input::text`, because that one is
/// a text-entry trace and prints the editor's focus beside a key rather than
/// what became of it, and the native call's result only ever went to
/// `android::trace`, which is `CORDIAL_TRACE=1` and aborts the engine. Written for
/// the movement bug in GitHub #29, where the question is whether W reaches
/// `nativePassKeyEvent` in the state where the character will not move, and
/// nothing printed an answer without also printing everything else.
///
/// **It records every key, including ones typed into a password box.** The
/// evdev code of a letter is the letter. See the troubleshooting page before
/// attaching one to an issue.
pub fn trace_keys() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing::enabled!(target: "input::keys", tracing::Level::TRACE))
}

/// One `input::keys` line. Pure, so the format is tested rather than
/// remembered: a reporter's paste is only evidence if the fields mean the same
/// thing in every line.
///
/// `path` is `native` for `nativePassKeyEvent`, `agdk` for `onKeyDownNative`,
/// `gate` for a key the Wayland keyboard-focus gate dropped before either.
/// `evdev` is absent on the AGDK path, whose callers disagree about the scan
/// code they pass (Wayland hands evdev, X11 hands evdev plus eight), so the
/// Android keycode is what identifies the key there. `t` is milliseconds since
/// the first key line of the run, which is zero.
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

/// `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS=1` — print what was typed, not just how
/// much of it.
///
/// **The name is the documentation.** The first field anyone debugging this
/// reaches for is Roblox's password box, and `CORDIAL_TRACE_TEXT=1` used to put
/// its contents on the terminal a character at a time and then again in full on
/// every keystroke. Once Ctrl+V is bound it would also print whatever was on
/// the clipboard, which is routinely a password out of a manager and routinely
/// not even this user's. Two other places in this tree logged secrets the same
/// way in the same week — the shell's banner printed a live auth ticket, and
/// `deeplink::describe` printed a whole payload under the words "values not
/// shown" — and both were fixed to names and byte counts.
///
/// Byte counts and caret positions answer every question this switch exists
/// for. The bug it was written for is that characters do not *paint*, which a
/// length answers as well as the text does; where the text itself genuinely
/// matters — a mangled multi-byte character, say — this switch exists and says
/// out loud what turning it on means.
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

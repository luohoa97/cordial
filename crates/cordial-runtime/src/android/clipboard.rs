//! Copy and paste between the host and Roblox.
//!
//! The engine does not ask for `android.content.ClipboardManager`: that is used
//! by Roblox's Java code, which Cordial stands in for
//! (`docs/analysis/webview-surface.md` §1). So the two directions differ. Out of
//! Roblox, the engine publishes `ExternalContentSharing.setClipboardText` on its
//! message bus (`native/clipboard.cpp`) and this module owns the host clipboard.
//! Into Roblox, nothing is requested: on Android a real `EditText` handles
//! Ctrl+V, and Cordial is that editor ([`paste_into_engine`]).
//!
//! **Nothing here logs a clipboard value**, at any verbosity: it may be a
//! password or a private server link. Byte counts and JSON member names only.
//!
//! `CORDIAL_SKIP_CLIPBOARD=1` is the control: classes and subscription are still
//! set up, so only acting on a message differs.
//! `CORDIAL_LOG=clipboard=trace` reports transfers by size and direction.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use cordial_linker_sys as linker;

/// The message the engine publishes to put text on the clipboard. Spelled out
/// because, unlike the four sharing methods, it has no native that returns its
/// id.
const SET_CLIPBOARD_TEXT: &str = "ExternalContentSharing.setClipboardText";

/// The most this bridge moves in either direction. Nothing imposes it: Roblox's
/// text fields are short, so a multi-megabyte paste is far likelier a mistake or
/// an attack than something wanted.
const MAX_BYTES: usize = 64 * 1024;

/// Whether the bridge acts on what it hears. Registration and the subscription
/// happen either way, so a difference between two runs cannot be the engine
/// failing to resolve the callback.
pub fn enabled() -> bool {
    std::env::var_os("CORDIAL_SKIP_CLIPBOARD").is_none()
}

// SAFETY: all of these live in `native/clipboard.cpp`, linked into this binary
// through `cordial-linker-sys`'s `cordial_jni_shim`. The names are generic
// because clipboard is only one caller of that message bus mechanism.
unsafe extern "C" {
    fn cordial_messagebus_subscribe(
        f: *mut c_void,
        message_id: *const c_char,
        sink: Option<extern "C" fn(*const c_char)>,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    fn cordial_messagebus_connection_ptr(message_id: *const c_char) -> i64;
    fn cordial_messagebus_is_connected(
        f: *mut c_void,
        ptr: i64,
        out_connected: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
}

fn take_err(err: Vec<u8>) -> String {
    let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
    String::from_utf8_lossy(&err[..end]).into_owned()
}

// ------------------------------------------------------------------ the payload
//
// The JSON member holding the text is not established, since that needs a copy
// inside a running experience. So it is chosen by rule, and the member taken is
// reported.

/// Member names to look for first, most specific first. `content` leads because
/// the dex carries the error text "setClipboardText received null content value
/// for clipboard", which is a lead and not a declared field name. **INFERRED**,
/// so [`text_from_payload`] does not stop at this list.
const CANDIDATES: &[&str] = &["content", "text", "value", "clipboardText", "data"];

/// The text, and the member it came out of, so the caller can report it: one
/// real copy from inside an experience settles the key.
pub struct Extracted {
    pub key: String,
    pub text: String,
}

/// Hand-written so that the text is never printed: a derived `Debug` would put a
/// clipboard value into test output through `unwrap_err()`.
impl std::fmt::Debug for Extracted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Extracted {{ key: {:?}, {} bytes }}", self.key, self.text.len())
    }
}

/// Pull the text out of a `setClipboardText` payload.
///
/// Fails rather than returning an empty string when nothing looks like the text,
/// which would clear the clipboard while the copy appeared to work. The error
/// names the members present, never their values.
pub fn text_from_payload(json: &str) -> Result<Extracted, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("the payload is not JSON ({} bytes): {e}", json.len()))?;

    // A bare string is not what the bus is documented to carry, but it costs
    // nothing to accept and refusing it would be a failure with no cause
    // anybody could see.
    if let Some(s) = value.as_str() {
        return Ok(Extracted { key: "(the whole payload)".into(), text: s.to_string() });
    }

    let Some(object) = value.as_object() else {
        return Err(format!("the payload is {} and carries no members", kind_of(&value)));
    };

    for key in CANDIDATES {
        if let Some(s) = object.get(*key).and_then(|v| v.as_str()) {
            return Ok(Extracted { key: (*key).to_string(), text: s.to_string() });
        }
    }

    // A lone string is taken to be the text; the member is reported so it can be
    // added to CANDIDATES from an observation.
    let mut strings = object.iter().filter(|(_, v)| v.is_string());
    if let (Some((key, v)), None) = (strings.next(), strings.next()) {
        return Ok(Extracted { key: key.clone(), text: v.as_str().unwrap_or_default().to_string() });
    }

    Err(format!("no member of the payload looks like the text; it has {}", member_names(object)))
}

fn kind_of(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// The member names of a payload, and their types — never their values.
fn member_names(object: &serde_json::Map<String, serde_json::Value>) -> String {
    if object.is_empty() {
        return "no members".into();
    }
    object.iter().map(|(k, v)| format!("{k} ({})", kind_of(v))).collect::<Vec<_>>().join(", ")
}

// -------------------------------------------------------------- engine -> host
//
// The engine publishes on whichever thread the copy happened on, never GTK's. So
// nothing on that thread touches GDK: the sink parks the text and the looper
// thread, which ran `gtk_init`, picks it up.

/// Text the engine published, waiting for the GTK thread.
static PENDING: Mutex<Option<Extracted>> = Mutex::new(None);

/// The sink `native/clipboard.cpp` calls, on the engine's thread. Parses, parks
/// and returns: no GDK, no blocking, and no call back into the engine from
/// inside its own publish.
extern "C" fn on_payload(json: *const c_char) {
    // SAFETY: the C side passes a NUL-terminated string that outlives the call.
    if let Some(json) = unsafe { crate::ffi_util::borrow_request(json) } {
        publish(json);
    }
}

/// Hold the text of a `setClipboardText` payload for [`pump_pending`].
fn publish(json: &CStr) {
    let Ok(json) = json.to_str() else {
        tracing::warn!(target: "clipboard", "the engine published something that is not UTF-8; ignored");
        return;
    };
    match text_from_payload(json) {
        Ok(extracted) => {
            if extracted.text.len() > MAX_BYTES {
                tracing::warn!(
                    target: "clipboard",
                    "refusing {} bytes from the engine; the limit is {MAX_BYTES}",
                    extracted.text.len()
                );
                return;
            }
            tracing::trace!(
                target: "clipboard",
                "engine -> host: {} bytes from the payload's {:?} member",
                extracted.text.len(),
                extracted.key
            );
            *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(extracted);
        }
        // Loud, because the alternative is a copy that silently does nothing.
        Err(e) => tracing::warn!(target: "clipboard", "cannot use the engine's setClipboardText payload: {e}"),
    }
}

/// Hand anything the engine published to the host clipboard.
///
/// **Must be called on the thread that ran `gtk_init`.** [`super::looper::pump`]
/// is that thread; nothing else in this process may call it.
pub fn pump_pending() {
    let Some(extracted) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    match set_host_text(&extracted.text) {
        Ok(()) => tracing::debug!(
            target: "clipboard",
            "{} bytes onto the host clipboard (from the payload's {:?} member)",
            extracted.text.len(),
            extracted.key
        ),
        Err(e) => tracing::warn!(target: "clipboard", "could not reach the host clipboard: {e}"),
    }
}

/// The GDK clipboard of the one display in this process. The engine's surface is
/// a subsurface on the same connection, so this is the host clipboard.
fn host_clipboard() -> Result<gtk4::gdk::Clipboard, String> {
    use gtk4::prelude::DisplayExt;
    let display = gtk4::gdk::Display::default()
        .ok_or_else(|| "GTK has no display open (is this the X11 backend?)".to_string())?;
    Ok(display.clipboard())
}

fn set_host_text(text: &str) -> Result<(), String> {
    host_clipboard()?.set_text(text);
    Ok(())
}

// -------------------------------------------------------------- host -> engine

/// Read the host clipboard, blocking until it answers or the wait runs out.
///
/// GDK has no synchronous read: on Wayland the text lives in another client, so
/// this turns the main loop while `read_text_async` completes. Keep the timeout
/// short, because a paste happens inside the engine's pump and a slow or dead
/// clipboard owner must not freeze the client.
fn host_text(timeout: std::time::Duration) -> Result<String, String> {
    use gtk4::glib;
    use std::cell::RefCell;
    use std::rc::Rc;

    let clipboard = host_clipboard()?;
    let answer: Rc<RefCell<Option<Result<String, String>>>> = Rc::new(RefCell::new(None));
    let sink = answer.clone();
    clipboard.read_text_async(gtk4::gio::Cancellable::NONE, move |r| {
        *sink.borrow_mut() = Some(match r {
            Ok(Some(text)) => Ok(text.to_string()),
            Ok(None) => Err("the host clipboard holds no text".to_string()),
            // The error is GIO's and names a transfer format or a broken pipe,
            // never a value.
            Err(e) => Err(e.to_string()),
        });
    });

    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + timeout;
    while answer.borrow().is_none() {
        if std::time::Instant::now() >= deadline {
            return Err(format!("the host clipboard did not answer within {} ms", timeout.as_millis()));
        }
        // Not `iteration(true)`, which would block for as long as the clipboard
        // owner took and defeat the deadline.
        if !context.iteration(false) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    let answered = answer.borrow_mut().take().expect("just checked it is Some");
    answered
}

/// Put the host clipboard's text into the focused Roblox text box, as Android's
/// `EditText` does on Ctrl+V: insert at the caret, report the new contents, and
/// send no key event.
///
/// Returns how many characters went in. `Ok(0)` means no box had focus and is
/// not a failure.
///
/// **Must be called on the thread that ran `gtk_init`.**
pub fn paste_into_engine(handle: i64) -> Result<usize, String> {
    if !enabled() {
        return Err("the clipboard bridge is off (CORDIAL_SKIP_CLIPBOARD)".into());
    }
    let text = host_text(std::time::Duration::from_millis(400))?;
    if text.len() > MAX_BYTES {
        return Err(format!("the host clipboard holds {} bytes and the limit is {MAX_BYTES}", text.len()));
    }
    let Some(which) = linker::game_activity::focused_textbox() else {
        tracing::trace!(target: "clipboard", "host -> engine: {} bytes, but no box has focus", text.len());
        return Ok(0);
    };
    // `edit_text_buffer` rejects a whole insert that contains a control
    // character, so a newline would paste nothing. Flatten, as a single-line
    // Android field does.
    let flattened: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let Some((contents, caret)) = super::input::edit_text_buffer(super::input::Edit::Insert(&flattened)) else {
        return Err("the field refused the insert".into());
    };
    let _ = linker::game_activity::text_input(handle, &contents, caret, caret);
    super::input::pass_text(which, &contents, caret);
    super::input::deliver_surface_redraw(handle);
    let n = flattened.chars().count();
    tracing::trace!(target: "clipboard", "host -> engine: {n} characters into the focused box");
    Ok(n)
}

/// Insert `text` at the focused box's caret, for the development control
/// surface's `paste` verb, without touching the developer's clipboard.
///
/// **On Wayland this goes through the `gtk::Text` widget, not
/// [`paste_into_engine`] or `TEXT_BUFFER`.** The widget owns a focused field
/// (`wayland::WaylandWindow::editor_owns_text`), so writing the buffer directly
/// leaves it stale, and a keystroke before the next pump tick reverts the paste.
/// GTK emits `changed` synchronously, so buffer, engine and screen are up to
/// date on return.
///
/// Returns the field's new character count, `Ok(0)` when no box had focus.
pub fn paste_text(handle: i64, text: &str) -> Result<usize, String> {
    replace_focused_text(handle, text, false)
}

/// Replace the focused box's whole contents, for the `settext` verb. Not
/// select-all then [`paste_text`], so that a harness using it does not also
/// exercise select-all. Same widget-or-buffer split as [`paste_text`].
pub fn set_text(handle: i64, text: &str) -> Result<usize, String> {
    replace_focused_text(handle, text, true)
}

/// Shared by [`paste_text`] and [`set_text`]: check the size once, then hand
/// off to whichever backend is the authority for the focused field's text.
fn replace_focused_text(handle: i64, text: &str, replace_all: bool) -> Result<usize, String> {
    if text.len() > MAX_BYTES {
        return Err(format!("{} bytes; the limit is {MAX_BYTES}", text.len()));
    }
    if linker::game_activity::focused_textbox().is_none() {
        return Ok(0);
    }
    if let Some(w) = super::wayland::current() {
        // Flattened as for the buffer path, so a payload is treated the same
        // whichever backend holds it.
        let flattened = super::input::flatten_for_field(text);
        return Ok(w.devctl_replace_editor_text(&flattened, replace_all));
    }
    // X11 with its editor window up: the widget owns the text there too, so a
    // write goes into it and its change signal does the rest, exactly as on
    // Wayland above (ADR-062).
    if super::x11_text::available() {
        let flattened = super::input::flatten_for_field(text);
        if let Some(n) = super::x11_text::replace_text(&flattened, replace_all) {
            return Ok(n);
        }
    }
    // X11 without an editor (it failed to start, or `CORDIAL_X11_EDITOR=off`):
    // `TEXT_BUFFER` is the only place the text lives. Also the safe fallback for
    // Wayland before a window exists.
    match super::input::devctl_replace_text(text, replace_all, MAX_BYTES)? {
        None => Ok(0),
        Some((which, contents, caret)) => {
            let _ = linker::game_activity::text_input(handle, &contents, caret, caret);
            super::input::pass_text(which, &contents, caret);
            super::input::deliver_surface_redraw(handle);
            Ok(contents.chars().count())
        }
    }
}

// ------------------------------------------------------------------- arming

static ARMED: AtomicBool = AtomicBool::new(false);
static CONNECTION: AtomicI64 = AtomicI64::new(0);
static IS_CONNECTED_NATIVE: OnceLock<usize> = OnceLock::new();

/// Subscribe to `ExternalContentSharing.setClipboardText`, once.
///
/// Called from [`super::looper::pump`] because the bus must exist before
/// anything subscribes, and by then the app bridge has started. Re-opening the
/// library returns the handle already loaded.
pub fn arm() {
    if ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    let lib = match linker::dlopen("libroblox.so", 0x2 /* RTLD_NOW */) {
        Ok(lib) => lib,
        Err(e) => {
            tracing::warn!(target: "clipboard", "cannot reach the engine's symbols: {e}");
            return;
        }
    };
    let Some(subscribe) = lib.symbol("Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw") else {
        tracing::warn!(
            target: "clipboard",
            "doSubscribeRaw is not exported; copying out of Roblox will do nothing"
        );
        return;
    };

    // The sink goes into the subscribe call itself: the bus may deliver
    // synchronously from inside it, and a callback with no sink yet would drop
    // the message silently.
    let sink = if enabled() {
        Some(on_payload as extern "C" fn(*const c_char))
    } else {
        tracing::info!(target: "clipboard", "bridge off (CORDIAL_SKIP_CLIPBOARD); subscribing anyway, as a control");
        None
    };

    let id = CString::new(SET_CLIPBOARD_TEXT).expect("the message id has no NUL in it");
    let mut err = vec![0u8; 512];
    // SAFETY: `subscribe` resolved under its own name, so it is the native this
    // signature describes; every buffer outlives the call.
    let rc = unsafe {
        cordial_messagebus_subscribe(subscribe, id.as_ptr(), sink, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc != 0 {
        tracing::warn!(target: "clipboard", "doSubscribeRaw failed: {}", take_err(err));
        return;
    }
    // SAFETY: reads a value the subscribe call above stored, keyed by the same
    // message id.
    let ptr = unsafe { cordial_messagebus_connection_ptr(id.as_ptr()) };
    CONNECTION.store(ptr, Ordering::Relaxed);
    if let Some(f) = lib.symbol("Java_com_roblox_universalapp_messagebus_Connection_isConnected") {
        let _ = IS_CONNECTED_NATIVE.set(f as usize);
    }
    match connected() {
        Some(true) => {
            tracing::debug!(target: "clipboard", "subscribed to {SET_CLIPBOARD_TEXT}; the bus says it is live")
        }
        Some(false) => tracing::warn!(
            target: "clipboard",
            "subscribed to {SET_CLIPBOARD_TEXT}, but the bus says the connection is not live"
        ),
        None => tracing::debug!(
            target: "clipboard",
            "subscribed to {SET_CLIPBOARD_TEXT}; nothing here can confirm it (no Connection came back)"
        ),
    }
}

/// What `Connection.isConnected` says about the subscription, or `None` when
/// there is nothing to ask about.
pub fn connected() -> Option<bool> {
    let ptr = CONNECTION.load(Ordering::Relaxed);
    let f = *IS_CONNECTED_NATIVE.get()? as *mut c_void;
    if ptr == 0 {
        return None;
    }
    let mut out: c_int = -1;
    let mut err = vec![0u8; 256];
    // SAFETY: the native resolved under its own name; the buffers outlive the call.
    let rc = unsafe {
        cordial_messagebus_is_connected(f, ptr, &mut out as *mut c_int, err.as_mut_ptr() as *mut c_char, err.len())
    };
    (rc == 0).then_some(out != 0)
}

/// Publish a `setClipboardText` on the engine's own bus, so the outward path can
/// be tested without an account or an experience. It goes through the real
/// `publishRaw` and subscription.
///
/// It does not test the payload's member name, which the caller chooses; that
/// stays INFERRED.
pub fn publish_probe(text: &str) -> Result<(), String> {
    let lib = linker::dlopen("libroblox.so", 0x2 /* RTLD_NOW */)
        .map_err(|e| format!("cannot reach the engine's symbols: {e}"))?;
    let publish = lib
        .symbol("Java_com_roblox_universalapp_messagebus_MessageBus_publishRaw")
        .ok_or_else(|| "publishRaw is not exported".to_string())?;
    let payload = serde_json::json!({ "content": text }).to_string();
    // SAFETY: `publish` was just resolved from the loaded `libroblox.so` above,
    // and the library is never unloaded.
    unsafe {
        linker::game_activity::call_static_strings(
            publish,
            "com/roblox/universalapp/messagebus/MessageBus",
            &[SET_CLIPBOARD_TEXT, &payload],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_member_wins() {
        let e = text_from_payload(r#"{"content":"hello","text":"wrong"}"#).unwrap();
        assert_eq!(e.key, "content");
        assert_eq!(e.text, "hello");
    }

    #[test]
    fn a_later_candidate_is_taken_when_the_first_is_absent() {
        let e = text_from_payload(r#"{"kind":"text","text":"hello"}"#).unwrap();
        assert_eq!(e.key, "text");
        assert_eq!(e.text, "hello");
    }

    #[test]
    fn a_lone_string_is_taken_and_named() {
        let e = text_from_payload(r#"{"somethingNobodyPredicted":"hello","count":3}"#).unwrap();
        assert_eq!(e.key, "somethingNobodyPredicted");
        assert_eq!(e.text, "hello");
    }

    /// The case AGENTS.md is about. Two strings and no candidate is a payload
    /// this cannot read, and reading it wrongly would put somebody else's
    /// string on the clipboard.
    #[test]
    fn an_unreadable_payload_fails_rather_than_guessing() {
        let e = text_from_payload(r#"{"a":"one","b":"two"}"#).unwrap_err();
        assert!(e.contains("a (a string)"), "{e}");
        assert!(e.contains("b (a string)"), "{e}");
    }

    #[test]
    fn an_empty_object_fails_rather_than_clearing_the_clipboard() {
        assert!(text_from_payload("{}").is_err());
    }

    /// An empty *string* is a real value and is not the same thing: somebody
    /// copying an empty selection gets an empty clipboard, which is correct.
    #[test]
    fn an_empty_string_is_a_value() {
        let e = text_from_payload(r#"{"content":""}"#).unwrap();
        assert_eq!(e.text, "");
    }

    #[test]
    fn not_json_at_all_says_so_without_quoting_it() {
        let e = text_from_payload("hunter2").unwrap_err();
        assert!(!e.contains("hunter2"), "the error quoted the payload: {e}");
        assert!(e.contains("7 bytes"), "{e}");
    }

    /// The GDK half, against a real compositor.
    ///
    /// Ignored by default and guarded by an environment variable, because it
    /// takes the display's clipboard. Point `WAYLAND_DISPLAY` at a compositor
    /// nobody is using:
    ///
    /// ```text
    /// WAYLAND_DISPLAY=<nested> CORDIAL_CLIPBOARD_LIVE_TEST=1 \
    ///   cargo test -p cordial-runtime --release -- --ignored --test-threads=1 a_round_trip
    /// ```
    ///
    /// A pass shows `set_text` and `read_text_async` agreeing, not that the rest
    /// of the desktop can see it: GDK answers from this process's own provider.
    #[test]
    #[ignore = "opens a window and takes the display's clipboard"]
    fn a_round_trip_through_gdk() {
        if std::env::var_os("CORDIAL_CLIPBOARD_LIVE_TEST").is_none() {
            panic!("refusing to take a clipboard without CORDIAL_CLIPBOARD_LIVE_TEST=1");
        }
        cordial_window::host_window::init_wayland().expect("a Wayland compositor to talk to");
        let window = cordial_window::host_window::HostWindow::with_canvas("clipboard probe", 320, 200);
        window.present();
        window.wait_until_mapped(std::time::Duration::from_secs(5)).expect("a mapped window");

        let clipboard = host_clipboard().expect("a display");
        set_host_text("round-trip-probe").expect("set_text");
        let read = host_text(std::time::Duration::from_secs(2));
        println!("is_local={} read={:?}", clipboard.is_local(), read.as_ref().map(|s| s.len()));
        assert_eq!(read.expect("the clipboard to answer"), "round-trip-probe");

        // The rest of the chain, from where the engine's callback hands over,
        // with no running engine.
        let payload = CString::new(r#"{"content":"published-probe"}"#).unwrap();
        on_payload(payload.as_ptr());
        pump_pending();
        assert_eq!(host_text(std::time::Duration::from_secs(2)).expect("the clipboard to answer"), "published-probe");

        // `CORDIAL_CLIPBOARD_LIVE_HOLD=<secs>` keeps the window and selection
        // alive so another client can try to read it, the only way to tell GDK
        // answering itself from the compositor handing it on.
        if let Some(secs) = std::env::var("CORDIAL_CLIPBOARD_LIVE_HOLD").ok().and_then(|s| s.parse().ok()) {
            let context = gtk4::glib::MainContext::default();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < until {
                if !context.iteration(false) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }

    /// Nothing that reports on a payload may print what is in it.
    #[test]
    fn member_names_never_carry_values() {
        let v: serde_json::Value = serde_json::from_str(r#"{"a":"hunter2","b":"s3cret"}"#).unwrap();
        let names = member_names(v.as_object().unwrap());
        assert!(!names.contains("hunter2"), "{names}");
        assert!(!names.contains("s3cret"), "{names}");
        assert!(names.contains('a') && names.contains('b'), "{names}");
    }
}

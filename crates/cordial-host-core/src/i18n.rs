//! The launcher's text in the user's language: GNU gettext, asked through the C
//! library ([ADR-107](../../../docs/adr/ADR-107-the-launcher-is-translated-with-gettext.md)).
//! How to add a string or a language is in `po/README.md`.
//!
//! What a catalog does not have is shown in English. Logs, `--doctor` and
//! `--diagnostics` are not translated: maintainers read those.

use std::ffi::{c_char, c_ulong, CStr, CString};
use std::os::unix::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, Ordering};

const DOMAIN: &CStr = c"cordial";

// glibc's own, which the `libc` crate does not declare.
unsafe extern "C" {
    fn bindtextdomain(domain: *const c_char, dir: *const c_char) -> *mut c_char;
    fn bind_textdomain_codeset(domain: *const c_char, codeset: *const c_char) -> *mut c_char;
    fn dgettext(domain: *const c_char, msgid: *const c_char) -> *mut c_char;
    fn dngettext(domain: *const c_char, one: *const c_char, many: *const c_char, n: c_ulong) -> *mut c_char;
}

/// Whether [`init`] ran. Without it gettext would look in `/usr/share/locale`, and
/// the client and the tests would speak the language of an installed Cordial.
static BOUND: AtomicBool = AtomicBool::new(false);

/// Find the catalogs beside this program, `<prefix>/bin/..` to `<prefix>/share/locale`,
/// because an AppImage is somewhere new at every start. The language is the locale's,
/// which GTK sets when it starts.
pub fn init() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(prefix) = exe.parent().and_then(|bin| bin.parent()) else { return };
    let Ok(dir) = CString::new(prefix.join("share/locale").into_os_string().into_vec()) else { return };
    // SAFETY: NUL-terminated strings, which both calls copy.
    unsafe {
        bindtextdomain(DOMAIN.as_ptr(), dir.as_ptr());
        bind_textdomain_codeset(DOMAIN.as_ptr(), c"UTF-8".as_ptr());
    }
    BOUND.store(true, Ordering::Relaxed);
}

/// `text` in the user's language. A `{name}` in it is for [`fill`].
pub fn tr(text: &str) -> String {
    let Some(msgid) = msgid(text) else { return text.to_owned() };
    // SAFETY: both are NUL-terminated and outlive the call. The answer is `msgid` or
    // part of a catalog, which is never unloaded, and is copied at once.
    unsafe { owned(dgettext(DOMAIN.as_ptr(), msgid.as_ptr())) }
}

/// The form of a text that goes with the number `n`: other languages have more than two.
pub fn trn(one: &str, many: &str, n: u64) -> String {
    let (Some(a), Some(b)) = (msgid(one), msgid(many)) else {
        return if n == 1 { one } else { many }.to_owned();
    };
    // SAFETY: as in `tr`.
    unsafe { owned(dngettext(DOMAIN.as_ptr(), a.as_ptr(), b.as_ptr(), n as c_ulong)) }
}

/// Marks a text for the catalogs where it is written, when [`tr`] is called elsewhere.
pub const fn noop(text: &'static str) -> &'static str {
    text
}

/// `text` with each `{name}` replaced by its value. `format!` only takes a literal. A
/// name that is not in `values` stays as it is, so a mistake in a catalog is only ugly.
pub fn fill(text: &str, values: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let found = rest
            .split_once('}')
            .and_then(|(name, after)| values.iter().find(|(known, _)| *known == name).map(|(_, value)| (value, after)));
        match found {
            Some((value, after)) => {
                out.push_str(&value.to_string());
                rest = after;
            }
            None => out.push('{'),
        }
    }
    out.push_str(rest);
    out
}

/// None for what is not to be looked up. The empty text is a catalog's header.
fn msgid(text: &str) -> Option<CString> {
    if text.is_empty() || !BOUND.load(Ordering::Relaxed) {
        return None;
    }
    CString::new(text).ok()
}

/// SAFETY: `text` must be a NUL-terminated string.
unsafe fn owned(text: *const c_char) -> String {
    // SAFETY: the caller's promise.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_go_where_their_names_are() {
        let game = "{time} {odd}";
        assert_eq!(fill("{game}: {time}", &[("time", &"5 min"), ("game", &game)]), "{time} {odd}: 5 min");
        assert_eq!(fill("{tmie} { {", &[("time", &5)]), "{tmie} { {");
    }

    #[test]
    fn without_catalogs_it_is_english() {
        assert_eq!(tr("Play"), "Play");
        assert_eq!([trn("game", "games", 1), trn("game", "games", 5)], ["game", "games"]);
    }
}

//! The cookies web windows share while the client runs, as a browser's windows
//! do. Each window used to start with an empty jar, so a page never met the same
//! visitor twice.
//!
//! In memory only: the jar holds the login, which ADR-012 keeps out of files
//! WebKit would write. One profile per process, so no other profile can share
//! it. Whose jar it is, the runtime decides (`cordial_runtime::web_cookies`).

use std::cell::RefCell;

use libadwaita::glib;
use webkit6::soup::Cookie;

const LOGIN: &str = ".ROBLOSECURITY";
const ROBLOX: &str = "https://www.roblox.com/";

struct Shared {
    session: webkit6::NetworkSession,
    /// The login the engine gave the last window.
    login: Option<String>,
    /// A page has signed in by itself, so nobody knows whose jar this is.
    foreign: bool,
}

thread_local! {
    /// WebKit's objects belong to the GTK main thread, like the dialogs.
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

/// Give the next window an empty jar, because this one is another account's.
pub fn forget() {
    SHARED.set(None);
}

/// The session for a window that opens with `login`: the last window's, unless
/// there is none or nobody knows whose it is.
pub(crate) fn session(login: Option<&str>) -> webkit6::NetworkSession {
    SHARED.with_borrow_mut(|slot| {
        if let Some(shared) = slot.as_mut().filter(|s| !s.foreign) {
            shared.login = login.map(str::to_string);
            return shared.session.clone();
        }
        let session = webkit6::NetworkSession::new_ephemeral();
        if let Some(cookies) = session.cookie_manager() {
            cookies.connect_changed(notice_foreign_login);
        }
        tracing::debug!(target: "webview", "web windows start with an empty cookie jar");
        *slot = Some(Shared { session: session.clone(), login: login.map(str::to_string), foreign: false });
        session
    })
}

/// Keeps a session until its jar has answered a query. WebKit crashes when a jar
/// outlives its session, and a query holds the jar until just after its callback
/// has returned. Move it into the callback.
pub(crate) struct Held(Option<webkit6::NetworkSession>);

pub(crate) fn hold(session: &webkit6::NetworkSession) -> Held {
    Held(Some(session.clone()))
}

impl Drop for Held {
    fn drop(&mut self) {
        let session = self.0.take();
        glib::idle_add_local_once(move || drop(session));
    }
}

pub(crate) fn add_cookie(session: &webkit6::NetworkSession, mut cookie: Cookie) {
    let Some(jar) = session.cookie_manager() else { return };
    let name = cookie.name().unwrap_or_default();
    let held = hold(session);
    jar.add_cookie(&cookie, gtk4::gio::Cancellable::NONE, move |result| {
        let _held = held;
        // Never the value.
        if let Err(e) = result {
            tracing::warn!(target: "webview", "could not set the {name} cookie: {e}");
        }
    });
}

/// Mark the jar when it holds a login the engine did not put there.
fn notice_foreign_login(jar: &webkit6::CookieManager) {
    let Some(session) = SHARED.with_borrow(|slot| slot.as_ref().map(|s| s.session.clone())) else { return };
    // A jar that a new one has replaced can still change.
    if session.cookie_manager().as_ref() != Some(jar) {
        return;
    }
    let held = hold(&session);
    jar.cookies(ROBLOX, gtk4::gio::Cancellable::NONE, move |found| {
        let held = held;
        let mut found = found.unwrap_or_default();
        let login = found.iter_mut().find_map(|c| c.value().filter(|_| c.name().as_deref() == Some(LOGIN)));
        SHARED.with_borrow_mut(|slot| {
            if let Some(shared) = slot.as_mut().filter(|s| Some(&s.session) == held.0.as_ref()) {
                shared.foreign |= login.is_some_and(|l| !l.is_empty() && shared.login.as_deref() != Some(l.as_str()));
            }
        });
    });
}

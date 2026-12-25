//! The cookies web windows share while the client runs, as a browser's windows
//! do. Each window used to start with an empty jar, so a page never met the same
//! visitor twice.
//!
//! In memory only: the jar holds the login, which ADR-012 keeps out of files
//! WebKit would write. One profile per process, so no other profile can share
//! it. Whose jar it is, the runtime decides (`cordial_runtime::web_cookies`).

use std::cell::RefCell;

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

/// Mark the jar when it holds a login the engine did not put there.
fn notice_foreign_login(cookies: &webkit6::CookieManager) {
    let jar = cookies.clone();
    cookies.cookies(ROBLOX, gtk4::gio::Cancellable::NONE, move |found| {
        let login =
            found.unwrap_or_default().iter_mut().find_map(|c| c.value().filter(|_| c.name().as_deref() == Some(LOGIN)));
        let Some(login) = login.filter(|l| !l.is_empty()) else { return };
        SHARED.with_borrow_mut(|slot| {
            // An older jar can still answer after a new one has replaced it.
            if let Some(shared) = slot.as_mut().filter(|s| s.session.cookie_manager().as_ref() == Some(&jar)) {
                shared.foreign |= shared.login.as_deref() != Some(login.as_str());
            }
        });
    });
}

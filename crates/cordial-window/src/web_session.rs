//! The cookies web windows share while the client runs, as a browser's windows
//! do, and what of them is kept for the next run. Each window used to start with
//! an empty jar, so a page never met the same visitor twice.
//!
//! WebKit itself keeps nothing: its jar holds the login, which ADR-012 keeps out
//! of any file WebKit would write. The rest goes to the [`CookieStore`] the
//! runtime installs, which also decides whose jar it is
//! (`cordial_runtime::web_cookies`).

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use libadwaita::glib;
use serde::{Deserialize, Serialize};
use webkit6::soup::{Cookie, SameSitePolicy};

const LOGIN: &str = ".ROBLOSECURITY";

/// The engine's, handed to every window. Kept as well, the login would be in a
/// second place and an old device name could win over the engine's.
const ENGINES: [&str; 4] = [LOGIN, "RBXEventTrackerV2", "GuestData", "RBXAppDeviceIdentifier"];

/// A page sets several cookies at once, and a security check changes one of its
/// own every few minutes.
const SAVE_AFTER: Duration = Duration::from_secs(3);

/// Where cookies are kept between runs, as text only this module reads.
pub struct CookieStore {
    /// What an earlier run saved, if it is the next window's to use.
    pub load: fn() -> Option<String>,
    pub save: fn(&str),
    /// Drop what is saved: a page signed in by itself, so nobody knows whose it is.
    pub forget: fn(),
}

static STORE: OnceLock<CookieStore> = OnceLock::new();

/// Without one, cookies end with the process. Only the first call counts.
pub fn keep_cookies_in(store: CookieStore) {
    let _ = STORE.set(store);
}

struct Shared {
    session: webkit6::NetworkSession,
    /// The login the engine gave the last window.
    login: Option<String>,
    /// A page has signed in by itself.
    foreign: bool,
    /// For [`CookieStore::save`], once the timer that is running ends.
    unsaved: Option<String>,
    timer: bool,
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
        let saved = STORE.get().and_then(|store| (store.load)()).map(|text| restore(&text)).unwrap_or_default();
        tracing::debug!(target: "webview", "web windows start with {} cookie(s) from an earlier run", saved.len());
        for cookie in saved {
            add_cookie(&session, cookie);
        }
        if let Some(jar) = session.cookie_manager() {
            jar.connect_changed(jar_changed);
        }
        let login = login.map(str::to_string);
        *slot = Some(Shared { session: session.clone(), login, foreign: false, unsaved: None, timer: false });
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

/// Notice a login the engine did not put there, and otherwise save the jar soon.
fn jar_changed(jar: &webkit6::CookieManager) {
    let Some(session) = SHARED.with_borrow(|slot| slot.as_ref().map(|s| s.session.clone())) else { return };
    // A jar that a new one has replaced can still change.
    if session.cookie_manager().as_ref() != Some(jar) {
        return;
    }
    let held = hold(&session);
    jar.all_cookies(gtk4::gio::Cancellable::NONE, move |found| {
        let held = held;
        let Ok(mut found) = found else { return };
        // There can be several, for different hosts.
        let logins: Vec<glib::GString> = found
            .iter_mut()
            .filter_map(|c| c.value().filter(|v| !v.is_empty() && c.name().as_deref() == Some(LOGIN)))
            .collect();
        SHARED.with_borrow_mut(|slot| {
            let Some(shared) = slot.as_mut().filter(|s| Some(&s.session) == held.0.as_ref()) else { return };
            let foreign = logins.iter().any(|l| shared.login.as_deref() != Some(l.as_str()));
            if foreign && !shared.foreign {
                shared.foreign = true;
                shared.unsaved = None;
                if let Some(store) = STORE.get() {
                    (store.forget)();
                }
            }
            if shared.foreign || STORE.get().is_none() {
                return;
            }
            shared.unsaved = Some(keep(&mut found));
            if !std::mem::replace(&mut shared.timer, true) {
                glib::timeout_add_local_once(SAVE_AFTER, save);
            }
        });
    });
}

fn save() {
    let unsaved = SHARED.with_borrow_mut(|slot| {
        let shared = slot.as_mut()?;
        shared.timer = false;
        shared.unsaved.take()
    });
    if let (Some(text), Some(store)) = (unsaved, STORE.get()) {
        (store.save)(&text);
    }
}

/// A cookie as it is saved. Not a `Set-Cookie` line, which cannot say that a
/// cookie is for one host only.
#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Kept {
    domain: String,
    path: String,
    name: String,
    value: String,
    /// Seconds since 1970, as the page set it.
    expires: i64,
    secure: bool,
    http_only: bool,
    same_site: String,
}

/// The cookies of `jar` to save. Only Roblox's own: a payment page's login is
/// not Cordial's to store. And none without an expiry, which a browser drops
/// when it closes.
fn keep(jar: &mut [Cookie]) -> String {
    let mut kept: Vec<Kept> = jar
        .iter_mut()
        .filter_map(|c| {
            let (name, domain) = (c.name()?.to_string(), c.domain()?.to_string());
            let host = domain.trim_start_matches('.');
            let roblox = host == "roblox.com" || host.ends_with(".roblox.com");
            if !roblox || ENGINES.contains(&name.as_str()) {
                return None;
            }
            Some(Kept {
                expires: c.expires()?.to_unix(),
                value: c.value()?.to_string(),
                path: c.path()?.to_string(),
                secure: c.is_secure(),
                http_only: c.is_http_only(),
                same_site: match c.same_site_policy() {
                    SameSitePolicy::Strict => "strict",
                    SameSitePolicy::Lax => "lax",
                    _ => "none",
                }
                .to_string(),
                name,
                domain,
            })
        })
        .collect();
    // WebKit's order varies, and an unchanged jar is not written again.
    kept.sort();
    serde_json::to_string(&kept).unwrap_or_default()
}

/// The cookies in `saved` that have not run out.
fn restore(saved: &str) -> Vec<Cookie> {
    let now = SystemTime::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_secs() as i64);
    let kept: Vec<Kept> = serde_json::from_str(saved).unwrap_or_default();
    kept.iter()
        .filter(|k| k.expires > now && !ENGINES.contains(&k.name.as_str()))
        .filter_map(|k| {
            let mut cookie = Cookie::new(&k.name, &k.value, &k.domain, &k.path, -1);
            cookie.set_expires(&glib::DateTime::from_unix_utc(k.expires).ok()?);
            cookie.set_secure(k.secure);
            cookie.set_http_only(k.http_only);
            cookie.set_same_site_policy(match k.same_site.as_str() {
                "strict" => SameSitePolicy::Strict,
                "lax" => SameSitePolicy::Lax,
                _ => SameSitePolicy::None,
            });
            Some(cookie)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, domain: &str, expires: Option<i64>) -> Cookie {
        let mut cookie = Cookie::new(name, "fake-value", domain, "/", -1);
        if let Some(at) = expires {
            cookie.set_expires(&glib::DateTime::from_unix_utc(at).unwrap());
        }
        cookie
    }

    #[test]
    fn a_cookie_comes_back_as_it_was_set() {
        let mut one = cookie("one", ".roblox.com", Some(4_000_000_000));
        one.set_secure(true);
        one.set_http_only(true);
        one.set_same_site_policy(SameSitePolicy::Lax);
        let host_only = cookie("two", "www.roblox.com", Some(4_000_000_000));
        let mut back = restore(&keep(&mut [host_only, one]));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].domain().as_deref(), Some(".roblox.com"));
        assert_eq!(back[0].expires().unwrap().to_unix(), 4_000_000_000, "never extended");
        assert!(back[0].is_secure() && back[0].is_http_only());
        assert_eq!(back[0].same_site_policy(), SameSitePolicy::Lax);
        assert_eq!(back[1].domain().as_deref(), Some("www.roblox.com"), "still for one host only");
        assert!(!back[1].is_secure() && !back[1].is_http_only());
    }

    #[test]
    fn the_login_and_what_a_browser_would_drop_are_not_saved() {
        let later = Some(4_000_000_000);
        let mut jar: Vec<Cookie> = ENGINES.iter().map(|name| cookie(name, ".roblox.com", later)).collect();
        jar.push(cookie("until-closed", ".roblox.com", None));
        jar.push(cookie("bank", ".notroblox.com", later));
        assert_eq!(keep(&mut jar), "[]");
    }

    #[test]
    fn a_cookie_that_has_run_out_is_not_restored() {
        let saved = keep(&mut [cookie("old", ".roblox.com", Some(1_000_000_000))]);
        assert!(saved.contains("old") && restore(&saved).is_empty());
        assert!(restore("not json").is_empty());
    }
}

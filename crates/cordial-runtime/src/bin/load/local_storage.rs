//! The store behind native/local_storage.cpp's `PlatformLocalStorageHandler`: the
//! per-user, per-key secure values of `ILocalStorageHandlerCore.setPlatformImpl`.
//! Neither `RbxStorage`, the content cache, nor `LocalStorageManager`.
//!
//! Not a `secrets::Kind`: those hold one document per profile, and this is any number of
//! small values keyed by an account and a name the engine picks. It follows
//! `secrets::active()`, the same keyring, file or none decision the cookies and the
//! identity follow, and has its own reads and writes under its own schema.
//!
//! Key names are logged, stored values and user ids never are.
//!
//! A fresh connection per call rather than secrets.rs's worker thread, because the calls
//! are few: a keyring daemon that does not answer costs one leaked thread for the call
//! that hit it, not every later call.

use std::collections::HashMap;
use std::ffi::CStr;
use std::io::Write as _;
use std::os::raw::{c_char, c_int, c_longlong};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::Duration;

use cordial_runtime::secrets::{self, Store};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const IFACE_SERVICE: &str = "org.freedesktop.Secret.Service";
const IFACE_ITEM: &str = "org.freedesktop.Secret.Item";
/// A schema of its own, so that a search for a session in secrets.rs's
/// `org.cordial.Session` can never turn up one of these.
const SCHEMA: &str = "org.cordial.LocalStorageSecureValue";
const CONTENT_TYPE: &str = "text/plain; charset=utf8";
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
const FILE_NAME: &str = "local-storage-secrets.json";

fn profile_dir() -> PathBuf {
    cordial_runtime::profile::active()
}

/// Keyed by profile path, because two profiles can have the same name, plus the
/// account and the engine's name for the value. Without `key` it matches every value
/// held for that account, which `delete_user` relies on.
fn attrs(user_id: i64, key: Option<&str>) -> HashMap<String, String> {
    let mut m = HashMap::from([
        ("xdg:schema".to_string(), SCHEMA.to_string()),
        ("application".to_string(), "cordial".to_string()),
        ("profile".to_string(), profile_dir().display().to_string()),
        ("user".to_string(), user_id.to_string()),
    ]);
    if let Some(k) = key {
        m.insert("key".to_string(), k.to_string());
    }
    m
}

fn with_timeout<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<T, String>>(1);
    if std::thread::Builder::new()
        .name("cordial-ls-secret".to_string())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .is_err()
    {
        return Err("could not start a worker thread".to_string());
    }
    rx.recv_timeout(CALL_TIMEOUT)
        .unwrap_or_else(|_| Err(format!("the secret service did not answer within {} seconds", CALL_TIMEOUT.as_secs())))
}

fn session() -> Result<(Connection, Proxy<'static>, OwnedObjectPath, OwnedObjectPath), String> {
    let conn = Connection::session().map_err(|_| "there is no session bus".to_string())?;
    let service = Proxy::new_owned(conn.clone(), SERVICE, SERVICE_PATH, IFACE_SERVICE)
        .map_err(|e| format!("the secret service could not be addressed ({e})"))?;
    let (_output, open_session): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Value::from("")))
        .map_err(|_| "there is no secret service on the session bus".to_string())?;
    let collection: OwnedObjectPath = service
        .call("ReadAlias", &("default",))
        .map_err(|e| format!("the secret service has no default collection ({e})"))?;
    if collection.as_str() == "/" {
        return Err("the secret service has no default collection".to_string());
    }
    Ok((conn, service, open_session, collection))
}

fn proxy(conn: &Connection, path: &OwnedObjectPath, iface: &'static str) -> Result<Proxy<'static>, String> {
    Proxy::new_owned(conn.clone(), SERVICE, path.clone().into_inner(), iface)
        .map_err(|e| format!("{path} could not be addressed ({e})"))
}

fn keyring_read(request_attrs: HashMap<String, String>) -> Result<Option<String>, String> {
    with_timeout(move || {
        let (conn, service, item_session, _collection) = session()?;
        let (unlocked, _locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = service
            .call("SearchItems", &(request_attrs,))
            .map_err(|e| format!("the keyring could not be searched ({e})"))?;
        let Some(item) = unlocked.into_iter().next() else {
            return Ok(None);
        };
        let (_session, _parameters, value, _content): (OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
            proxy(&conn, &item, IFACE_ITEM)?
                .call("GetSecret", &(&item_session,))
                .map_err(|e| format!("the stored value could not be read ({e})"))?;
        String::from_utf8(value).map(Some).map_err(|_| "the stored value is not text".to_string())
    })
}

fn keyring_write(request_attrs: HashMap<String, String>, label: String, body: String) -> Result<(), String> {
    with_timeout(move || {
        let (conn, _service, item_session, collection) = session()?;
        let mut properties: HashMap<&str, Value<'_>> = HashMap::new();
        properties.insert("org.freedesktop.Secret.Item.Label", Value::from(label.as_str()));
        properties.insert("org.freedesktop.Secret.Item.Attributes", Value::from(request_attrs));
        let secret = (item_session, Vec::<u8>::new(), body.into_bytes(), CONTENT_TYPE);
        let (_item, prompt): (OwnedObjectPath, OwnedObjectPath) =
            proxy(&conn, &collection, "org.freedesktop.Secret.Collection")?
                .call("CreateItem", &(properties, secret, true))
                .map_err(|e| format!("the value could not be stored ({e})"))?;
        if prompt.as_str() != "/" {
            return Err("storing the value would have needed a prompt".to_string());
        }
        Ok(())
    })
}

fn keyring_remove(request_attrs: HashMap<String, String>) -> Result<(), String> {
    with_timeout(move || {
        let (conn, service, _item_session, _collection) = session()?;
        let (unlocked, _locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = service
            .call("SearchItems", &(request_attrs,))
            .map_err(|e| format!("the keyring could not be searched ({e})"))?;
        for item in unlocked {
            let _prompt: OwnedObjectPath = proxy(&conn, &item, IFACE_ITEM)?
                .call("Delete", &())
                .map_err(|e| format!("a stored value could not be removed ({e})"))?;
        }
        Ok(())
    })
}

// The file backend: one JSON document per profile, written to a temporary file and
// renamed, so a reader sees the old body or the new one and never half of either.

type FileMap = HashMap<String, HashMap<String, String>>;

fn file_path() -> PathBuf {
    profile_dir().join(FILE_NAME)
}

fn file_load() -> FileMap {
    std::fs::read_to_string(file_path()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn file_save(map: &FileMap) -> std::io::Result<()> {
    let final_path = file_path();
    let tmp = profile_dir().join(format!("{FILE_NAME}.new"));
    let body = serde_json::to_string(map).map_err(std::io::Error::other)?;

    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &final_path)
}

fn get(user_id: i64, key: &str) -> Option<String> {
    match secrets::active() {
        Store::None => None,
        Store::File => file_load().get(&user_id.to_string()).and_then(|m| m.get(key)).cloned(),
        Store::Keyring => match keyring_read(attrs(user_id, Some(key))) {
            Ok(v) => v,
            Err(why) => {
                tracing::warn!(target: "local_storage", "{key}: not read back ({why})");
                None
            }
        },
    }
}

fn set(user_id: i64, key: &str, value: &str) -> bool {
    match secrets::active() {
        // Accepted and discarded, as in secrets.rs: the engine could not explain a refusal
        // to somebody who opted out of storage.
        Store::None => true,
        Store::File => {
            let mut map = file_load();
            map.entry(user_id.to_string()).or_default().insert(key.to_string(), value.to_string());
            match file_save(&map) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(target: "local_storage", "{key}: not saved ({e})");
                    false
                }
            }
        }
        Store::Keyring => {
            let label = format!(
                "Cordial: Roblox local storage ({key}) for profile {:?}",
                profile_dir().file_name().map(|n| n.to_string_lossy().into_owned())
            );
            match keyring_write(attrs(user_id, Some(key)), label, value.to_string()) {
                Ok(()) => true,
                Err(why) => {
                    tracing::warn!(target: "local_storage", "{key}: not saved ({why})");
                    false
                }
            }
        }
    }
}

fn delete(user_id: i64, key: &str) -> bool {
    match secrets::active() {
        Store::None => true,
        Store::File => {
            let mut map = file_load();
            if let Some(m) = map.get_mut(&user_id.to_string()) {
                m.remove(key);
            }
            match file_save(&map) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(target: "local_storage", "{key}: not removed ({e})");
                    false
                }
            }
        }
        Store::Keyring => match keyring_remove(attrs(user_id, Some(key))) {
            Ok(()) => true,
            Err(why) => {
                tracing::warn!(target: "local_storage", "{key}: not removed ({why})");
                false
            }
        },
    }
}

fn delete_user(user_id: i64) -> bool {
    match secrets::active() {
        Store::None => true,
        Store::File => {
            let mut map = file_load();
            map.remove(&user_id.to_string());
            match file_save(&map) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(target: "local_storage", "account values: not removed ({e})");
                    false
                }
            }
        }
        // No "key" attribute: every item this profile holds for the
        // account, not one value of it.
        Store::Keyring => match keyring_remove(attrs(user_id, None)) {
            Ok(()) => true,
            Err(why) => {
                tracing::warn!(target: "local_storage", "account values: not removed ({why})");
                false
            }
        },
    }
}

// The C boundary. native/local_storage.cpp declares these four by name; there is no
// generated binding.

unsafe fn borrow_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller (native/local_storage.cpp) passes a
    // NUL-terminated buffer it owns for the duration of this call.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Returns `0` on an ordinary call, whether or not anything was found;
/// `*found` and `*out_len` carry the actual answer. `-1` means the call
/// itself could not be made (a bad key, a null buffer) rather than
/// anything about whether a value exists.
#[no_mangle]
pub extern "C" fn cordial_local_storage_get(
    user_id: c_longlong,
    key: *const c_char,
    out: *mut c_char,
    out_cap: usize,
    found: *mut c_int,
    out_len: *mut usize,
) -> c_int {
    // SAFETY: `key` is a NUL-terminated C string owned by the caller for
    // the duration of this call; `out`/`found`/`out_len` are live
    // buffers the caller sized and will read back afterwards.
    let Some(key) = (unsafe { borrow_str(key) }) else {
        return -1;
    };
    if out.is_null() || found.is_null() || out_len.is_null() {
        return -1;
    }
    let value = get(user_id, key);
    // SAFETY: pointers were just checked non-null; `out` has `out_cap`
    // bytes per the caller's own contract in local_storage.cpp.
    unsafe {
        match value {
            None => {
                *found = 0;
                *out_len = 0;
            }
            Some(v) => {
                let bytes = v.as_bytes();
                // `>=` rather than `>`: a byte of the cap is reserved for
                // the NUL the C++ side reads the string through.
                if bytes.len() >= out_cap {
                    tracing::warn!(
                        target: "local_storage",
                        "{key}: {} bytes does not fit the platform \
                         buffer; treated as absent rather than truncated",
                        bytes.len()
                    );
                    *found = 0;
                    *out_len = bytes.len();
                } else {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
                    *out.add(bytes.len()) = 0;
                    *found = 1;
                    *out_len = bytes.len();
                }
            }
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn cordial_local_storage_set(
    user_id: c_longlong,
    key: *const c_char,
    value: *const c_char,
    value_len: usize,
) -> c_int {
    // SAFETY: as above; `value` points to `value_len` bytes the caller
    // owns for the duration of this call.
    let Some(key) = (unsafe { borrow_str(key) }) else {
        return -1;
    };
    if value.is_null() {
        return -1;
    }
    // SAFETY: `value` points to `value_len` bytes the caller owns for the
    // duration of this call, per this function's own contract above.
    let bytes = unsafe { std::slice::from_raw_parts(value as *const u8, value_len) };
    let Ok(value) = std::str::from_utf8(bytes) else {
        tracing::warn!(target: "local_storage", "{key}: value is not UTF-8; refused rather than stored");
        return -1;
    };
    if set(user_id, key, value) {
        0
    } else {
        -1
    }
}

#[no_mangle]
pub extern "C" fn cordial_local_storage_delete(user_id: c_longlong, key: *const c_char) -> c_int {
    // SAFETY: `key` is a NUL-terminated C string owned by the caller for
    // the duration of this call, per `borrow_str`'s own contract.
    let Some(key) = (unsafe { borrow_str(key) }) else {
        return -1;
    };
    if delete(user_id, key) {
        0
    } else {
        -1
    }
}

#[no_mangle]
pub extern "C" fn cordial_local_storage_delete_user(user_id: c_longlong) -> c_int {
    if delete_user(user_id) {
        0
    } else {
        -1
    }
}

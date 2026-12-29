//! The store behind native/local_storage.cpp's `PlatformLocalStorageHandler`: the
//! per-user, per-key secure values of `ILocalStorageHandlerCore.setPlatformImpl`
//! (not `RbxStorage` or `LocalStorageManager`). It follows `secrets::active()`,
//! under its own schema.
//!
//! **Key names are logged, stored values and user ids never are.**

use std::collections::HashMap;
use std::ffi::CStr;
use std::io::Write as _;
use std::os::raw::{c_char, c_int, c_longlong};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use cordial_runtime::secrets::{self, Store};

const FILE_NAME: &str = secrets::LOCAL_STORAGE_FILE;

fn profile_dir() -> PathBuf {
    cordial_runtime::profile::active()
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
        Store::Keyring => match secrets::engine_value(&profile_dir(), user_id, key) {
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
        Store::Keyring => match secrets::set_engine_value(&profile_dir(), user_id, key, value) {
            Ok(()) => true,
            Err(why) => {
                tracing::warn!(target: "local_storage", "{key}: not saved ({why})");
                false
            }
        },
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
        Store::Keyring => match secrets::remove_engine_values(&profile_dir(), user_id, Some(key)) {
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
        Store::Keyring => match secrets::remove_engine_values(&profile_dir(), user_id, None) {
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

/// `0` whether or not anything was found (`*found`, `*out_len` answer that); `-1`
/// if the call itself could not be made.
#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub extern "C" fn cordial_local_storage_delete_user(user_id: c_longlong) -> c_int {
    if delete_user(user_id) {
        0
    } else {
        -1
    }
}

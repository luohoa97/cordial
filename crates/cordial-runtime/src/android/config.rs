//! `AConfiguration_*` — the device configuration the engine reads at startup.
//!
//! This is the other half of "Roblox thinks you're mobile". `DeviceStaticParams`
//! (see `native/android_classes.cpp`) is what the engine's own code consults;
//! `AConfiguration` is what the Android framework would have told it. They have
//! to agree, or the engine gets a phone's screen from one and a desktop from the
//! other.
//!
//! The values here decide UI scale. Android picks layouts from screen size in
//! density-independent pixels, and a wrong answer does not fail — it produces a
//! client whose buttons are the wrong size, which is much harder to trace back
//! than a crash.

use cordial_linker_sys::game_activity::host_locale;
use std::ffi::{c_char, c_void};
use std::sync::Mutex;

/// `ACONFIGURATION_SCREENSIZE_*` from `android/configuration.h`.
const SCREENSIZE_XLARGE: i32 = 0x04;
/// `ACONFIGURATION_NAVHIDDEN_*`. A desktop has no hidden nav bar to expose.
const NAVHIDDEN_NO: i32 = 0x1;

#[derive(Clone, Copy)]
struct Config {
    screen_width_dp: i32,
    screen_height_dp: i32,
    screen_size: i32,
    language: [u8; 2],
    country: [u8; 2],
}

impl Default for Config {
    fn default() -> Self {
        let (language, country) = host_locale(None);
        Config {
            // Android's density-independent pixel is 1/160 inch. A 1280x720
            // window on a typical desktop is roughly its own size in dp, because
            // desktop density is close to mdpi — unlike a phone, where the two
            // differ by 2-4x. Reporting the window size directly is therefore
            // both simplest and closest to correct.
            screen_width_dp: 1280,
            screen_height_dp: 720,
            // Anything above 720dp wide is XLARGE to Android. A desktop window is
            // emphatically in that bucket, and it is what makes the client lay
            // itself out as a tablet rather than a phone.
            screen_size: SCREENSIZE_XLARGE,
            language,
            country,
        }
    }
}

static CURRENT: Mutex<Option<Config>> = Mutex::new(None);

/// Adopt the real window size, so `AConfiguration` and the actual surface agree.
pub fn set_screen(width_dp: i32, height_dp: i32) {
    let mut guard = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = guard.get_or_insert_with(Config::default);
    if width_dp > 0 {
        cfg.screen_width_dp = width_dp;
    }
    if height_dp > 0 {
        cfg.screen_height_dp = height_dp;
    }
}

fn current() -> Config {
    CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_default()
}

/// An `AConfiguration*`. The engine allocates one, fills it from the asset
/// manager, reads it, and frees it — so unlike the window there really are
/// several, and each needs its own allocation.
struct Handle {
    config: Config,
}

extern "C" fn config_new() -> *mut c_void {
    super::trace(format_args!("AConfiguration_new"));
    Box::into_raw(Box::new(Handle { config: current() })) as *mut c_void
}

extern "C" fn config_delete(config: *mut c_void) {
    if config.is_null() {
        return;
    }
    // SAFETY: `config` came from config_new and is deleted once, per the API.
    drop(unsafe { Box::from_raw(config as *mut Handle) });
}

/// Android reads the configuration out of the APK's resource table, which
/// encodes what the app supports. Cordial's answer does not depend on the APK —
/// the screen is the screen — so this refreshes from the live values instead.
extern "C" fn config_from_asset_manager(config: *mut c_void, _assets: *mut c_void) {
    super::trace(format_args!("AConfiguration_fromAssetManager"));
    if config.is_null() {
        return;
    }
    // SAFETY: `config` came from config_new.
    let h = unsafe { &mut *(config as *mut Handle) };
    h.config = current();
}

/// `AConfiguration_getLanguage` and `getCountry` write two characters into a
/// caller-supplied buffer. They are *not* NUL-terminated — the API specifies
/// exactly two bytes, and writing a third would overrun a `char[2]`.
extern "C" fn config_get_language(config: *mut c_void, out: *mut c_char) {
    if config.is_null() || out.is_null() {
        return;
    }
    // SAFETY: `config` came from config_new; `out` is the two-byte buffer the
    // API requires.
    unsafe {
        let h = &*(config as *const Handle);
        super::trace(format_args!("AConfiguration_getLanguage -> {}", h.config.language.escape_ascii()));
        *out = h.config.language[0] as c_char;
        *out.add(1) = h.config.language[1] as c_char;
    }
}

extern "C" fn config_get_country(config: *mut c_void, out: *mut c_char) {
    if config.is_null() || out.is_null() {
        return;
    }
    // SAFETY: as above.
    unsafe {
        let h = &*(config as *const Handle);
        super::trace(format_args!("AConfiguration_getCountry -> {}", h.config.country.escape_ascii()));
        *out = h.config.country[0] as c_char;
        *out.add(1) = h.config.country[1] as c_char;
    }
}

macro_rules! getter {
    ($name:ident, $field:ident) => {
        extern "C" fn $name(config: *mut c_void) -> i32 {
            if config.is_null() {
                return 0;
            }
            // SAFETY: `config` came from config_new and has not been deleted.
            unsafe { (*(config as *const Handle)).config.$field }
        }
    };
}

getter!(config_get_screen_width_dp, screen_width_dp);
getter!(config_get_screen_height_dp, screen_height_dp);
getter!(config_get_screen_size, screen_size);

extern "C" fn config_get_nav_hidden(_config: *mut c_void) -> i32 {
    NAVHIDDEN_NO
}

pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    vec![
        f!("AConfiguration_new", config_new),
        f!("AConfiguration_delete", config_delete),
        f!("AConfiguration_fromAssetManager", config_from_asset_manager),
        f!("AConfiguration_getLanguage", config_get_language),
        f!("AConfiguration_getCountry", config_get_country),
        f!("AConfiguration_getScreenWidthDp", config_get_screen_width_dp),
        f!("AConfiguration_getScreenHeightDp", config_get_screen_height_dp),
        f!("AConfiguration_getScreenSize", config_get_screen_size),
        f!("AConfiguration_getNavHidden", config_get_nav_hidden),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parser is `native/host_locale.h`, which all four routes share.
    #[test]
    fn locale_splits_into_language_and_country() {
        for (name, language, country) in [
            (c"en_CA.UTF-8", b"en", b"CA"),
            (c"pt-br", b"pt", b"BR"),
            (c"sr_RS@latin", b"sr", b"RS"),
            (c"eo.UTF-8", b"eo", b"\0\0"),
            (c"fil_PH", b"\0\0", b"PH"),
            (c"en_", b"en", b"\0\0"),
            (c"C.UTF-8", b"en", b"US"),
            (c"POSIX", b"en", b"US"),
            (c"", b"en", b"US"),
        ] {
            assert_eq!(host_locale(Some(name)), (*language, *country), "{name:?}");
        }
    }

    #[test]
    fn language_write_is_exactly_two_bytes() {
        // The API hands over a char[2]. A third byte would overrun the caller's
        // buffer, so the guard byte must survive.
        let config = config_new();
        let mut buf = [0x7Fu8 as c_char; 3];
        config_get_language(config, buf.as_mut_ptr());
        assert_ne!(buf[0], 0x7F);
        assert_ne!(buf[1], 0x7F);
        assert_eq!(buf[2], 0x7F, "wrote past the two bytes the API specifies");
        config_delete(config);
    }

    #[test]
    fn screen_is_reported_as_a_large_screen() {
        set_screen(1280, 720);
        let config = config_new();
        assert_eq!(config_get_screen_width_dp(config), 1280);
        assert_eq!(config_get_screen_height_dp(config), 720);
        assert_eq!(
            config_get_screen_size(config),
            SCREENSIZE_XLARGE,
            "a desktop window must not lay out as a phone"
        );
        config_delete(config);
    }
}

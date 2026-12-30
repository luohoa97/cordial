use super::*;

/// `NativeGLInterface.nativePassCurrentDisplayRefreshRate(F)V`.
///
/// Which rate to send when a window is on two outputs at once is decided in
/// `cordial_runtime::refresh`, not here.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_current_refresh_rate(native: *mut c_void, hz: f32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; the buffer outlives the call.
    let rc = unsafe { cordial_pass_current_refresh_rate(native, hz, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativePassSupportedRefreshRates([F)V`.
///
/// An empty slice is refused: telling a renderer the display supports no rate
/// is worse than saying nothing.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_supported_refresh_rates(native: *mut c_void, rates: &[f32]) -> Result<(), String> {
    if rates.is_empty() {
        return Err("no plausible refresh rates to report".into());
    }
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `rates` and the error
    // buffer both outlive the call.
    let rc = unsafe {
        cordial_pass_supported_refresh_rates(
            native,
            rates.as_ptr(),
            rates.len(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.reportBatteryStateChanged(II)V`. `status` and
/// `plugged` are Android's own `BatteryManager` raw values — see
/// `crates/cordial-runtime/src/battery.rs` for where they came from.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn report_battery_state_changed(native: *mut c_void, status: i32, plugged: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; the buffer outlives the call.
    let rc = unsafe {
        cordial_report_battery_state_changed(native, status, plugged, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A battery reading, one `Option` per field. `None` means sysfs did not answer,
/// so the Java field is left null rather than sent as a guessed zero. Copied
/// from `cordial_runtime::battery::Reading`, which this crate cannot depend on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatteryStatusFields {
    pub present: Option<bool>,
    pub percentage: Option<i32>,
    pub status: Option<i32>,
    pub health: Option<i32>,
    pub voltage_mv: Option<i32>,
    pub current_now_ua: Option<i32>,
    pub current_avg_ua: Option<i32>,
    pub charge_counter_uah: Option<i32>,
    pub power_now_uw: Option<i32>,
    pub technology: Option<String>,
    pub temperature_c: Option<f32>,
    pub plugged: Option<i32>,
}

/// Mirrors `struct CordialBatteryStatus` in `native/battery.cpp` field for field.
/// [`BatteryStatusFields`] is the public shape.
#[repr(C)]
pub(super) struct CordialBatteryStatus {
    has_present: i32,
    present: i32,
    has_percentage: i32,
    percentage: i32,
    has_status: i32,
    status: i32,
    has_health: i32,
    health: i32,
    has_voltage_mv: i32,
    voltage_mv: i32,
    has_current_now_ua: i32,
    current_now_ua: i32,
    has_current_avg_ua: i32,
    current_avg_ua: i32,
    has_charge_counter_uah: i32,
    charge_counter_uah: i32,
    has_power_now_uw: i32,
    power_now_uw: i32,
    has_technology: i32,
    technology: *const c_char,
    has_temperature_c: i32,
    temperature_c: f32,
    has_plugged: i32,
    plugged: i32,
}

impl Default for CordialBatteryStatus {
    fn default() -> Self {
        // Every `has_*` flag starts clear, so an untouched struct reaches the
        // engine as an all-null `BatteryStatus`.
        // SAFETY: integers, floats and raw pointers, for which all zeros is a valid
        // value.
        unsafe { std::mem::zeroed() }
    }
}

/// `NativeGLInterface.reportBatteryStatus(Lcom/roblox/engine/jni/model/BatteryStatus;)V`.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn report_battery_status(native: *mut c_void, status: &BatteryStatusFields) -> Result<(), String> {
    let technology_c;
    let mut raw = CordialBatteryStatus::default();
    if let Some(v) = status.present {
        raw.has_present = 1;
        raw.present = v as i32;
    }
    if let Some(v) = status.percentage {
        raw.has_percentage = 1;
        raw.percentage = v;
    }
    if let Some(v) = status.status {
        raw.has_status = 1;
        raw.status = v;
    }
    if let Some(v) = status.health {
        raw.has_health = 1;
        raw.health = v;
    }
    if let Some(v) = status.voltage_mv {
        raw.has_voltage_mv = 1;
        raw.voltage_mv = v;
    }
    if let Some(v) = status.current_now_ua {
        raw.has_current_now_ua = 1;
        raw.current_now_ua = v;
    }
    if let Some(v) = status.current_avg_ua {
        raw.has_current_avg_ua = 1;
        raw.current_avg_ua = v;
    }
    if let Some(v) = status.charge_counter_uah {
        raw.has_charge_counter_uah = 1;
        raw.charge_counter_uah = v;
    }
    if let Some(v) = status.power_now_uw {
        raw.has_power_now_uw = 1;
        raw.power_now_uw = v;
    }
    if let Some(t) = &status.technology {
        technology_c = CString::new(t.as_str()).map_err(|e| e.to_string())?;
        raw.has_technology = 1;
        raw.technology = technology_c.as_ptr();
    }
    if let Some(v) = status.temperature_c {
        raw.has_temperature_c = 1;
        raw.temperature_c = v;
    }
    if let Some(v) = status.plugged {
        raw.has_plugged = 1;
        raw.plugged = v;
    }

    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `raw` and the `CString`
    // backing `raw.technology` both outlive this call.
    let rc = unsafe {
        cordial_report_battery_status(
            native,
            &raw as *const CordialBatteryStatus,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeSettingsInterface.nativeSetDeviceInfo(DeviceParams)`.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn set_device_info(native: *mut c_void, width: i32, height: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` outlives the call.
    let rc = unsafe { cordial_set_device_info(native, width, height, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// The desktop's dark/light preference, as Android's `uiMode` night field.
/// Above zero reports night mode; -1 means nobody said (a runtime started
/// without the shell) and reports "night: no".
pub fn set_ui_mode_night(night: i32) {
    // SAFETY: stores an int into an atomic on the C++ side; no ownership.
    unsafe { cordial_set_ui_mode_night(night as c_int) }
}

/// The host's language and country, two letters each and zeros for "not set".
/// `name` parses that locale name instead.
pub fn host_locale(name: Option<&std::ffi::CStr>) -> ([u8; 2], [u8; 2]) {
    let (mut language, mut country) = ([0; 2], [0; 2]);
    // SAFETY: the name is null or NUL-terminated and only read, and each
    // buffer is the two bytes the C side writes.
    unsafe {
        cordial_host_locale(
            name.map_or(std::ptr::null(), std::ffi::CStr::as_ptr),
            language.as_mut_ptr(),
            country.as_mut_ptr(),
        )
    }
    (language, country)
}

/// The screen size that `DisplayMetrics`, the User-Agent and `AConfiguration`
/// report (1280x720 if never called). The engine reads `DisplayMetrics` once,
/// inside `initializeNativeCode`, so call it before that.
pub fn set_display_size(width: i32, height: i32) {
    // SAFETY: writes two ints behind a mutex-free but single-threaded
    // startup path, the same one `set_init_params` already runs on.
    unsafe { cordial_set_display_size(width as c_int, height as c_int) }
}

/// Physical pixels per density-independent pixel, for
/// `DisplayMetrics.density`. Must be set before `initializeNativeCode`,
/// which is the one time the engine reads it.
pub fn set_display_scale(scale: f32) {
    // SAFETY: writes one float on the same single-threaded startup path as
    // `set_display_size`.
    unsafe { cordial_set_display_scale(scale) }
}

/// The display's physical size in millimetres, for
/// `DeviceUtils.getScreenPhysicalSizeInMillimeters`. Zero means "not known",
/// which the engine handles, so passing it is correct.
pub fn set_display_physical_mm(width_mm: i32, height_mm: i32) {
    // SAFETY: two ints into a setter that only stores them.
    unsafe { cordial_set_display_physical_mm(width_mm as c_int, height_mm as c_int) }
}

/// Tell `PlatformParams`/`Configuration` whether this host has a touchscreen.
/// Call before the engine initialises: nothing on the C side reads it later.
/// `android::input::report_touchscreen` is the only caller and owns the policy.
pub fn set_touchscreen_present(present: bool) {
    // SAFETY: a plain store into a C++ `std::atomic<int>`; no pointers, no
    // allocation, and safe to call from any thread at any time.
    unsafe { cordial_set_touchscreen_present(if present { 1 } else { 0 }) }
}

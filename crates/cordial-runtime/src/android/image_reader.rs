//! `AImageReader_*`, `AImage_*` and `AHardwareBuffer_acquire/release`, the NDK
//! surface a hardware video decoder renders into. INFERRED from the names that
//! the consumer is video playback; no run has reached a call.
//!
//! Cordial has no `AImageReader` to give, so the constructor returns
//! `AMEDIA_ERROR_UNSUPPORTED` with a null out-pointer. A generated stub would
//! return zero, which is `AMEDIA_OK`, and the engine would use an uninitialised
//! pointer. The other entry points reject whatever they are given as invalid,
//! since no object is ever handed out.

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ffi_util::{borrow_request, lossy_or_null, store_out};

/// `media_status_t` values from `media/NdkMediaError.h`.
const AMEDIA_ERROR_BASE: i32 = -10000;
const AMEDIA_ERROR_UNSUPPORTED: i32 = AMEDIA_ERROR_BASE - 2;
const AMEDIA_ERROR_INVALID_OBJECT: i32 = AMEDIA_ERROR_BASE - 3;

static REPORTED: AtomicBool = AtomicBool::new(false);

/// Answer `status` with a null object, so a caller that ignores the status has
/// nothing uninitialised to use.
fn refuse(out: *mut *mut c_void, status: i32) -> i32 {
    // SAFETY: `out` is null or a writable out-pointer, per the NDK contract.
    unsafe { store_out(out, std::ptr::null_mut()) };
    status
}

extern "C" fn reader_new_with_usage(
    width: i32,
    height: i32,
    format: i32,
    usage: u64,
    max_images: i32,
    reader: *mut *mut c_void,
) -> i32 {
    if !REPORTED.swap(true, Ordering::Relaxed) {
        // Under `graphics`, which log reports have (ADR-101).
        tracing::warn!(
            target: "graphics",
            "AImageReader_newWithUsage({width}x{height}, format {format:#x}, usage {usage:#x}, \
             {max_images} images) refused with AMEDIA_ERROR_UNSUPPORTED: Cordial has no image reader"
        );
    }
    refuse(reader, AMEDIA_ERROR_UNSUPPORTED)
}

extern "C" fn reader_delete(_reader: *mut c_void) {}

extern "C" fn reader_get_window(_reader: *mut c_void, window: *mut *mut c_void) -> i32 {
    refuse(window, AMEDIA_ERROR_INVALID_OBJECT)
}

extern "C" fn reader_acquire_next_image(_reader: *mut c_void, image: *mut *mut c_void) -> i32 {
    refuse(image, AMEDIA_ERROR_INVALID_OBJECT)
}

extern "C" fn image_delete(_image: *mut c_void) {}

extern "C" fn image_get_hardware_buffer(_image: *const c_void, buffer: *mut *mut c_void) -> i32 {
    refuse(buffer, AMEDIA_ERROR_INVALID_OBJECT)
}

extern "C" fn image_get_timestamp(_image: *const c_void, _timestamp: *mut i64) -> i32 {
    AMEDIA_ERROR_INVALID_OBJECT
}

/// Reference counting on a buffer that can only have come from an `AImage`,
/// which this file never produces. Nothing to count.
extern "C" fn hardware_buffer_acquire(_buffer: *mut c_void) {}
extern "C" fn hardware_buffer_release(_buffer: *mut c_void) {}

/// Cordial has no codec, so null is the honest answer. It is named here because
/// without the symbol `dlopen` stops before any engine code runs (Roblox
/// 2.748.0.1527).
extern "C" fn codec_create_by_name(name: *const c_char) -> *mut c_void {
    // SAFETY: the NDK contract is a NUL-terminated string.
    let name = unsafe { borrow_request(name) };
    if name.is_some() && !CODEC_REPORTED.swap(true, Ordering::Relaxed) {
        let name = lossy_or_null(name);
        tracing::warn!(target: "media", "AMediaCodec_createCodecByName({name}) returned null: Cordial has no media codec");
        // Without Roblox's name for it, for log reports (ADR-101).
        tracing::warn!(target: "graphics", "Roblox asked for a media codec, and Cordial has none");
    }
    std::ptr::null_mut()
}

static CODEC_REPORTED: AtomicBool = AtomicBool::new(false);

pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    vec![
        f!("AImageReader_newWithUsage", reader_new_with_usage),
        f!("AImageReader_delete", reader_delete),
        f!("AImageReader_getWindow", reader_get_window),
        f!("AImageReader_acquireNextImage", reader_acquire_next_image),
        f!("AImage_delete", image_delete),
        f!("AImage_getHardwareBuffer", image_get_hardware_buffer),
        f!("AImage_getTimestamp", image_get_timestamp),
        f!("AHardwareBuffer_acquire", hardware_buffer_acquire),
        f!("AHardwareBuffer_release", hardware_buffer_release),
        f!("AMediaCodec_createCodecByName", codec_create_by_name),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructor_refuses_and_nulls_the_out_pointer() {
        let mut reader = std::ptr::dangling_mut::<c_void>();
        let rc = reader_new_with_usage(640, 360, 0x22, 0x100, 2, &mut reader);
        assert_eq!(rc, AMEDIA_ERROR_UNSUPPORTED);
        assert!(reader.is_null());
    }

    #[test]
    fn every_getter_refuses_and_nulls_its_out_pointer() {
        let object = std::ptr::null_mut::<c_void>();
        extern "C" fn hardware_buffer(image: *mut c_void, out: *mut *mut c_void) -> i32 {
            image_get_hardware_buffer(image, out)
        }
        for get in [reader_get_window, reader_acquire_next_image, hardware_buffer] {
            let mut out = std::ptr::dangling_mut::<c_void>();
            assert_eq!(get(object, &mut out), AMEDIA_ERROR_INVALID_OBJECT);
            assert!(out.is_null());
            assert_eq!(get(object, std::ptr::null_mut()), AMEDIA_ERROR_INVALID_OBJECT);
        }
        assert!(codec_create_by_name(std::ptr::null()).is_null());
        assert!(codec_create_by_name(c"OMX.x".as_ptr()).is_null());
    }

    #[test]
    fn every_import_is_answered() {
        let names: Vec<_> = overrides().into_iter().map(|(n, _)| n).collect();
        for want in [
            "AHardwareBuffer_acquire",
            "AHardwareBuffer_release",
            "AImageReader_acquireNextImage",
            "AImageReader_delete",
            "AImageReader_getWindow",
            "AImageReader_newWithUsage",
            "AImage_delete",
            "AImage_getHardwareBuffer",
            "AImage_getTimestamp",
            "AMediaCodec_createCodecByName",
        ] {
            assert!(names.contains(&want), "{want} is not answered");
        }
    }
}

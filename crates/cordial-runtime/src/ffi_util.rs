//! Shared marshalling for the message-bus request/response shape and the other
//! raw-pointer touches. Under ADR-036 this crate is the ABI edge, and each such
//! operation lives here once; the tracking issue linked from ADR-036 says which
//! `extern "C"` functions remain.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};

// SAFETY: glibc's own prototype. No arguments, no failure, no memory touched,
// so there is nothing for a caller to get wrong.
unsafe extern "C" {
    /// The kernel's id for the calling thread.
    pub(crate) safe fn gettid() -> c_int;
}

/// Borrow a request string from across the ABI edge, or `None` for null, which
/// callers treat as "answer nothing".
///
/// # Safety
/// `ptr`, if not null, must point to a NUL-terminated byte sequence valid for
/// reads for the duration of this call.
pub(crate) unsafe fn borrow_request<'a>(ptr: *const c_char) -> Option<&'a CStr> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null per the check above; the NUL-termination and lifetime
    // half of the contract is this function's own, stated in its doc comment.
    Some(unsafe { CStr::from_ptr(ptr) })
}

/// Copy NUL-terminated `bytes` into `out`. `false` if `out` is null or too small:
/// never a truncated response, which the far side could not detect.
pub(crate) fn write_response(bytes: &[u8], out: *mut c_char, out_len: usize) -> bool {
    if out.is_null() || out_len == 0 || bytes.len() > out_len {
        return false;
    }
    // SAFETY: `out` is non-null and `out_len` is at least `bytes.len()`,
    // checked immediately above; `bytes` is a Rust-owned slice the caller
    // holds no pointer into, so the two regions cannot overlap.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, out, bytes.len()) };
    true
}

// ------------------------------------------------------------ opaque handles
//
// Native APIs that hand the engine an opaque pointer (`AAsset*`, `AAssetDir*`)
// which is a `Box<T>` of ours, and take it back. The casts back are here once,
// each with its `# Safety` contract.

/// Move `value` to the heap and give the engine its address.
pub(crate) fn into_handle<T>(value: T) -> *mut c_void {
    Box::into_raw(Box::new(value)) as *mut c_void
}

/// Borrow the value behind a handle, or `None` for null.
///
/// # Safety
/// `handle`, if not null, must have come from [`into_handle::<T>`] with this
/// same `T` and not yet gone through [`drop_handle`], and nothing else may be
/// using it mutably for the length of the borrow.
pub(crate) unsafe fn handle_ref<'a, T>(handle: *mut c_void) -> Option<&'a T> {
    // SAFETY: the contract above is the caller's; `as_ref` supplies the null check.
    unsafe { (handle as *const T).as_ref() }
}

/// As [`handle_ref`], mutably.
///
/// # Safety
/// As [`handle_ref`], and no other borrow of the handle may be live.
pub(crate) unsafe fn handle_mut<'a, T>(handle: *mut c_void) -> Option<&'a mut T> {
    // SAFETY: as above.
    unsafe { (handle as *mut T).as_mut() }
}

/// Take a handle back and drop what it holds. Null is nothing to free.
///
/// # Safety
/// As [`handle_ref`], and the handle must not be used again afterwards: the
/// engine calls each `close` once, per the API's own contract.
pub(crate) unsafe fn drop_handle<T>(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: non-null, and from `into_handle::<T>` per the contract.
        drop(unsafe { Box::from_raw(handle as *mut T) });
    }
}

/// Borrow storage the *caller* allocated as an overlay type of ours
/// (`bionic/pthread.rs` lays its types over the engine's `pthread_cond_t` and
/// `sem_t`). Shared only: other threads are locking it.
///
/// # Safety
/// `ptr`, if not null, must point at storage at least `size_of::<T>()` bytes
/// long, aligned for `T`, that stays valid for the borrow, and every field of
/// `T` must tolerate concurrent access through a shared reference.
pub(crate) unsafe fn overlay_ref<'a, T>(ptr: *const c_void) -> Option<&'a T> {
    // SAFETY: the contract above is the caller's; `as_ref` supplies the null check.
    unsafe { (ptr as *const T).as_ref() }
}

/// A C string for a diagnostic, or `"(null)"`.
pub(crate) fn lossy_or_null(c: Option<&CStr>) -> String {
    c.map_or_else(|| "(null)".into(), |c| c.to_string_lossy().into_owned())
}

/// Write `value` through an out-parameter the caller may have passed as null.
/// Returns whether anything was written.
///
/// # Safety
/// `out`, if not null, must be valid for a write of one `T`.
pub(crate) unsafe fn store_out<T>(out: *mut T, value: T) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: non-null per the check above; validity is the caller's contract.
    unsafe { out.write(value) };
    true
}

// ------------------------------------------------------- host entry points
//
// Host library and driver addresses are cast to function pointers here; each
// signature stays with its caller, hence `unsafe`.

/// An address a loader answered with, as the function pointer type `F`, or
/// `None` for null.
///
/// Functions only. A data symbol's address already is the pointer wanted, so it
/// takes a plain cast ([`HostLibrary::data`]).
///
/// # Safety
/// `address`, if not null, must be a function whose C signature is `F`.
pub(crate) unsafe fn fn_from_address<F: Copy>(address: *const c_void) -> Option<F> {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*const c_void>(), "not a function pointer type");
    if address.is_null() {
        return None;
    }
    // SAFETY: the size is checked above and the address is not null; that it is
    // a function of signature `F` is the caller's contract.
    Some(unsafe { std::mem::transmute_copy::<*const c_void, F>(&address) })
}

/// Where an interposed function finds the host's own to forward to. Empty until
/// the engine has asked for the function by name.
pub(crate) struct HostFn<F>(AtomicUsize, PhantomData<F>);

impl<F: Copy> HostFn<F> {
    pub(crate) const fn new() -> Self {
        HostFn(AtomicUsize::new(0), PhantomData)
    }

    /// # Safety
    /// `address`, if not null, must be a function whose C signature is `F`.
    pub(crate) unsafe fn set(&self, address: *const c_void) {
        self.0.store(address as usize, Ordering::Relaxed);
    }

    /// Keep `host`, and answer with `ours` to be called in its place.
    ///
    /// # Safety
    /// As [`HostFn::set`], and `ours` must have the signature `F` too.
    pub(crate) unsafe fn hook(&self, host: *const c_void, ours: *const ()) -> *mut c_void {
        // SAFETY: the caller's contract.
        unsafe { self.set(host) };
        ours as *mut c_void
    }

    pub(crate) fn get(&self) -> Option<F> {
        // SAFETY: only `set` writes the address, and its caller vouched for it.
        unsafe { fn_from_address(self.0.load(Ordering::Relaxed) as *const c_void) }
    }
}

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
const RTLD_NOW: c_int = 2;

/// A `dlopen`ed host library to fill a table of entry points from. Never
/// closed, so what comes out of it stays valid for the life of the process.
pub(crate) struct HostLibrary {
    handle: *mut c_void,
    soname: &'static CStr,
}

impl HostLibrary {
    /// # Safety
    /// Loading a library runs its constructors, so `soname` must be one that is
    /// sound to load into this process.
    pub(crate) unsafe fn open(soname: &'static CStr) -> Result<Self, String> {
        // SAFETY: a NUL-terminated name; the rest is the caller's contract.
        let handle = unsafe { dlopen(soname.as_ptr(), RTLD_NOW) };
        if handle.is_null() {
            return Err(format!("{} is not available", soname.to_string_lossy()));
        }
        Ok(HostLibrary { handle, soname })
    }

    fn address(&self, name: &CStr) -> *mut c_void {
        // SAFETY: a handle `open` got and nothing closes, and a NUL-terminated name.
        unsafe { dlsym(self.handle, name.as_ptr()) }
    }

    /// "libX11 has no XFlush": the soname without its `.so` suffix.
    fn missing(&self, name: &CStr) -> String {
        let soname = self.soname.to_string_lossy();
        let library = soname.split(".so").next().unwrap_or_default();
        format!("{library} has no {}", name.to_string_lossy())
    }

    /// The exported function `name`.
    ///
    /// # Safety
    /// `F` must be the C signature of that export.
    pub(crate) unsafe fn function<F: Copy>(&self, name: &CStr) -> Result<F, String> {
        // SAFETY: the address is this library's export of `name`; its type is
        // the caller's contract.
        unsafe { fn_from_address(self.address(name)) }.ok_or_else(|| self.missing(name))
    }

    /// The address of the exported object `name`, such as a `wl_interface`.
    pub(crate) fn data<T>(&self, name: &CStr) -> Result<*const T, String> {
        let p = self.address(name);
        if p.is_null() {
            return Err(self.missing(name));
        }
        Ok(p as *const T)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn a_null_request_borrows_nothing() {
        // SAFETY: null is exactly the case under test; the function's own
        // null check runs before any dereference.
        assert!(unsafe { borrow_request(std::ptr::null()) }.is_none());
    }

    #[test]
    fn a_real_request_borrows_its_bytes() {
        let c = CString::new("hello").unwrap();
        // SAFETY: `c` outlives this call and is a valid NUL-terminated string.
        let borrowed = unsafe { borrow_request(c.as_ptr()) };
        assert_eq!(borrowed.map(CStr::to_bytes), Some(b"hello".as_slice()));
    }

    #[test]
    fn a_response_that_fits_is_copied() {
        let body = CString::new("ok").unwrap();
        let bytes = body.as_bytes_with_nul();
        let mut out = vec![0u8; bytes.len()];
        assert!(write_response(bytes, out.as_mut_ptr() as *mut c_char, out.len()));
        assert_eq!(out, bytes);
    }

    #[test]
    fn a_response_too_large_for_the_buffer_is_refused_not_truncated() {
        let body = CString::new("this will not fit").unwrap();
        let bytes = body.as_bytes_with_nul();
        let mut out = vec![0u8; 4];
        assert!(!write_response(bytes, out.as_mut_ptr() as *mut c_char, out.len()));
        // Refused, so untouched — a truncated write would be a response the
        // far side has no way to tell apart from a real, short answer.
        assert_eq!(out, vec![0u8; 4]);
    }

    #[test]
    fn no_room_is_no_room_however_it_is_spelled() {
        let bytes = b"x\0";
        assert!(!write_response(bytes, std::ptr::null_mut(), 8));
        let mut out = vec![0u8; 8];
        assert!(!write_response(bytes, out.as_mut_ptr() as *mut c_char, 0));
    }

    #[test]
    fn a_host_function_is_called_through_its_slot_and_null_empties_it() {
        extern "C" fn twice(n: i32) -> i32 {
            n * 2
        }
        static SLOT: HostFn<extern "C" fn(i32) -> i32> = HostFn::new();
        assert!(SLOT.get().is_none());
        // SAFETY: `twice` has the slot's signature, and null is always allowed.
        unsafe { SLOT.set(twice as *const c_void) };
        assert_eq!(SLOT.get().map(|f| f(21)), Some(42));
        // SAFETY: as above.
        unsafe { SLOT.set(std::ptr::null()) };
        assert!(SLOT.get().is_none());
    }

    #[test]
    fn a_handle_round_trips_and_null_is_nothing() {
        let h = into_handle(String::from("asset"));
        // SAFETY: `h` is a live handle to a `String` and nothing else borrows it.
        unsafe {
            assert_eq!(handle_ref::<String>(h).map(String::as_str), Some("asset"));
            handle_mut::<String>(h).unwrap().push('!');
            assert_eq!(handle_ref::<String>(h).map(String::as_str), Some("asset!"));
            drop_handle::<String>(h);
            assert!(handle_ref::<String>(std::ptr::null_mut()).is_none());
            assert!(handle_mut::<String>(std::ptr::null_mut()).is_none());
            drop_handle::<String>(std::ptr::null_mut());
        }
    }

    #[test]
    fn dropping_a_handle_runs_the_destructor_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct Counted;
        impl Drop for Counted {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }
        let h = into_handle(Counted);
        // SAFETY: a live handle to a `Counted`, freed exactly once.
        unsafe { drop_handle::<Counted>(h) };
        assert_eq!(DROPS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_overlay_borrows_caller_storage_and_null_is_nothing() {
        use std::sync::atomic::{AtomicU32, Ordering};
        // Two words of caller-owned storage, viewed as the atomic they hold.
        let storage = [AtomicU32::new(7), AtomicU32::new(0)];
        let p = storage.as_ptr() as *const c_void;
        // SAFETY: `p` is live, aligned for `AtomicU32`, and atomics tolerate sharing.
        let first = unsafe { overlay_ref::<AtomicU32>(p) }.expect("non-null borrows");
        assert_eq!(first.load(Ordering::SeqCst), 7);
        first.store(9, Ordering::SeqCst);
        assert_eq!(storage[0].load(Ordering::SeqCst), 9, "the borrow is the storage, not a copy");
        // SAFETY: null is the case under test; the helper checks before it looks.
        assert!(unsafe { overlay_ref::<AtomicU32>(std::ptr::null()) }.is_none());
    }

    #[test]
    fn a_null_diagnostic_string_prints_as_null_and_a_bad_one_does_not_panic() {
        assert_eq!(lossy_or_null(None), "(null)");
        assert_eq!(lossy_or_null(Some(c"plain")), "plain");
        // Not UTF-8: the lossy conversion is the reason this is a `String`.
        let bytes = CString::new(vec![b'a', 0xff, b'b']).unwrap();
        assert_eq!(lossy_or_null(Some(bytes.as_c_str())), "a\u{fffd}b");
    }

    #[test]
    fn an_out_parameter_may_be_null() {
        let mut v = 0i64;
        // SAFETY: `&mut v` is valid for a write; null is the case under test.
        unsafe {
            assert!(store_out(&mut v, 7));
            assert!(!store_out(std::ptr::null_mut::<i64>(), 9));
        }
        assert_eq!(v, 7);
    }

    /// The messages callers report, and the null checks behind them.
    #[test]
    fn host_library_names_what_is_missing() {
        // SAFETY: libc is already loaded, so nothing new runs.
        let libc = unsafe { HostLibrary::open(c"libc.so.6") }.unwrap();
        // SAFETY: `pid_t getpid(void)`.
        let getpid: unsafe extern "C" fn() -> c_int = unsafe { libc.function(c"getpid") }.unwrap();
        // SAFETY: no arguments and no preconditions.
        assert_eq!(unsafe { getpid() } as u32, std::process::id());
        assert_eq!(libc.data::<u8>(c"no_such_symbol"), Err("libc has no no_such_symbol".into()));
        // SAFETY: the file does not exist, so nothing is loaded.
        let absent = unsafe { HostLibrary::open(c"libnot-there.so.0") };
        assert_eq!(absent.err(), Some("libnot-there.so.0 is not available".into()));
        // SAFETY: null is never treated as a function.
        assert!(unsafe { fn_from_address::<unsafe extern "C" fn()>(std::ptr::null()) }.is_none());
    }
}

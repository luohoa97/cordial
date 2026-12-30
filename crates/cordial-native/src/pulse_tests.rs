use std::ffi::{c_char, c_int, c_void, CStr, CString};

#[repr(C)]
struct Symbol {
    name: *const c_char,
    address: *mut c_void,
}

unsafe extern "C" {
    fn cordial_aaudio_symbols(count: *mut usize) -> *const Symbol;
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// Enough of `libpulse` to open a playback stream: every context is ready
/// (4), every stream is ready (2), and the requested `tlength` is kept.
const STUB: &str = "
    static int h; static unsigned asked;
    unsigned stub_tlength(void) { return asked; }
    #define P(n) void* n(void) { return &h; }
    #define Z(n) int n(void) { return 0; }
    P(pa_threaded_mainloop_new) P(pa_threaded_mainloop_get_api) P(pa_context_new) P(pa_stream_new)
    Z(pa_threaded_mainloop_free) Z(pa_threaded_mainloop_start) Z(pa_threaded_mainloop_stop)
    Z(pa_threaded_mainloop_lock) Z(pa_threaded_mainloop_unlock) Z(pa_threaded_mainloop_wait)
    Z(pa_threaded_mainloop_signal) Z(pa_context_unref) Z(pa_context_connect) Z(pa_context_disconnect)
    Z(pa_context_set_state_callback) Z(pa_stream_unref) Z(pa_stream_disconnect)
    Z(pa_stream_set_state_callback) Z(pa_stream_set_write_callback) Z(pa_stream_begin_write)
    Z(pa_stream_cancel_write) Z(pa_stream_write) Z(pa_stream_get_sample_spec) Z(pa_stream_get_buffer_attr)
    int pa_context_get_state(void) { return 4; }
    int pa_stream_get_state(void) { return 2; }
    int pa_stream_connect_playback(void* s, const char* dev, const unsigned* attr) {
        asked = attr ? attr[1] : 0xffffffffu;
        return 0;
    }
";

/// With no buffer attributes the server picks the target, up to two seconds,
/// and every sound in the game is late by it.
#[test]
fn a_playback_stream_asks_for_a_short_buffer() {
    if !std::path::Path::new("/usr/include/pulse/pulseaudio.h").exists() {
        println!("skipping: built without the PulseAudio headers, so without the backend");
        return;
    }
    let dir = std::env::temp_dir().join(format!("cordial-pulse-stub-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (source, library) = (dir.join("stub.c"), dir.join("libpulse.so.0"));
    std::fs::write(&source, STUB).unwrap();
    let built = std::process::Command::new("clang")
        .args(["-shared", "-fPIC", "-Wl,-soname,libpulse.so.0", "-o"])
        .args([&library, &source])
        .status()
        .unwrap();
    assert!(built.success());
    let path = CString::new(library.to_str().unwrap()).unwrap();
    // Loaded first, so the backend's `dlopen` of the soname finds this one
    // and no sound server is ever contacted. `RTLD_NOW | RTLD_GLOBAL`.
    // SAFETY: a NUL-terminated path to the library built above.
    let stub = unsafe { dlopen(path.as_ptr(), 2 | 0x100) };
    assert!(!stub.is_null());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_AUDIO_HOST", "pulse") };

    let mut count = 0;
    // SAFETY: the shim returns its static table and writes its length.
    let table = unsafe { std::slice::from_raw_parts(cordial_aaudio_symbols(&mut count), count) };
    let symbol = |name: &str| {
        // SAFETY: every entry's name is a static NUL-terminated string.
        table.iter().find(|s| unsafe { CStr::from_ptr(s.name) }.to_str() == Ok(name)).unwrap().address
    };
    type Make = unsafe extern "C" fn(*mut *mut c_void) -> i32;
    type Open = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
    type Free = unsafe extern "C" fn(*mut c_void) -> i32;
    let (mut builder, mut stream) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: the signatures are AAudio's, and each handle is the one the
    // call before it returned.
    unsafe {
        std::mem::transmute::<*mut c_void, Make>(symbol("AAudio_createStreamBuilder"))(&mut builder);
        let open = std::mem::transmute::<*mut c_void, Open>(symbol("AAudioStreamBuilder_openStream"));
        assert_eq!(open(builder, &mut stream), 0, "the stream did not open");
        check_wait_for_state_change(stream, symbol);
        std::mem::transmute::<*mut c_void, Free>(symbol("AAudioStream_close"))(stream);
        std::mem::transmute::<*mut c_void, Free>(symbol("AAudioStreamBuilder_delete"))(builder);
    }
    // SAFETY: `stub_tlength` is defined in the stub as `unsigned (void)`.
    let tlength = unsafe {
        let f = dlsym(stub, c"stub_tlength".as_ptr());
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> u32>(f)()
    };
    let _ = std::fs::remove_dir_all(dir);
    // 100 ms of 48 kHz stereo float.
    assert!(tlength <= 48_000 * 8 / 10, "asked for a tlength of {tlength} bytes");
}

/// `AAudio.h`: returns when the state is not the one given, or times out.
///
/// # Safety
/// `stream` is an open output stream and `symbol` resolves Cordial's table.
unsafe fn check_wait_for_state_change(stream: *mut c_void, symbol: impl Fn(&str) -> *mut c_void) {
    // SAFETY: the caller's, and the signatures are AAudio's.
    unsafe {
        type Wait = unsafe extern "C" fn(*mut c_void, i32, *mut i32, i64) -> i32;
        type Request = unsafe extern "C" fn(*mut c_void) -> i32;
        const TIMEOUT: i32 = -885;
        const OPEN: i32 = 2;
        const STARTING: i32 = 3;
        const STARTED: i32 = 4;
        const STOPPED: i32 = 10;
        let wait = std::mem::transmute::<*mut c_void, Wait>(symbol("AAudioStream_waitForStateChange"));
        let start = std::mem::transmute::<*mut c_void, Request>(symbol("AAudioStream_requestStart"));
        let stop = std::mem::transmute::<*mut c_void, Request>(symbol("AAudioStream_requestStop"));

        let mut next = 0;
        assert_eq!((wait(stream, STARTING, &mut next, 0), next), (0, OPEN));
        let began = std::time::Instant::now();
        assert_eq!((wait(stream, OPEN, &mut next, 20_000_000), next), (TIMEOUT, OPEN));
        assert!(began.elapsed().as_millis() >= 20);
        assert_eq!(wait(stream, OPEN, std::ptr::null_mut(), -1), TIMEOUT);

        assert_eq!(start(stream), 0);
        assert_eq!((wait(stream, OPEN, &mut next, 0), next), (0, STARTED));

        // A change from another thread ends the wait, however long the timeout.
        let address = stream as usize;
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            stop(address as *mut c_void)
        });
        assert_eq!((wait(stream, STARTED, &mut next, i64::MAX), next), (0, STOPPED));
        assert_eq!(stopper.join().unwrap(), 0);
    }
}

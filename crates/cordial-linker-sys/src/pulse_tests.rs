use std::ffi::{c_char, c_int, c_void, CStr, CString};

#[repr(C)]
struct Symbol {
    name: *const c_char,
    address: *mut c_void,
}

extern "C" {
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
    std::env::set_var("CORDIAL_AUDIO_HOST", "pulse");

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

//! Opens the Wayland window and drives the pointer-capture path with no APK,
//! engine or libjnivm, so a lock can be tested in a nested compositor instead of
//! on the developer's own session (the engine does not survive `mutter
//! --headless`). A wrong hand-written protocol signature corrupts the wire, so
//! this path needs exercising.
//!
//! ```text
//! mutter --headless --wayland --wayland-display=probe --virtual-monitor 1280x800 &
//! WAYLAND_DISPLAY=probe CORDIAL_FORCE_POINTER_LOCK=1 CORDIAL_LOG=input::mouse=trace \
//!     cargo run --release --example pointer_capture_probe -- 8
//! ```
//!
//! It cannot show that a granted lock moves the camera: a headless compositor has
//! no pointer device and never sends `locked`.

fn main() {
    // The lock's trace goes through the client's subscriber; without it
    // `CORDIAL_LOG` reads nothing here.
    cordial_log::init(true);
    let seconds: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(8);

    println!(
        "pointer capture probe: no engine is involved here. Nothing this prints is a \n\
         claim about what Roblox does with a locked pointer — only about what Cordial \n\
         and the compositor say to each other."
    );

    let window = match cordial_runtime::android::wayland::open(960, 540, "Cordial pointer probe") {
        Ok(w) => w,
        Err(e) => {
            eprintln!("no Wayland window: {e}");
            std::process::exit(1);
        }
    };
    let (w, h, _) = window.geometry();
    println!("window up at {w}x{h}; pumping for {seconds}s");

    // `CORDIAL_PROBE_FULLSCREEN=1` puts the pointer over the canvas without
    // moving anybody's mouse: a lock needs pointer focus, and fullscreen is a
    // request about this client's own window.
    if std::env::var_os("CORDIAL_PROBE_FULLSCREEN").is_some() {
        println!("going fullscreen so that the pointer is over the canvas");
        cordial_runtime::android::wayland::instr_set_fullscreen(true);
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    while std::time::Instant::now() < deadline {
        // `0` is "no GameActivity handle", which is the case this whole binary
        // is: the AGDK touch path is skipped and only the Wayland side runs.
        cordial_runtime::android::wayland::pump_input_events(0);
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
    println!("done");
}

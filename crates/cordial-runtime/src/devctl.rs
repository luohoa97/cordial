//! A development control surface: a socket that drives Cordial's own input and
//! captures its own framebuffer, so an agent can test the client without a
//! human at the keyboard.
//!
//! This exists because of what debugging Cordial actually costs. On 2026-08-21
//! a rendering bug took most of a session and every wrong turn in it was an
//! instrument failure rather than a reasoning failure: `mainWorkCallback` was
//! read as a per-frame heartbeat when it fires exactly twice in healthy runs
//! too, `onFlagsLoaded`'s byte count looked like a delivery readout and is a
//! constant, and present counts collapse to 1.0/s from the idle throttle
//! whenever input is not being driven. Meanwhile nothing here could screenshot
//! a Wayland surface at all -- five methods were tried and all five were
//! refused by the compositor or the kernel -- so every visual check ended with
//! a human being asked to look at the window and describe it.
//!
//! **Two rules shape the whole design, and both come from AGENTS.md.**
//!
//! Input is delivered by calling Cordial's own `input::pass_*` entry points,
//! never by synthesising events at the compositor. `XTestFake*`, `ydotool`,
//! `wlr-virtual-keyboard` and the RemoteDesktop portal all land on whatever
//! has focus, which is the developer's session, and one of them has already
//! hijacked a cursor mid-session. Cordial *is* the client, so there is nothing
//! to send through: the calls go straight in.
//!
//! And nothing here reads Roblox's internal state. The engine publishes no
//! accessibility tree -- measured on 2026-08-21, four ways, all negative; see
//! `native/accessibility.cpp` -- so there is no semantic element list to offer
//! and obtaining one would mean engine introspection, which ADR-001 and
//! ADR-003 place permanently out of scope. This surface works in coordinates
//! and pixels, which is exactly what a human tester has.
//!
//! Off unless asked for. The socket is created only when `CORDIAL_DEV_CONTROL`
//! is set, it lives inside the profile directory so ADR-012's one-instance
//! rule covers it, and no plugin can reach it: ADR-007 gives plugins effects
//! rather than channels, and a socket that drives input is precisely the
//! channel ADR-003 exists to prevent.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// One queued instruction, drained by the pump.
///
/// Queued rather than executed on the socket thread because the engine's input
/// natives are called from the pump everywhere else in this codebase --
/// `CORDIAL_SCRIPT` included -- and an engine that has only ever been handed
/// input from one thread is not somewhere to discover thread-safety from.
#[derive(Debug, Clone)]
pub enum Cmd {
    Move { x: f32, y: f32 },
    /// `padconnect <id> [type]`: announce a synthetic standard-layout pad.
    PadConnect { id: i32, gamepad_type: Option<i32> },
    /// `padaxis <id> <android-axis> <x> <y> <z>`: one raw
    /// `nativeGamepadAxisEvent`, exactly the arguments given.
    PadAxis { id: i32, axis: i32, x: f32, y: f32, z: f32 },
    /// `padjs <id> <joydev-axis-index> <value>`: one joydev axis event on the
    /// standard layout, through the real fold.
    PadJs { id: i32, index: u8, value: i16 },
    /// `padbutton <id> <android-keycode> <down|up>`: one
    /// `nativeGamepadButtonEvent`, with `down` and `up` sent as the 1 and 0 the
    /// engine wants.
    PadButton { id: i32, key: i32, down: bool },
    Button { x: f32, y: f32, down: bool, button: i32 },
    Key { down: bool, evdev: i32, modifiers: i32 },
    Text(String),
    Scroll { x: f32, y: f32, detents: f32 },
    /// Fullscreen the window, or restore it.
    ///
    /// Here because a resize is the one condition that has ever produced the
    /// render stall this surface was built to investigate, and until now the
    /// only way to drive one was `CORDIAL_SCRIPT`, which is fixed at launch --
    /// so provoking it meant restarting the client, which loses the state you
    /// were trying to provoke it in.
    Fullscreen(bool),
    /// `paste <path>`: insert the file's text at the focused box's caret, like
    /// Ctrl+V (see `clipboard::paste_text`).
    PasteText(String),
    /// `settext <path>`: replace the focused box's whole contents (see
    /// `clipboard::set_text`).
    SetText(String),
    /// `redraw`: send one `onSurfaceRedrawNeededNative`, live.
    ///
    /// Added for the startup freeze, 2026-09-28. `CORDIAL_SCRIPT=<t>:redraw`
    /// (`looper.rs`) can only fire the same call at a fixed time chosen before
    /// the client exists, which is useless against a race whose timing is not
    /// known in advance -- and the freeze's own signature (a spinning thread
    /// on the engine's own command pipe, nine events delivered and no tenth,
    /// `docs/analysis/startup-freeze-capture.md`) is exactly the shape a
    /// missing tenth command -- a redraw grant -- would produce. This lets the
    /// same call be sent to a client caught already wedged, by present count,
    /// with no guess about when.
    Redraw,
    /// `updatesurface [app|game|both]`: deliver the surface and platform
    /// parameters to the engine again, on the pump thread. See
    /// `android::surface_params` for the experiment this is for.
    UpdateSurface { app: bool, game: bool },
}

static QUEUE: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());

/// Commands accepted since start, so `info` can show the surface is live even
/// when the thing being driven is not.
static ACCEPTED: AtomicU64 = AtomicU64::new(0);

/// The font id the next `fakefocus` puts in its synthetic spec. Zero is what it
/// always sent, which `Enum.Font` calls `Legacy` and the shipped manifest has
/// no row for; set by `fakefont` so the editor can be drawn in any id.
static FAKE_FONT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

fn push(c: Cmd) {
    if let Ok(mut q) = QUEUE.lock() {
        q.push(c);
    }
    ACCEPTED.fetch_add(1, Ordering::Relaxed);
}

/// Take everything queued. Called once per pump tick.
pub fn drain() -> Vec<Cmd> {
    match QUEUE.lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => Vec::new(),
    }
}

/// Where the socket lives for this profile.
///
/// Inside the profile directory rather than `XDG_RUNTIME_DIR` so that the
/// profile lock already decides who owns it: two instances cannot share a
/// profile, so they cannot collide on this either.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CORDIAL_DEV_CONTROL_SOCKET") {
        return PathBuf::from(p);
    }
    crate::profile::active().join("devctl.sock")
}

/// Whether the surface was asked for.
pub fn enabled() -> bool {
    matches!(std::env::var("CORDIAL_DEV_CONTROL").as_deref(), Ok(v) if v != "0" && !v.is_empty())
}

/// Start the listener, if it was asked for.
///
/// Failure to bind is reported and then ignored: a development aid that
/// refuses to launch the client would be worse than one that is absent, and
/// the caller has no better answer than carrying on without it.
pub fn start() {
    if !enabled() {
        return;
    }
    let path = socket_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // A stale socket from a killed instance would otherwise make every later
    // run fail to bind. Safe because the profile lock has already established
    // that no other instance owns this directory.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            println!("  devctl: could not bind {} ({e}); continuing without it", path.display());
            return;
        }
    };
    println!("  devctl: listening on {}", path.display());
    std::thread::Builder::new()
        .name("cordial-devctl".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                // One connection at a time, handled inline. The clients are
                // test harnesses issuing a command and reading one reply;
                // concurrency here would buy nothing and would make the
                // ordering of queued input ambiguous, which is the one
                // property a test harness actually needs.
                serve(stream);
            }
        })
        .ok();
}

fn serve(stream: UnixStream) {
    let reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let mut out = stream;
    for line in reader.lines().map_while(Result::ok) {
        let reply = handle(line.trim());
        if writeln!(out, "{reply}").is_err() {
            return;
        }
        let _ = out.flush();
    }
}

/// The whole protocol: one line in, one line out, `ok` or `err <why>`.
///
/// Line-oriented and textual rather than a framed binary format because every
/// client of this is either a test script or an agent, and both benefit far
/// more from being drivable by `socat` in a pinch than from an efficient
/// encoding. Screenshots are the exception and are written to a path rather
/// than returned inline, so the reply stays one short line.
fn handle(line: &str) -> String {
    let mut it = line.split_whitespace();
    let Some(verb) = it.next() else { return "ok".into() };
    let num = |s: Option<&str>| s.and_then(|v| v.parse::<f32>().ok());
    match verb {
        "ping" => "ok".into(),
        "info" => info_line(),
        "textbox" => textbox_line(),
        // Every input to the pointer-lock decision, including the engine's own
        // answer *before* the right-drag latch is applied to it. See
        // `wayland::pointer_lock_report` for why reading a trace line instead
        // was not a measurement.
        "pointerlock" => crate::android::wayland::pointer_lock_report(),
        // A test seam for the one input to the lock decision that cannot be
        // produced from outside a game. See `input::FAKE_ENGINE_LOCK` for what
        // a reading taken with it set does and does not establish.
        "fakeenginelock" => match it.next() {
            Some(v @ ("true" | "false" | "clear")) => {
                let code = match v {
                    "true" => 2,
                    "false" => 1,
                    _ => 0,
                };
                crate::android::input::FAKE_ENGINE_LOCK
                    .store(code, std::sync::atomic::Ordering::Relaxed);
                format!("ok fakeenginelock={v}")
            }
            _ => "err fakeenginelock <true|false|clear>".into(),
        },
        // A second test seam, same shape as `fakeenginelock` above and added
        // for the same reason: `TextOverlay::multiline` picking between
        // `gtk::Text` and the new `gtk::TextView` overlay is a real GTK path
        // that no capture in this project has yet exercised with a genuinely
        // multi-line Roblox `TextBox` focused (Circuit Maker 2's assembler and
        // ROM boxes are the maintainer's own repro; nothing here can reach
        // one). `cordial_linker_sys::game_activity::test_focus_textbox` is the
        // same round trip `textbox_info_arrives_slot_for_slot` already uses to
        // prove the FFI layout, made reachable here so `paste`/`settext` and a
        // screenshot can drive the multi-line widget on demand.
        //
        // **A reading taken through this is synthetic and must be reported as
        // such.** It shows the GTK side does what the spec says; it says
        // nothing about what spec shape a real multi-line box actually sends.
        // Do not run it while a real game might also focus a box -- both
        // write the same engine-side globals, and this seam would either
        // stomp on or be stomped by whatever the game just did.
        "fakefocus" => {
            let multiline = match it.next() {
                Some("1") => 1,
                Some("0") => 0,
                _ => return "err fakefocus <0|1> <x> <y> <w> <h> [text]".into(),
            };
            match (num(it.next()), num(it.next()), num(it.next()), num(it.next())) {
                (Some(x), Some(y), Some(w), Some(h)) => {
                    // Whatever is left of the line, exactly as `text`'s own
                    // parsing takes its payload. Empty is fine -- an empty
                    // multi-line box is still worth placing and screenshotting.
                    // Six tokens precede it (the verb, the multi-line flag and
                    // four numbers); skipping five leaked `h` into the text.
                    let rest = line.splitn(7, char::is_whitespace).nth(6).unwrap_or("").trim();
                    // A handle no real engine build has ever assigned to
                    // anything Cordial has captured -- see the caveat above
                    // about not overlapping this with a real focus.
                    const SYNTHETIC_HANDLE: i64 =
                        cordial_linker_sys::game_activity::SYNTHETIC_TEXTBOX_HANDLE;
                    let info = cordial_linker_sys::game_activity::RawTextBoxInfo {
                        x, y, width: w, height: h,
                        font_size: 16.0,
                        multiline,
                        x_alignment: 0,
                        y_alignment: 1,
                        // The one opaque grey every real capture in this
                        // project has ever reported (`android_classes.cpp`'s
                        // own doc comment) rather than an invented colour.
                        text_color: 0xffd5_d5ddu32 as i32,
                        font: FAKE_FONT.load(Ordering::Relaxed),
                        text_input_type: 0,
                        return_key_type: 0,
                        manual_focus_release: 1,
                        text_wrapped: 1,
                        z14: 0,
                    };
                    cordial_linker_sys::game_activity::test_focus_textbox(
                        SYNTHETIC_HANDLE, rest, info,
                    );
                    format!(
                        "ok fakefocus synthetic handle={SYNTHETIC_HANDLE} multiline={multiline} \
                         x={x} y={y} w={w} h={h} chars={}",
                        rest.chars().count()
                    )
                }
                _ => "err fakefocus <0|1> <x> <y> <w> <h> [text]".into(),
            }
        }
        // `fakefont <id>` -- the font id later `fakefocus` calls carry. Synthetic,
        // for the same reason `fakefocus` is: it shows which face the editor
        // draws for an id, and says nothing about which id a game sends.
        "fakefont" => match it.next().and_then(|v| v.parse::<i32>().ok()) {
            Some(id) => {
                FAKE_FONT.store(id, Ordering::Relaxed);
                format!("ok fakefont synthetic id={id}")
            }
            None => "err fakefont <id>".into(),
        },
        "fakeblur" => {
            cordial_linker_sys::game_activity::test_blur_textbox();
            "ok fakeblur".into()
        }
        // `enginetext <text>` -- deliver `text` through the entry point
        // `onLuaTextBoxChangedCallback` uses, as the engine would when it
        // rewrites the focused box (a chat box emptied by sending).
        //
        // **Synthetic, and a reading taken through it must say so.** It proves
        // the pump side -- echo guard, mirror, widget seeding, caret -- does
        // what it should with a push; it says nothing about what a real engine
        // sends or when. The reply echoes the byte count only, never the text.
        // An empty payload is meaningful (it is the chat-box clear), which is
        // why the text is whatever follows the verb rather than a token.
        "enginetext" => {
            let rest = line.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim();
            cordial_linker_sys::game_activity::test_engine_text(rest);
            format!("ok enginetext synthetic bytes={}", rest.len())
        }
        // `natives <class>` -- what the engine registered on a Java class, as
        // opposed to what it exported. See `registered_natives`' own doc for
        // the weeks-old wrong conclusion this exists to settle.
        "natives" => match it.next() {
            Some(class) => {
                let list = cordial_linker_sys::game_activity::registered_natives(class);
                if list.is_empty() {
                    format!("ok class={class} natives=0")
                } else {
                    format!(
                        "ok class={class} natives={} {list}",
                        list.split_whitespace().count()
                    )
                }
            }
            None => "err natives <java/class/Name>".into(),
        },
        "loopers" => loopers_line(),
        // `leavegame` -- what Android's Java calls when the player leaves a
        // game, so leaving can be tested without a hand on the Leave button.
        "leavegame" => match crate::game_launch::request_leave() {
            Ok(()) => "ok leavegame queued for the looper".into(),
            Err(e) => format!("err leavegame: {e}"),
        },
        // `joinplace <placeId>` -- the deep link `--join-url` publishes, but
        // into a running client, so a join after a leave can be tested.
        "joinplace" => match it.next().and_then(|v| v.parse::<u64>().ok()) {
            Some(place) => match crate::game_launch::request_join(place) {
                Ok(()) => "ok joinplace queued for the looper".into(),
                Err(e) => format!("err joinplace: {e}"),
            },
            None => "err joinplace <placeId>".into(),
        },
        "move" => match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                push(Cmd::Move { x, y });
                "ok".into()
            }
            _ => "err move <x> <y>".into(),
        },
        // A click is a press and a release with a move in front of it, because
        // the engine tracks the pointer position separately from the button
        // and a button arriving at a stale position lands somewhere else.
        "click" => match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                let button = it.next().and_then(|b| b.parse::<i32>().ok()).unwrap_or(1);
                push(Cmd::Move { x, y });
                push(Cmd::Button { x, y, down: true, button });
                push(Cmd::Button { x, y, down: false, button });
                "ok".into()
            }
            _ => "err click <x> <y> [button]".into(),
        },
        // The three `pad*` verbs call the gamepad natives with exactly the
        // arguments given, so the call shape the engine wants can be found by
        // sending candidates at a running client with no controller attached.
        "padconnect" => match it.next().and_then(|v| v.parse::<i32>().ok()) {
            Some(id) => {
                let gamepad_type = it.next().and_then(|v| v.parse::<i32>().ok());
                push(Cmd::PadConnect { id, gamepad_type });
                "ok".into()
            }
            None => "err padconnect <id> [gamepadType]".into(),
        },
        "padaxis" => match (
            it.next().and_then(|v| v.parse::<i32>().ok()),
            it.next().and_then(|v| v.parse::<i32>().ok()),
            num(it.next()),
            num(it.next()),
            num(it.next()),
        ) {
            (Some(id), Some(axis), Some(x), Some(y), Some(z)) => {
                push(Cmd::PadAxis { id, axis, x, y, z });
                "ok".into()
            }
            _ => "err padaxis <id> <android-axis> <x> <y> <z>".into(),
        },
        "padjs" => match (
            it.next().and_then(|v| v.parse::<i32>().ok()),
            it.next().and_then(|v| v.parse::<u8>().ok()),
            it.next().and_then(|v| v.parse::<i16>().ok()),
        ) {
            (Some(id), Some(index), Some(value)) => {
                push(Cmd::PadJs { id, index, value });
                "ok".into()
            }
            _ => "err padjs <id> <joydev-axis-index 0..7> <-32767..32767>".into(),
        },
        "padbutton" => match (
            it.next().and_then(|v| v.parse::<i32>().ok()),
            it.next().and_then(|v| v.parse::<i32>().ok()),
            it.next(),
        ) {
            (Some(id), Some(key), Some(a @ ("down" | "up"))) => {
                push(Cmd::PadButton { id, key, down: a == "down" });
                "ok".into()
            }
            _ => "err padbutton <id> <android-keycode> <down|up>".into(),
        },
        "down" | "up" => match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                let button = it.next().and_then(|b| b.parse::<i32>().ok()).unwrap_or(1);
                push(Cmd::Button { x, y, down: verb == "down", button });
                "ok".into()
            }
            _ => format!("err {verb} <x> <y> [button]"),
        },
        // Keys are evdev codes, matching `input::pass_key_event` and every
        // other caller in the tree. Naming them would mean a second keymap to
        // keep correct, and the one that already exists is the compositor's.
        "key" => {
            let down = matches!(it.next(), Some("down"));
            match it.next().and_then(|v| v.parse::<i32>().ok()) {
                Some(evdev) => {
                    let modifiers = it.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                    push(Cmd::Key { down, evdev, modifiers });
                    "ok".into()
                }
                None => "err key <down|up> <evdev-code> [modifiers]".into(),
            }
        }
        "tap" => match it.next().and_then(|v| v.parse::<i32>().ok()) {
            Some(evdev) => {
                let modifiers = it.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                push(Cmd::Key { down: true, evdev, modifiers });
                push(Cmd::Key { down: false, evdev, modifiers });
                "ok".into()
            }
            None => "err tap <evdev-code> [modifiers]".into(),
        },
        "text" => {
            let rest = line.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim();
            if rest.is_empty() {
                return "err text <string>".into();
            }
            push(Cmd::Text(rest.to_string()));
            "ok".into()
        }
        // `paste <path>`: insert the file's text at the caret, like Ctrl+V.
        // `settext <path>`: replace the whole field. Both read here rather
        // than on the pump thread, so a bad path is reported on this reply
        // line instead of silently doing nothing; the result of the edit is
        // visible through `textbox`'s `chars=`. Payloads too big to type
        // one keystroke per character (`text` goes through `script_type`)
        // are the reason either exists, and a file rather than the socket
        // line itself because the protocol is one command per line and a
        // multi-line payload cannot be one line of it.
        "paste" | "settext" => {
            let path = line.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim();
            if path.is_empty() {
                return format!("err {verb} <path>");
            }
            match std::fs::read_to_string(path) {
                Ok(text) => {
                    let n = text.chars().count();
                    // `lines=` says newlines are kept (multi-line boxes); a
                    // build that flattened them would not report it.
                    let lines = text.lines().count();
                    push(if verb == "paste" { Cmd::PasteText(text) } else { Cmd::SetText(text) });
                    format!("ok queued chars={n} lines={lines}")
                }
                Err(e) => format!("err reading {path}: {e}"),
            }
        }
        "fullscreen" | "windowed" => {
            push(Cmd::Fullscreen(verb == "fullscreen"));
            "ok".into()
        }
        "scroll" => match (num(it.next()), num(it.next()), num(it.next())) {
            (Some(x), Some(y), Some(d)) => {
                push(Cmd::Scroll { x, y, detents: d });
                "ok".into()
            }
            _ => "err scroll <x> <y> <detents>".into(),
        },
        // See `Cmd::Redraw`'s own doc for why this exists as a live verb
        // rather than only a `CORDIAL_SCRIPT` timeline action.
        "redraw" => {
            push(Cmd::Redraw);
            "ok".into()
        }
        // `gameseed on|off` -- the pointer hover handed to the engine when a
        // game loads (`input::NewGameSeed`, #29), switched without a relaunch
        // so one session can join with it off and then on.
        "gameseed" => match it.next() {
            Some("on") => {
                crate::android::input::set_game_seed(true);
                "ok gameseed on".into()
            }
            Some("off") => {
                crate::android::input::set_game_seed(false);
                "ok gameseed off".into()
            }
            _ => "err gameseed <on|off>".into(),
        },
        "updatesurface" => match it.next().unwrap_or("game") {
            "app" => {
                push(Cmd::UpdateSurface { app: true, game: false });
                "ok".into()
            }
            "game" => {
                push(Cmd::UpdateSurface { app: false, game: true });
                "ok".into()
            }
            "both" => {
                push(Cmd::UpdateSurface { app: true, game: true });
                "ok".into()
            }
            _ => "err updatesurface [app|game|both]".into(),
        },
        // The capture the compositor would not give us. See `vulkan::capture`.
        // Recording (ADR-059). The rest of the line is the target, so a path
        // with a space in it survives the whitespace split above.
        "record" => {
            let rest = line.trim_start().strip_prefix("record").unwrap_or("").trim();
            let (sub, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            match sub {
                "start" => match crate::recording::start(arg) {
                    Ok(desc) => format!("ok {desc}"),
                    Err(e) => format!("err {e}"),
                },
                "stop" => match crate::recording::stop() {
                    Ok(summary) => format!("ok {summary}"),
                    Err(e) => format!("err {e}"),
                },
                "status" | "" => format!("ok {}", crate::recording::status()),
                _ => "err record <start [path]|stop|status>".into(),
            }
        }
        // A quiet sine through Cordial's own audio path (ADR-059), for checking
        // what a recording hears in a client whose engine is silent. The native
        // side caps the level, so a script cannot make this loud.
        "tone" => {
            extern "C" {
                fn cordial_audio_dev_tone(hz: f64, amp: f64, seconds: f64) -> i32;
            }
            let num = |v: Option<&str>| v.and_then(|s| s.parse::<f64>().ok());
            match (num(it.next()), num(it.next()), num(it.next())) {
                (Some(hz), Some(secs), amp) => {
                    // SAFETY: plain values in, no pointers.
                    match unsafe { cordial_audio_dev_tone(hz, amp.unwrap_or(0.03), secs) } {
                        0 => "ok".into(),
                        -1 => "err tone: frequency 20-20000, seconds above 0, level above 0".into(),
                        _ => "err tone: the audio backend would not open a float stream".into(),
                    }
                }
                _ => "err tone <hz> <seconds> [level, at most 0.05]".into(),
            }
        }
        "screenshot" => match it.next() {
            Some(path) => match crate::android::vulkan::request_capture(path) {
                Ok(desc) => format!("ok {desc}"),
                Err(e) => format!("err {e}"),
            },
            None => "err screenshot <path>".into(),
        },
        _ => format!("err unknown verb {verb:?}"),
    }
}

/// Counters worth having in one place, so a harness can tell a frozen client
/// from a slow one without a debugger.
///
/// `presents` is the number that actually distinguishes them: a wedged engine
/// leaves it fixed while `polls` keeps climbing, which is exactly the shape the
/// 2026-08-21 freeze turned out to have -- 42 presents and 74 million polls.
fn info_line() -> String {
    let presents =
        crate::android::glcount::QUEUE_PRESENT.load(Ordering::Relaxed);
    let (w, h) = crate::android::vulkan::last_extent();
    format!(
        "ok presents={presents}{}{} accepted={} extent={w}x{h} pid={}",
        crate::android::frame_pacing::summary().map(|s| format!(" {s}")).unwrap_or_default(),
        xr_info(),
        ACCEPTED.load(Ordering::Relaxed),
        std::process::id(),
    )
}

/// The guest engine's OpenXR frames, when it has any: an XR engine never
/// calls `vkQueuePresentKHR`, so `presents` stays 0 and `xr_frames` counts
/// `xrEndFrame` instead (`guest_xr`).
fn xr_info() -> String {
    #[cfg(all(feature = "vr", target_arch = "x86_64"))]
    if let Some(s) = crate::guest_xr::info() {
        return format!(" {s}");
    }
    String::new()
}

/// What the focused field currently contains, so a test can assert on it.
///
/// This is the one reading the text harness could not take. Nothing else here
/// reports it: the editor's own change signal prints nothing, `text ->` prints
/// a byte count rather than the string, and `cordial_screenshot` reads the
/// engine's swapchain, which cannot see a GTK widget at all. So every check of
/// typing before this verb existed asserted on the *path* -- that a spec
/// arrived, that the client survived -- and left "did the right characters end
/// up in the box" to a human squinting at a screenshot. A guard that inserted
/// every character twice would have passed all of it.
///
/// **The text itself is withheld by default**, on the same switch the trace
/// lines use, because a focused field is as often a password box as a search
/// bar and this socket is a development aid rather than a place to leak one.
/// The counts and the caret are always given, and they are enough to catch the
/// failure that switch exists to make visible: doubled characters change
/// `chars`, and the harness can assert on that without ever seeing a field.
///
/// The value is the mirror `adopt_editor_text` keeps of the widget, not the
/// widget itself -- the widget lives on GTK's thread and this runs on the
/// socket's. That mirror is one signal-hop behind, and it is also precisely
/// what `send_current_text` hands the engine, so it is the more useful of the
/// two to assert on: it is what Roblox will be told.
fn textbox_line() -> String {
    let focus = cordial_linker_sys::game_activity::focused_textbox();
    let (text, caret) = crate::android::input::text_buffer_peek();
    // Where the editor actually is, not where the engine last said the box is.
    // Those differ, and the difference is exactly the case worth testing: the
    // search modal focuses with a zeroed spec and is correctly editable for
    // the second before the real numbers arrive.
    let geometry = crate::android::wayland::LAST_EDITOR_RECT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|(x, y, w, h, src)| format!(" x={x} y={y} w={w} h={h} placed={src}"))
        .unwrap_or_else(|| " x=none y=none w=none h=none placed=none".into());
    format!(
        "ok focus={} gen={} rev={} chars={} bytes={} caret={caret} returns={}{geometry}{} text={}",
        focus.map(|h| h.to_string()).unwrap_or_else(|| "none".into()),
        cordial_linker_sys::game_activity::textbox_generation(),
        crate::android::input::text_buffer_revision(),
        text.chars().count(),
        text.len(),
        crate::android::input::return_pressed_calls(),
        textbox_font_fields(),
        crate::android::input::redacted(&text),
    )
}

/// The focused box's font-and-alignment ints and the family they resolved to.
///
/// **`xAlign`/`yAlign` are confirmed (mocktail's `NativeTextBoxInfo`
/// constructor field order, 2026-08-30 -- see `editor_font.rs`'s module
/// comment), and so is `i9` as `font`.** `i10`/`i11` (`textInputType`,
/// `returnKeyType`) are settled by the same evidence but kept numbered here
/// because nothing downstream reads them yet. Before the alignment fields
/// existed this line was the whole experiment for finding the font slot:
/// `cordial_textbox` twice, once on a restyled box and once on a default one
/// as the control, watching which int moved. That is still how a slot this
/// file gets wrong in a future Roblox build would be caught.
///
/// Nothing here is sensitive, so unlike the text there is no switch on it: an
/// alignment, an input type and a font id say nothing about what was typed.
fn textbox_font_fields() -> String {
    let Some(info) = cordial_linker_sys::game_activity::focused_textbox_info() else {
        return String::new();
    };
    let resolved = match crate::android::editor_font::font_id(&info) {
        Some(id) => match crate::android::editor_font::face_for_id(id) {
            Some(face) => format!(" fontId={id} family={:?} weight={}", face.family, face.weight),
            // Said rather than smoothed over: an id with no row is what a
            // marketplace font looks like from here, and the number is the
            // whole of what a bug report has to go on.
            None => format!(" fontId={id} family=unresolved"),
        },
        None => " fontId=off family=unresolved".to_owned(),
    };
    let slot = crate::android::editor_font::font_slot()
        .map_or_else(|| "off".to_owned(), |s| s.to_string());
    format!(
        " xAlign={} yAlign={} multiline={} font={} textInputType={} returnKeyType={} \
         textWrapped={} fontSlot={slot}{resolved}",
        info.x_alignment, info.y_alignment, info.multiline, info.font,
        info.text_input_type, info.return_key_type, info.text_wrapped
    )
}

/// Every ALooper in the process, and whether anything is still happening on it.
///
/// **The reading this exists for is a frozen client.** The startup freeze
/// leaves the engine's own thread inside `ALooper_pollOnce` with the process
/// near idle, and a backtrace cannot tell "waiting between events" from
/// "waiting for an event that can never come" -- both are `epoll_wait`. Three
/// numbers separate them: how many descriptors the looper has registered (zero
/// means only `ALooper_wake` can ever make it return), how long since a poll
/// last found anything, and how long since anybody woke it.
///
/// One line per looper, `tid=` first, because loopers are per-thread and the
/// thread id is what a backtrace gives you to join on.
fn loopers_line() -> String {
    let now = crate::android::looper::clock_ms();
    let stats = crate::android::looper::LOOPERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = format!("ok now={now} loopers={}", stats.len());
    for s in stats.iter() {
        out.push_str(&format!(
            " | tid={} fds={} [{}] polls={} events={} wakes={} since_event={}ms since_wake={}ms",
            s.tid,
            s.registered.load(Ordering::Relaxed),
            // The descriptors themselves, as `fd:ident:cb`. A count told us a
            // spinning looper had exactly one registration; naming it is what
            // turns that into something to go and look at.
            s.registered_detail.lock().unwrap_or_else(|e| e.into_inner()),
            s.polls.load(Ordering::Relaxed),
            s.events.load(Ordering::Relaxed),
            s.wakes.load(Ordering::Relaxed),
            now.saturating_sub(s.last_event_ms.load(Ordering::Relaxed)),
            now.saturating_sub(s.last_wake_ms.load(Ordering::Relaxed)),
        ));
    }
    out
}

/// Monotonic milliseconds since the surface first ran, for the one input path
/// that wants an event time. Started lazily rather than at load so that a run
/// which never enables this pays nothing for it.
fn now_ms() -> i64 {
    static CLOCK: OnceLock<std::time::Instant> = OnceLock::new();
    CLOCK.get_or_init(std::time::Instant::now).elapsed().as_millis() as i64
}

/// Apply everything queued. Called from the pump, once per tick.
///
/// The handle is the pump's own `game_activity_handle`, or 0 under
/// `--app-bridge`, which has none. Every verb drives the plain
/// `NativeInputInterface`/`NativeGLInterface` natives, which take no handle,
/// and the AGDK queue beside them where there is one; with 0 the AGDK calls
/// refuse ("no native handle") and the plain ones still run.
pub fn apply_queued(handle: i64) {
    for cmd in drain() {
        match cmd {
            // Routed by device rather than straight to the mouse natives. On
            // a host with no touchscreen this is the only way the finger path
            // gets exercised at all -- `CORDIAL_INPUT_TOUCH=1` and then
            // `cordial_click` -- and it costs the mouse arm nothing, which
            // still sends exactly what it always sent.
            Cmd::Move { x, y } => crate::android::input::script_move(handle, x, y, now_ms()),
            Cmd::PadConnect { id, gamepad_type } => {
                crate::android::gamepad::synthetic_connect(id, gamepad_type)
            }
            Cmd::PadAxis { id, axis, x, y, z } => {
                crate::android::input::deliver_gamepad_axis(id, axis, x, y, z)
            }
            Cmd::PadJs { id, index, value } => {
                crate::android::gamepad::synthetic_axis(id, index, value)
            }
            Cmd::PadButton { id, key, down } => {
                crate::android::input::deliver_gamepad_button(id, key, if down { 0 } else { 1 })
            }
            Cmd::Button { x, y, down, button } => {
                crate::android::input::script_button(handle, x, y, down, button, now_ms())
            }
            Cmd::Key { down, evdev, modifiers } => {
                // The recording hotkey is taken here as it is in the window's
                // own key path, so `cordial_key` exercises the same toggle.
                let chord = modifiers & (crate::android::input::META_CTRL_ON | crate::android::input::META_ALT_ON) != 0;
                if crate::recording::hotkey_event(evdev, down, chord) {
                    continue;
                }
                crate::android::input::pass_key_event(down, evdev, modifiers)
            }
            Cmd::Text(s) => {
                // **Per character, through the same path a keystroke takes.**
                //
                // This used to call `pass_text` once with the whole string,
                // which reaches the engine but never touches Cordial's own text
                // buffer -- and the editor draws from that buffer. So the MCP
                // could type into a box, the engine would act on it (search
                // suggestions updated), and the editor showed an empty field
                // with a caret. That is not a bug in the editor; it is this
                // command bypassing the thing the editor reads.
                //
                // It also meant `cordial_text` could not exercise the
                // per-keystroke path at all, so an agent testing text entry
                // through the MCP was testing a paste and reporting on typing.
                // `handle` here is the **GameActivity** handle, which is what
                // `script_type` wants -- the same thing `looper.rs` passes it
                // from `game_activity_handle`. Handing it the *focused textbox*
                // handle instead segfaulted the client on the first keystroke,
                // silently, with no panic and the log ending mid-`pass_key_event`.
                crate::android::input::script_type(handle, &s, now_ms());
            }
            Cmd::Scroll { x, y, detents } => {
                crate::android::input::wheel(handle, x, y, 0.0, detents, now_ms())
            }
            Cmd::Fullscreen(on) => crate::android::backend_set_fullscreen(on),
            Cmd::PasteText(text) => {
                report_replace("paste", &text, crate::android::clipboard::paste_text(handle, &text))
            }
            Cmd::SetText(text) => {
                report_replace("settext", &text, crate::android::clipboard::set_text(handle, &text))
            }
            Cmd::Redraw => crate::android::input::deliver_surface_redraw(handle),
            Cmd::UpdateSurface { app, game } => {
                for line in crate::android::surface_params::redeliver(app, game) {
                    println!("  devctl: updatesurface {line}");
                }
            }
        }
    }
}

/// Shared by `paste` and `settext`'s pump-side reporting, so the two verbs
/// cannot describe the same three outcomes in different words.
fn report_replace(verb: &str, text: &str, result: Result<usize, String>) {
    match result {
        Ok(0) if !text.is_empty() => println!("  devctl: {verb}: no box has focus"),
        Ok(n) => println!("  devctl: {verb}: field now holds {n} characters"),
        Err(e) => println!("  devctl: {verb} failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The two tests below share the process-global `QUEUE`, and the test
    // harness runs them on parallel threads: one test's `drain()` could take
    // the other's queued command, and both then failed, seen in 2 of 6
    // `cargo test --workspace` invocations in a Fedora 44 container. The comment
    // here used to say this was the only test that touched the queue, which
    // stopped being true when the second was added beside it.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // `QUEUE` is process-global, so this drains it first rather than assuming
    // it starts empty.
    #[test]
    fn redraw_verb_queues_exactly_one_redraw_command() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        drain();
        assert_eq!(handle("redraw"), "ok");
        let queued = drain();
        assert_eq!(queued.len(), 1, "expected exactly one queued command, got {queued:?}");
        assert!(matches!(queued[0], Cmd::Redraw), "expected Cmd::Redraw, got {:?}", queued[0]);
    }

    // Unknown verbs must not be silently accepted as some other command --
    // this devctl protocol is line-oriented and a typo that queued the wrong
    // input would be indistinguishable from the command actually asked for.
    #[test]
    fn unknown_verb_is_rejected_not_queued() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        drain();
        let reply = handle("redrew");
        assert!(reply.starts_with("err"), "expected an error reply, got {reply:?}");
        assert!(drain().is_empty());
    }
}

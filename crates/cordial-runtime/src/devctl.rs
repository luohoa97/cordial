//! A development control surface: a socket that drives Cordial's own input and
//! captures its own framebuffer (ADR-019).
//!
//! Input goes through Cordial's `input::pass_*` entry points, never synthesised
//! at the compositor, where it would land on whatever has focus. Nothing reads
//! Roblox's internal state (ADR-001, ADR-003): this works in coordinates and
//! pixels.
//!
//! Off unless `CORDIAL_DEV_CONTROL` is set. The socket is in the profile
//! directory, and no plugin can reach it (ADR-007).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::str::SplitWhitespace;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// One queued instruction. Queued because the engine's input natives are only
/// ever called from the pump thread, and nothing shows they are thread-safe.
#[derive(Debug, Clone)]
pub enum Cmd {
    Move {
        x: f32,
        y: f32,
    },
    /// `padconnect <id> [type]`: announce a synthetic standard-layout pad.
    PadConnect {
        id: i32,
        gamepad_type: Option<i32>,
    },
    /// `padaxis <id> <android-axis> <x> <y> <z>`: one raw
    /// `nativeGamepadAxisEvent`, exactly the arguments given.
    PadAxis {
        id: i32,
        axis: i32,
        x: f32,
        y: f32,
        z: f32,
    },
    /// `padjs <id> <joydev-axis-index> <value>`: one joydev axis event on the
    /// standard layout, through the real fold.
    PadJs {
        id: i32,
        index: u8,
        value: i16,
    },
    /// `padbutton <id> <android-keycode> <down|up>`: one
    /// `nativeGamepadButtonEvent`, with `down` and `up` sent as the 1 and 0 the
    /// engine wants.
    PadButton {
        id: i32,
        key: i32,
        down: bool,
    },
    Button {
        x: f32,
        y: f32,
        down: bool,
        button: i32,
    },
    Key {
        down: bool,
        evdev: i32,
        modifiers: i32,
    },
    Text(String),
    /// A key of the VR on-screen keyboard. Not a verb: it is queued here for the
    /// same reason as everything else, the pump being the thread that types.
    SoftKey(crate::android::input::SoftKey),
    Scroll {
        x: f32,
        y: f32,
        detents: f32,
    },
    /// Fullscreen or restore. A resize is what provoked a render stall, and this
    /// drives one in a running client.
    Fullscreen(bool),
    /// `paste <path>`: insert the file's text at the focused box's caret, like
    /// Ctrl+V (see `clipboard::paste_text`).
    PasteText(String),
    /// `settext <path>`: replace the focused box's whole contents (see
    /// `clipboard::set_text`).
    SetText(String),
    /// `redraw`: send one `onSurfaceRedrawNeededNative`, to a client already
    /// wedged (`docs/analysis/startup-freeze-capture.md`).
    Redraw,
    /// `updatesurface [app|game|both]`: deliver the surface and platform
    /// parameters to the engine again, on the pump thread. See
    /// `android::surface_params` for the experiment this is for.
    UpdateSurface {
        app: bool,
        game: bool,
    },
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

/// From the XR thread; applied by [`apply_queued`] whether or not the control
/// socket is on.
pub fn soft_key(key: crate::android::input::SoftKey) {
    push(Cmd::SoftKey(key));
}

/// Take everything queued. Called once per pump tick.
pub fn drain() -> Vec<Cmd> {
    match QUEUE.lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => Vec::new(),
    }
}

/// Where the socket lives: in the profile directory, so the profile lock keeps
/// two instances from colliding on it.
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

/// Start the listener, if asked for. A bind failure is reported and ignored: a
/// development aid must not stop the client launching.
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
    // that no other instance owns this directory. Only a socket, since the path can
    // come from `CORDIAL_DEV_CONTROL_SOCKET`.
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
        let _ = std::fs::remove_file(&path);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(target: "devctl", "could not bind {} ({e}); continuing without it", path.display());
            return;
        }
    };
    tracing::info!(target: "devctl", "listening on {}", path.display());
    std::thread::Builder::new()
        .name("cordial-devctl".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                // One connection at a time, so queued input has a clear order.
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

/// The whole protocol: one line in, one line out, `ok` or `err <why>`. Textual so
/// that `socat` can drive it; screenshots go to a path.
fn handle(line: &str) -> String {
    let mut it = line.split_whitespace();
    let Some(verb) = it.next() else { return "ok".into() };
    match verb {
        "ping" => "ok".into(),
        "info" => info_line(),
        "textbox" => textbox_line(),
        // Every input to the pointer-lock decision; see
        // `wayland::pointer_lock_report`.
        "pointerlock" => crate::android::wayland::pointer_lock_report(),
        // `natives <class>` -- what the engine registered on a Java class, as
        // opposed to what it exported. See `registered_natives`' own doc for
        // the weeks-old wrong conclusion this exists to settle.
        "natives" => match it.next() {
            Some(class) => {
                let list = cordial_linker_sys::game_activity::registered_natives(class);
                if list.is_empty() {
                    format!("ok class={class} natives=0")
                } else {
                    format!("ok class={class} natives={} {list}", list.split_whitespace().count())
                }
            }
            None => "err natives <java/class/Name>".into(),
        },
        "loopers" => loopers_line(),
        "switch" => switch_verb(SWITCHES, it.next(), it.next()),
        // `logfilter [filter|default]`: say or change what this client logs,
        // for a bug that would not survive a restart with `CORDIAL_LOG` set.
        "logfilter" => {
            let changed = match it.next() {
                None => Ok(()),
                Some("default") => cordial_log::set_filter(""),
                Some(filter) => cordial_log::set_filter(filter),
            };
            match changed {
                Ok(()) => format!("ok logfilter {}", cordial_log::active_filter()),
                Err(e) => format!("err logfilter: {e}"),
            }
        }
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
        // The capture the compositor would not give us. See `vulkan::capture`.
        "screenshot" => match it.next() {
            Some(path) => match crate::android::vulkan::request_capture(path) {
                Ok(desc) => format!("ok {desc}"),
                Err(e) => format!("err {e}"),
            },
            None => "err screenshot <path>".into(),
        },
        _ => test_seam_verb(verb, &mut it, line)
            .or_else(|| pointer_verb(verb, &mut it))
            .or_else(|| gamepad_verb(verb, &mut it))
            .or_else(|| typing_verb(verb, &mut it, line))
            .or_else(|| window_verb(verb, &mut it))
            .unwrap_or_else(|| format!("err unknown verb {verb:?}")),
    }
}

/// A behaviour `switch` may turn off and on in a running client, so that both
/// halves of a comparison come from one game. Only what is listed in
/// [`SWITCHES`] can be set: no environment variable by name, and nothing that
/// reaches into Roblox (ADR-001, ADR-019). The flag belongs to the code that
/// reads it, at one relaxed load. A choice made once at startup cannot be here.
struct Switch {
    name: &'static str,
    on: &'static AtomicBool,
    /// Why setting it would change nothing in this run: an `ok` then would lie.
    inert: fn() -> Option<&'static str>,
}

static SWITCHES: &[Switch] = &[Switch {
    name: "framespacing",
    on: &crate::android::frame_spacing::HOLD,
    inert: crate::android::frame_spacing::inert,
}];

/// `switch`, `switch <name>` and `switch <name> <on|off>`.
fn switch_verb(switches: &[Switch], name: Option<&str>, value: Option<&str>) -> String {
    let state = |s: &Switch| match ((s.inert)(), s.on.load(Ordering::Relaxed)) {
        (Some(_), _) => format!("{}=unused", s.name),
        (None, true) => format!("{}=on", s.name),
        (None, false) => format!("{}=off", s.name),
    };
    let Some(name) = name else {
        return switches.iter().fold(String::from("ok switch"), |out, s| format!("{out} {}", state(s)));
    };
    let Some(s) = switches.iter().find(|s| s.name == name) else {
        return format!("err switch: no switch named {name:?}");
    };
    if let Some(why) = (s.inert)() {
        return format!("err switch {name}: {why}");
    }
    match value {
        None => {}
        Some(v @ ("on" | "off")) => {
            s.on.store(v == "on", Ordering::Relaxed);
            tracing::info!(target: "devctl", "switch {name} {v}");
        }
        Some(_) => return format!("err switch {name} <on|off>"),
    }
    format!("ok switch {}", state(s))
}

fn num(token: Option<&str>) -> Option<f32> {
    token.and_then(|v| v.parse::<f32>().ok())
}

/// Seams that stand in for what only a real game produces.
fn test_seam_verb(verb: &str, it: &mut SplitWhitespace, line: &str) -> Option<String> {
    Some(match verb {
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
                crate::android::input::FAKE_ENGINE_LOCK.store(code, std::sync::atomic::Ordering::Relaxed);
                format!("ok fakeenginelock={v}")
            }
            _ => "err fakeenginelock <true|false|clear>".into(),
        },
        // A test seam for the multi-line overlay. **A reading taken through it is
        // synthetic**: it shows the GTK side only. Do not run it while a real game
        // may focus a box, since both write the same engine-side globals.
        "fakefocus" => {
            let multiline = match it.next() {
                Some("1") => 1,
                Some("0") => 0,
                _ => return Some("err fakefocus <0|1> <x> <y> <w> <h> [text]".into()),
            };
            match (num(it.next()), num(it.next()), num(it.next()), num(it.next())) {
                (Some(x), Some(y), Some(w), Some(h)) => {
                    // The rest of the line, as for `text`. Six tokens precede it;
                    // skipping five leaked `h` into the text.
                    let rest = line.splitn(7, char::is_whitespace).nth(6).unwrap_or("").trim();
                    // A handle no real engine build has ever assigned to
                    // anything Cordial has captured -- see the caveat above
                    // about not overlapping this with a real focus.
                    const SYNTHETIC_HANDLE: i64 = cordial_linker_sys::game_activity::SYNTHETIC_TEXTBOX_HANDLE;
                    // Given in canvas pixels, like every other verb's; the
                    // engine whose answer this stands in for gives dp.
                    let [x, y, w, h] = [x, y, w, h].map(crate::android::px_to_dp);
                    let info = cordial_linker_sys::game_activity::RawTextBoxInfo {
                        x,
                        y,
                        width: w,
                        height: h,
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
                    cordial_linker_sys::game_activity::test_focus_textbox(SYNTHETIC_HANDLE, rest, info);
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
        // `enginetext <text>`: deliver `text` as the engine's
        // `onLuaTextBoxChangedCallback` would. **Synthetic**: it tests the pump
        // side only. Empty is meaningful (a chat box cleared), so the payload is
        // the rest of the line. Only the byte count is echoed.
        "enginetext" => {
            let rest = line.split_once(char::is_whitespace).map(|x| x.1).unwrap_or("").trim();
            cordial_linker_sys::game_activity::test_engine_text(rest);
            format!("ok enginetext synthetic bytes={}", rest.len())
        }
        _ => return None,
    })
}

/// The mouse.
fn pointer_verb(verb: &str, it: &mut SplitWhitespace) -> Option<String> {
    Some(match verb {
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
        "down" | "up" => match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                let button = it.next().and_then(|b| b.parse::<i32>().ok()).unwrap_or(1);
                push(Cmd::Button { x, y, down: verb == "down", button });
                "ok".into()
            }
            _ => format!("err {verb} <x> <y> [button]"),
        },
        "scroll" => match (num(it.next()), num(it.next()), num(it.next())) {
            (Some(x), Some(y), Some(d)) => {
                push(Cmd::Scroll { x, y, detents: d });
                "ok".into()
            }
            _ => "err scroll <x> <y> <detents>".into(),
        },
        _ => return None,
    })
}

/// The gamepad natives.
fn gamepad_verb(verb: &str, it: &mut SplitWhitespace) -> Option<String> {
    Some(match verb {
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
        _ => return None,
    })
}

/// Keys and text.
fn typing_verb(verb: &str, it: &mut SplitWhitespace, line: &str) -> Option<String> {
    Some(match verb {
        // Keys are evdev codes, matching `input::pass_key_event` and every
        // other caller in the tree. Naming them would mean a second keymap to
        // keep correct, and the one that already exists is the compositor's.
        "key" => {
            let state = it.next();
            match (state, it.next().and_then(|v| v.parse::<i32>().ok())) {
                (Some("down" | "up"), Some(evdev)) => {
                    let modifiers = it.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                    push(Cmd::Key { down: state == Some("down"), evdev, modifiers });
                    "ok".into()
                }
                _ => "err key <down|up> <evdev-code> [modifiers]".into(),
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
            let rest = line.split_once(char::is_whitespace).map(|x| x.1).unwrap_or("").trim();
            if rest.is_empty() {
                return Some("err text <string>".into());
            }
            push(Cmd::Text(rest.to_string()));
            "ok".into()
        }
        // `paste <path>` inserts at the caret, `settext <path>` replaces the
        // field. A file, because a multi-line payload cannot be one protocol
        // line; read here so a bad path is reported on this reply.
        "paste" | "settext" => {
            let path = line.split_once(char::is_whitespace).map(|x| x.1).unwrap_or("").trim();
            if path.is_empty() {
                return Some(format!("err {verb} <path>"));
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
        _ => return None,
    })
}

/// The window, the surface and what the engine is told about them.
fn window_verb(verb: &str, it: &mut SplitWhitespace) -> Option<String> {
    Some(match verb {
        "fullscreen" | "windowed" => {
            push(Cmd::Fullscreen(verb == "fullscreen"));
            "ok".into()
        }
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
        _ => return None,
    })
}

/// Counters that tell a frozen client from a slow one: a wedged engine leaves
/// `presents` fixed while `polls` keeps climbing.
fn info_line() -> String {
    use crate::android::glcount::{QUEUE_PRESENT, SWAP_BUFFERS};
    let presents = QUEUE_PRESENT.load(Ordering::Relaxed) + SWAP_BUFFERS.load(Ordering::Relaxed);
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
/// `xrEndFrame` instead (`guest::xr`).
fn xr_info() -> String {
    #[cfg(all(feature = "vr", target_arch = "x86_64"))]
    if let Some(s) = crate::guest::xr::info() {
        return format!(" {s}");
    }
    String::new()
}

/// What the focused field contains, which a screenshot cannot show.
///
/// **The text is withheld by default**, on the same switch as the trace lines,
/// since it may be a password. Counts and caret are always given. Read from the
/// mirror `adopt_editor_text` keeps, because the widget lives on GTK's thread.
fn textbox_line() -> String {
    let focus = cordial_linker_sys::game_activity::focused_textbox();
    let (text, caret) = crate::android::input::text_buffer_peek();
    // Where the editor actually is, not where the engine said the box is: the two
    // differ while a modal's spec is still zeroed.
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

/// The focused box's font and alignment ints and the family they resolved to.
/// `xAlign`, `yAlign` and `font` are confirmed against mocktail's field order
/// (`editor_font.rs`); compare two boxes here if a Roblox build moves a slot.
/// Nothing here is sensitive.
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
    let slot = crate::android::editor_font::font_slot().map_or_else(|| "off".to_owned(), |s| s.to_string());
    format!(
        " xAlign={} yAlign={} multiline={} font={} textInputType={} returnKeyType={} \
         textWrapped={} fontSlot={slot}{resolved}",
        info.x_alignment,
        info.y_alignment,
        info.multiline,
        info.font,
        info.text_input_type,
        info.return_key_type,
        info.text_wrapped
    )
}

/// Every ALooper in the process, one line each, `tid=` first to join against a
/// backtrace. A backtrace shows `epoll_wait` for idle and stuck alike; the
/// descriptor count (zero means only `ALooper_wake` can end it), the time since a
/// poll found anything and since a wake separate them.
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

/// Apply everything queued, once per pump tick. `handle` is the pump's
/// `game_activity_handle`, or 0 under `--app-bridge`, where the AGDK calls refuse
/// and the plain natives still run.
pub fn apply_queued(handle: i64) {
    for cmd in drain() {
        match cmd {
            // Routed by device: with no touchscreen, `CORDIAL_INPUT_TOUCH=1` is
            // the only way the finger path gets exercised.
            Cmd::Move { x, y } => crate::android::input::script_move(handle, x, y, now_ms()),
            Cmd::PadConnect { id, gamepad_type } => crate::android::gamepad::synthetic_connect(id, gamepad_type),
            Cmd::PadAxis { id, axis, x, y, z } => crate::android::input::deliver_gamepad_axis(id, axis, x, y, z),
            Cmd::PadJs { id, index, value } => crate::android::gamepad::synthetic_axis(id, index, value),
            Cmd::PadButton { id, key, down } => {
                crate::android::input::deliver_gamepad_button(id, key, if down { 0 } else { 1 })
            }
            Cmd::Button { x, y, down, button } => {
                crate::android::input::script_button(handle, x, y, down, button, now_ms())
            }
            Cmd::Key { down, evdev, modifiers } => crate::android::input::pass_key_event(down, evdev, modifiers),
            Cmd::Text(s) => {
                // **Per character, as a keystroke would.** `pass_text` with the
                // whole string bypasses the buffer the editor draws from.
                // `handle` must be the **GameActivity** handle: the focused
                // textbox handle segfaults the client.
                crate::android::input::script_type(handle, &s, now_ms());
            }
            Cmd::SoftKey(key) => crate::android::input::soft_key(handle, key),
            Cmd::Scroll { x, y, detents } => crate::android::input::wheel(handle, x, y, 0.0, detents, now_ms()),
            Cmd::Fullscreen(on) => crate::android::backend_set_fullscreen(on),
            Cmd::PasteText(text) => {
                report_replace("paste", &text, crate::android::clipboard::paste_text(handle, &text))
            }
            Cmd::SetText(text) => report_replace("settext", &text, crate::android::clipboard::set_text(handle, &text)),
            Cmd::Redraw => crate::android::input::deliver_surface_redraw(handle),
            Cmd::UpdateSurface { app, game } => {
                for line in crate::android::surface_params::redeliver(app, game) {
                    tracing::info!(target: "devctl", "updatesurface {line}");
                }
            }
        }
    }
}

/// Shared by `paste` and `settext`'s pump-side reporting, so the two verbs
/// cannot describe the same three outcomes in different words.
fn report_replace(verb: &str, text: &str, result: Result<usize, String>) {
    match result {
        Ok(0) if !text.is_empty() => tracing::info!(target: "devctl", "{verb}: no box has focus"),
        Ok(n) => tracing::info!(target: "devctl", "{verb}: field now holds {n} characters"),
        Err(e) => tracing::warn!(target: "devctl", "{verb} failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The tests below share the process-global `QUEUE` and run on parallel
    // threads, so one's `drain()` could take another's command.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A verb missing from its group would fall through to "unknown verb".
    /// Each of these is answered with its usage line, so nothing is queued.
    #[test]
    fn every_verb_group_is_reached() {
        for verb in ["fakefont", "click", "padjs", "tap", "scroll"] {
            let reply = handle(verb);
            assert!(reply.starts_with(&format!("err {verb} ")), "{reply}");
        }
        assert_eq!(handle("nope"), "err unknown verb \"nope\"");
        // Not taken for a release.
        assert!(handle("key dwn 30").starts_with("err key "));
    }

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

    #[test]
    fn only_a_registered_switch_is_set_and_read_back() {
        static ON: AtomicBool = AtomicBool::new(true);
        static IDLE: AtomicBool = AtomicBool::new(true);
        let table = [
            Switch { name: "a", on: &ON, inert: || None },
            Switch { name: "idle", on: &IDLE, inert: || Some("nothing to act on") },
        ];
        let ask = |name, value| switch_verb(&table, name, value);
        assert_eq!(ask(Some("a"), Some("off")), "ok switch a=off");
        assert!(!ON.load(Ordering::Relaxed));
        assert_eq!(ask(Some("a"), None), "ok switch a=off");
        assert_eq!(ask(Some("a"), Some("on")), "ok switch a=on");
        assert_eq!(ask(Some("a"), Some("1")), "err switch a <on|off>");
        assert!(ON.load(Ordering::Relaxed));
        assert_eq!(ask(Some("idle"), Some("off")), "err switch idle: nothing to act on");
        assert!(IDLE.load(Ordering::Relaxed));
        assert_eq!(
            ask(Some("CORDIAL_RENDER_SCALE"), Some("on")),
            "err switch: no switch named \"CORDIAL_RENDER_SCALE\""
        );
        assert_eq!(ask(None, None), "ok switch a=on idle=unused");
        assert!(handle("switch nope on").starts_with("err switch: no switch"));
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

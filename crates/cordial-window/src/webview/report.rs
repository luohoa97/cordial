//! What a web window did, summed up for the log when it closes.

use adw::prelude::*;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::glib;
use webkit6::prelude::*;
use crate::{web_session, webview_policy};
use cordial_webview_core::report::{bump, check_outcome, check_provider, counted, Counts, Hold, Refusals};

thread_local! {
    /// The dialog [`open`] last presented, so a close the user did not make (the
    /// engine's `close-window`, or a join starting) can close it. Thread-local: GTK
    /// objects belong to the GTK main thread, where [`open`] and [`close_current`]
    /// run.
    static CURRENT_DIALOG: std::cell::RefCell<Option<adw::Dialog>> = const { std::cell::RefCell::new(None) };
}

/// One web window's account of itself, printed as one line when it closes.
#[derive(Default)]
struct WindowReport {
    opened: Option<std::time::Instant>,
    signed_in: bool,
    presses: u32,
    releases: u32,
    holds: u32,
    longest_hold: std::time::Duration,
    /// The latest press. Kept after its release, for the requests that follow it.
    hold: Option<Hold>,
    bridge: Counts,
    hosts: Counts,
    refusals: Refusals,
    blocked: u32,
    unresponsive: u32,
    ended: Option<String>,
}

impl WindowReport {
    fn press(&mut self) {
        self.end_press("another press began before its release");
        self.log_hold();
        self.presses += 1;
        self.hold = Some(Hold {
            number: self.presses,
            at: self.opened.map(|t| t.elapsed()).unwrap_or_default(),
            since: std::time::Instant::now(),
            length: Default::default(),
            ended: None,
            lost_focus: false,
            left_view: false,
            answers: Counts::new(),
        });
    }

    fn end_press(&mut self, how: &'static str) {
        if let Some(hold) = self.hold.as_mut().filter(|h| h.ended.is_none()) {
            hold.ended = Some(how);
            hold.length = hold.since.elapsed();
            self.longest_hold = self.longest_hold.max(hold.length);
        }
    }

    fn release(&mut self) {
        self.releases += 1;
        self.end_press("released");
    }

    /// Print the latest press, once the next one or the window's end says no
    /// more answers belong to it. The first twelve; the summary counts them all.
    fn log_hold(&mut self) {
        let Some(hold) = self.hold.take().filter(Hold::worth_a_line) else { return };
        self.holds += 1;
        if self.holds <= 12 {
            tracing::info!(target: "webview", "{}", hold.describe());
        }
    }
}

/// How many web windows of this process held a security check. One log had three
/// in two minutes, which nothing in it said.
static CHECKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Set when a window closes on a sign-in check that refused a real hold.
static SIGN_IN_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the web window that just closed held a sign-in check that never let
/// a person through although they held its button. Says so once. For a `closed`
/// handler connected after [`open`] returned, which runs after its own.
pub fn take_sign_in_refused() -> bool {
    SIGN_IN_REFUSED.swap(false, std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    // ponytail: one report per process, which is one window at a time in
    // practice (`CURRENT_DIALOG`); a second `open` before the first closes
    // restarts it. Key it by dialog if two ever coexist.
    static REPORT: std::cell::RefCell<Option<WindowReport>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn report(f: impl FnOnce(&mut WindowReport)) {
    REPORT.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            f(r);
        }
    });
}

/// The vendor of the GPU the firmware put the display on. Web windows draw on
/// the desktop's GPU, not on the device the game picks, so the game's own
/// `vulkan: physical device` line does not answer this.
fn display_gpu() -> String {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return "unknown".into() };
    for entry in entries.flatten() {
        let dev = entry.path().join("device");
        let read = |f: &str| std::fs::read_to_string(dev.join(f)).unwrap_or_default().trim().to_lowercase();
        if read("boot_vga") != "1" {
            continue;
        }
        let vendor = read("vendor");
        return match vendor.as_str() {
            "0x10de" => "NVIDIA".into(),
            "0x1002" => "AMD".into(),
            "0x8086" => "Intel".into(),
            _ => vendor,
        };
    }
    "unknown".into()
}

/// The variables that change how WebKit and GTK draw. Every one of them was
/// asked about in #293, and two of them were the answer.
fn drawing_overrides() -> String {
    let set: Vec<String> = ["WEBKIT_DISABLE_COMPOSITING_MODE", "WEBKIT_DISABLE_DMABUF_RENDERER", "GSK_RENDERER"]
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|v| format!("{name}={v}")))
        .collect();
    if set.is_empty() {
        "no drawing overrides".into()
    } else {
        set.join(" ")
    }
}

fn host_of(uri: &str) -> String {
    glib::Uri::parse(uri, glib::UriFlags::NONE).ok().and_then(|u| u.host().map(|h| h.to_string())).unwrap_or_default()
}

/// Start [`WindowReport`] for `view`, and wire the observers that fill it.
pub(super) fn install_window_report(view: &webkit6::WebView, signed_in: bool) {
    REPORT.with(|r| {
        *r.borrow_mut() =
            Some(WindowReport { opened: Some(std::time::Instant::now()), signed_in, ..Default::default() })
    });

    // At realize, because the GTK renderer is chosen with the window.
    view.connect_realize(|v| {
        let renderer = v
            .native()
            .and_then(|n| n.renderer())
            .map(|r| r.type_().name().to_string())
            .unwrap_or_else(|| "unknown".into());
        tracing::info!(
            target: "webview",
            "environment: WebKitGTK {}.{}.{}, display GPU {}, GTK renderer {renderer}, {}",
            webkit6::functions::major_version(),
            webkit6::functions::minor_version(),
            webkit6::functions::micro_version(),
            display_gpu(),
            drawing_overrides(),
        );
        log_session(v);
    });

    // Capture phase and always `Proceed`: it sees each press before WebKit and
    // keeps none, telling "never reached the window" from "WebKit had it"
    // (#293).
    let presses = gtk4::EventControllerLegacy::new();
    presses.set_propagation_phase(gtk4::PropagationPhase::Capture);
    presses.connect_event(|_, event| {
        use gtk4::gdk::EventType;
        match event.event_type() {
            EventType::ButtonPress | EventType::TouchBegin => report(WindowReport::press),
            EventType::ButtonRelease | EventType::TouchEnd => report(WindowReport::release),
            EventType::TouchCancel => report(|r| r.end_press("cancelled by the desktop")),
            _ => {}
        }
        glib::Propagation::Proceed
    });
    view.add_controller(presses);

    // While a button is down GTK keeps sending the view its motion, with
    // coordinates outside it once the pointer has left.
    let motion = gtk4::EventControllerMotion::new();
    motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
    motion.connect_motion(|motion, x, y| {
        if motion.widget().is_some_and(|w| !w.contains(x, y)) {
            during_press(|hold| hold.left_view = true);
        }
    });
    view.add_controller(motion);
    // GTK marks every widget of a window that is not the active one.
    view.connect_state_flags_changed(|v, _| {
        if v.state_flags().contains(gtk4::StateFlags::BACKDROP) {
            during_press(|hold| hold.lost_focus = true);
        }
    });

    view.connect_web_process_terminated(|_, reason| {
        tracing::warn!(target: "webview", "the web process ended: {reason:?}");
        report(|r| r.ended = Some(format!("{reason:?}")));
    });
    view.connect_is_web_process_responsive_notify(|v| {
        if v.is_web_process_responsive() {
            tracing::info!(target: "webview", "the web process is responding again");
        } else {
            tracing::warn!(target: "webview", "the web process stopped responding");
            report(|r| r.unresponsive += 1);
        }
    });

    // Host and masked path, never the query, which can hold a one-time ticket.
    // An answer outside 2xx/3xx is printed as it happens.
    view.connect_resource_load_started(|_, resource, request| {
        let uri = request.uri().map(|u| u.to_string()).unwrap_or_default();
        let host = host_of(&uri);
        if host.is_empty() {
            return;
        }
        let place = format!("{host}{}", webview_policy::loggable_path(&uri));
        // What makes a later request the same one: the method and the address
        // without its query. Kept to compare, never printed.
        let same = format!(
            "{} {}",
            request.http_method().unwrap_or_default(),
            uri.split(['?', '#']).next().unwrap_or_default()
        );
        // The press this request followed, so that a slow answer is not put
        // down to the next one.
        let mut press = None;
        report(|r| press = r.hold.as_ref().map(|h| h.number));
        let answered = move |rep: &mut WindowReport, host: &str, status: &str| {
            bump(&mut rep.hosts, host.to_string());
            if let Some(hold) = rep.hold.as_mut().filter(|h| Some(h.number) == press) {
                bump(&mut hold.answers, format!("{host} {status}"));
            }
        };
        resource.connect_finished({
            let (place, host, same) = (place.clone(), host.clone(), same.clone());
            move |r| {
                // 0 is a load that failed, and `failed` has already said so.
                let status = r.response().map(|resp| resp.status_code()).unwrap_or(0);
                if status == 0 {
                    return;
                }
                report(|rep| answered(rep, &host, &status.to_string()));
                if (200..400).contains(&status) {
                    report(|rep| rep.refusals.accepted(&same));
                } else {
                    tracing::info!(target: "webview", "request answered {status}: {place}");
                    report(|rep| rep.refusals.refused(&same, &host, format!("{status} {place}")));
                }
            }
        });
        resource.connect_failed(move |_, err| {
            // A page abandoning its own request is not a failure worth a line.
            if err.matches(webkit6::NetworkError::Cancelled) {
                return;
            }
            tracing::info!(target: "webview", "request failed: {place}: {err}");
            report(|rep| {
                answered(rep, &host, "failed");
                rep.refusals.refused(&same, &host, format!("failed {place}"));
            });
        });
    });
}

fn during_press(f: impl FnOnce(&mut Hold)) {
    report(|r| {
        if let Some(hold) = r.hold.as_mut().filter(|h| h.ended.is_none()) {
            f(hold);
        }
    });
}

/// The session settings a security check can react to, read back from WebKit
/// rather than repeated from [`open`]. Never a cookie, only the rules for them.
fn log_session(view: &webkit6::WebView) {
    let Some(session) = view.network_session() else { return };
    let on = |yes: bool| if yes { "on" } else { "off" };
    let native = webkit6::prelude::WebViewExt::settings(view)
        .and_then(|s| s.user_agent())
        .is_some_and(|ua| ua.contains("ROBLOX Android App") && ua.contains("Hybrid()"));
    let rest = format!(
        "tracking prevention {}, stored on disk {}, native-bridge User-Agent {}",
        on(session.is_itp_enabled()),
        if session.is_ephemeral() { "no" } else { "yes" },
        on(native),
    );
    let Some(cookies) = session.cookie_manager() else { return };
    let held = web_session::hold(&session);
    cookies.accept_policy(gtk4::gio::Cancellable::NONE, move |policy| {
        let _held = held;
        let policy = policy.map(|p| format!("{p:?}")).unwrap_or_else(|e| format!("unknown ({e})"));
        tracing::info!(target: "webview", "session: cookies accepted {policy}, {rest}");
    });
}

/// Print [`WindowReport`] as one line and end it. The line a maintainer
/// reads first: how long, whether presses arrived, what the page told the
/// app, what the server refused.
pub(super) fn finish_window_report() {
    let Some(mut r) = REPORT.with(|r| r.borrow_mut().take()) else { return };
    r.end_press("still down when the window closed");
    r.log_hold();
    let open_s = r.opened.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let process = match (&r.ended, r.unresponsive) {
        (Some(reason), _) => format!("ended ({reason})"),
        (None, 0) => "responsive throughout".into(),
        (None, n) => format!("stopped responding {n} time(s)"),
    };
    let check = check_outcome(&r.bridge);
    // Signed in already, a check guards something else and there is no sign-in
    // to find another way round.
    if !r.signed_in && check.is_some_and(|c| c.refused_a_hold(r.longest_hold)) {
        SIGN_IN_REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let check = check.map(|outcome| {
        let outcome = outcome.describe(r.presses);
        let nth = CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let mut providers = Counts::new();
        r.hosts.iter().filter_map(|(host, _)| check_provider(host)).for_each(|p| bump(&mut providers, p.into()));
        let providers: Vec<_> = providers.into_iter().map(|(name, _)| name).collect();
        let providers = if providers.is_empty() { "provider not seen".into() } else { providers.join(", ") };
        format!("security check {nth} since Roblox started ({providers}): {outcome}; ")
    });
    let nothing = |_: &str| false;
    tracing::info!(
        target: "webview",
        "window summary: open {open_s} s; {}presses reaching the view {} (released {}, \
         held or interrupted {}, longest hold {:.1} s); bridge: {}; refused: {}; \
         refused, then accepted on a retry: {}; blocked navigations {}; web process {}; hosts: {}",
        check.unwrap_or_default(),
        r.presses,
        r.releases,
        r.holds,
        r.longest_hold.as_secs_f32(),
        counted(&r.bridge, 12, nothing),
        counted(&r.refusals.list(false), 8, nothing),
        counted(&r.refusals.list(true), 8, nothing),
        r.blocked,
        process,
        counted(&r.hosts, 10, |host| check_provider(host).is_some() || r.refusals.host_failed(host)),
    );
}

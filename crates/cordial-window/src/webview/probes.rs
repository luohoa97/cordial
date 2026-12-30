//! What a web window asks of the first page it loads: whether this WebKitGTK has
//! WebAuthn and, behind their switches, the bridge self-test and the click probe.

use libadwaita::glib;
use webkit6::prelude::*;

/// Run the probes once per process, when the first page has loaded.
pub(super) fn install_first_load_probes(view: &webkit6::WebView) {
    view.connect_load_changed(|v, event| {
        if event != webkit6::LoadEvent::Finished {
            return;
        }
        static PROBED: std::sync::Once = std::sync::Once::new();
        PROBED.call_once(|| {
            ask_about_webauthn(v);
            run_bridge_self_test(v);
            run_click_probe(v);
        });
    });
}

/// Ask once per process whether this WebKitGTK has WebAuthn: without it a
/// passkey account fails sign-in with a silent exception
/// (`docs/analysis/webview-surface.md` section 9).
///
/// Do not polyfill `navigator.credentials.get`: the page would believe an
/// authenticator had refused.
fn ask_about_webauthn(v: &webkit6::WebView) {
    // Types and a boolean only: this page is usually the sign-in page.
    const PROBE: &str = "[typeof PublicKeyCredential, typeof navigator.credentials, \
                String(window.isSecureContext)].join(' ')";
    // A named script world, so a page's own `window.PublicKeyCredential`
    // cannot fake a capability the build lacks.
    const WORLD: &str = "cordial-capability-probe";
    v.evaluate_javascript(PROBE, Some(WORLD), None, gtk4::gio::Cancellable::NONE, |r| match r {
        Ok(value) => {
            let answer = value.to_str();
            if answer.starts_with("undefined") {
                tracing::info!(
                    target: "webview",
                    "this WebKitGTK build has no WebAuthn \
                     (PublicKeyCredential/navigator.credentials/isSecureContext = \
                     {answer}) -- a passkey sign-in cannot complete in this window; \
                     see docs/analysis/webview-surface.md section 9"
                );
            } else {
                tracing::debug!(target: "webview", "WebAuthn is present in this build ({answer})");
            }
        }
        Err(e) => tracing::warn!(target: "webview", "could not ask the page about WebAuthn: {e}"),
    });
}

/// `CORDIAL_WEBVIEW_BRIDGE_TEST=1`: make the page call the bridge, to
/// check the JS-to-engine path without a signed-in click; success logs
/// `forwarded a bridge message`. `=hybrid` instead calls the page's own
/// `Roblox.Hybrid.Navigation.navigateToFeature`, which tests whether it
/// believes it is in an app (#83); `=1` passes under any User-Agent.
fn run_bridge_self_test(v: &webkit6::WebView) {
    if let Some(mode) = std::env::var_os("CORDIAL_WEBVIEW_BRIDGE_TEST") {
        const SELF_TEST: &str = r#"(() => {
  const bridge = window.__globalRobloxAndroidBridge__;
  if (!bridge || typeof bridge.executeRoblox !== "function") { return "no bridge on this page"; }
  bridge.executeRoblox(JSON.stringify({ cordial: "bridge-self-test" }));
  return "called";
})()"#;
        const HYBRID_TEST: &str = r#"(() => {
  const nav = window.Roblox && Roblox.Hybrid && Roblox.Hybrid.Navigation;
  if (!nav || typeof nav.navigateToFeature !== "function") { return "no Roblox.Hybrid.Navigation on this page"; }
  nav.navigateToFeature({ feature: "CaptchaShown" }, () => {});
  return "called the page's own navigateToFeature";
})()"#;
        let hybrid = mode == "hybrid";
        let view = v.clone();
        let run = move || {
            view.evaluate_javascript(
                if hybrid { HYBRID_TEST } else { SELF_TEST },
                None,
                None,
                gtk4::gio::Cancellable::NONE,
                |r| match r {
                    Ok(value) => tracing::info!(
                        target: "webview",
                        "bridge self-test: {} (a `forwarded a bridge message` \
                         line below is the round trip; its absence is the finding)",
                        value.to_str()
                    ),
                    Err(e) => tracing::warn!(target: "webview", "bridge self-test could not run: {e}"),
                },
            );
        };
        if hybrid {
            glib::timeout_add_local_once(std::time::Duration::from_secs(3), run);
        } else {
            run();
        }
    }
}

/// `CORDIAL_WEBVIEW_CLICK_PROBE=1`: click the Servers list's Join (#40),
/// to tell a touch-only handler from a page that never calls the bridge.
///
/// **Keep the scoping**: only a leaf reading exactly "Join" under "of N
/// people max", since a looser match would click promotional or paid
/// "Join" buttons. The rows load late, so Rust retries five times, 1.5 s
/// apart.
fn run_click_probe(v: &webkit6::WebView) {
    if std::env::var_os("CORDIAL_WEBVIEW_CLICK_PROBE").is_some() {
        const CLICK_PROBE: &str = r#"(() => {
  const candidates = Array.from(document.querySelectorAll("*")).filter((el) => {
    return el.children.length === 0 && (el.textContent || "").trim() === "Join";
  });
  for (const el of candidates) {
    let node = el, onCard = false;
    for (let i = 0; i < 6 && node; i++, node = node.parentElement) {
      if (/of\s+\d+\s+people max/i.test(node.textContent || "")) { onCard = true; break; }
    }
    if (onCard) {
      el.click();
      return "clicked a server-row Join element";
    }
  }
  return `no server-row Join element found yet (${candidates.length} bare "Join" text node(s) on the page)`;
})()"#;
        // Retries are scheduled from inside the completion callback, or one
        // could click Join again after a success.
        fn tick(v: webkit6::WebView, attempts_left: u32) {
            v.evaluate_javascript(CLICK_PROBE, None, None, gtk4::gio::Cancellable::NONE, {
                let v = v.clone();
                move |r| {
                    let found = matches!(&r, Ok(value) if value.to_str().starts_with("clicked"));
                    match &r {
                        Ok(value) => tracing::info!(
                            target: "webview",
                            "click probe (CORDIAL_WEBVIEW_CLICK_PROBE=1): {}",
                            value.to_str()
                        ),
                        Err(e) => tracing::warn!(target: "webview", "click probe could not run: {e}"),
                    }
                    if found || r.is_err() {
                        return;
                    }
                    if attempts_left == 0 {
                        tracing::warn!(
                            target: "webview",
                            "click probe: giving up after 5 attempts over ~7.5s"
                        );
                        return;
                    }
                    glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                        tick(v, attempts_left - 1)
                    });
                }
            });
        }
        tick(v.clone(), 4);
    }
}

//! The JavaScript a web window runs in Roblox's pages: the bridge objects they
//! look for, and the probes Cordial reads answers from.

use super::{bridge_probe_enabled, hybrid_launch_enabled, BRIDGE_EXECUTE_ROBLOX, BRIDGE_PROBE, HYBRID_LAUNCH_LOG};

/// The DOM event that carries a message from the page's world to [`bridge_relay`].
/// Not a secret: only the page's own origin can dispatch on its document.
const BRIDGE_EVENT: &str = "cordial-bridge";

/// Wraps `Roblox.Hybrid.Game.launchGame` once the page defines it. Empty when off.
fn hybrid_launch_prelude() -> String {
    if hybrid_launch_enabled() {
        format!(
            r#"
  const __cordialHybridLog = (text) => {{
    try {{ send("{log}", text); }} catch (_) {{ /* the fix must never be the reason the page breaks */ }}
  }};
  let __cordialHybridArmed = false;
  const __cordialTryIntercept = (hybrid) => {{
    try {{
      if (!hybrid || typeof hybrid !== "object") {{ return false; }}
      const game = hybrid.Game;
      if (!game || typeof game.launchGame !== "function") {{ return false; }}
      if (game.launchGame.__cordialIntercepted) {{ __cordialHybridArmed = true; return true; }}
      const original = game.launchGame;
      // Runs the page's own `launchGame` unchanged, callback and promise
      // included, and also posts its payload through `executeRoblox`.
      const intercepted = function(payload, callback) {{
        try {{
          const bridge = window.__globalRobloxAndroidBridge__;
          // Seen live as a plain object. `executeRoblox` parses a string, so
          // both are handled.
          let json = null;
          if (typeof payload === "string") {{
            json = payload;
          }} else if (payload && typeof payload === "object") {{
            try {{ json = JSON.stringify(payload); }} catch (_) {{ json = null; }}
          }}
          if (bridge && typeof bridge.executeRoblox === "function" && json !== null) {{
            bridge.executeRoblox(json);
          }} else {{
            __cordialHybridLog(
              "launchGame called but the bridge was not callable (bridge=" + typeof bridge +
              ", executeRoblox=" + (bridge && typeof bridge.executeRoblox) +
              ", payload=" + typeof payload + ")"
            );
          }}
        }} catch (e) {{
          // Logged, so a call that threw does not read as one that worked.
          __cordialHybridLog("launchGame's own bridge post threw: " + String(e && e.message));
        }}
        return original.apply(this, arguments);
      }};
      intercepted.__cordialIntercepted = true;
      game.launchGame = intercepted;
      __cordialHybridArmed = true;
      __cordialHybridLog("intercepted Roblox.Hybrid.Game.launchGame");
      return true;
    }} catch (e) {{
      __cordialHybridLog("could not intercept Roblox.Hybrid.Game.launchGame: " + String(e && e.message));
      return false;
    }}
  }};
  // `Hybrid` may not be on `Roblox` yet, so it is watched as `Roblox` is below.
  // **The backing stores are closure variables, never `this.<something>`:**
  // `bundleVerifier.js` calls the getter with a receiver that is not `window`,
  // or none, and it would throw.
  const __cordialArmHybrid = (roblox) => {{
    if (!roblox || typeof roblox !== "object") {{ return; }}
    if (__cordialTryIntercept(roblox.Hybrid)) {{ return; }}
    try {{
      const hdesc = Object.getOwnPropertyDescriptor(roblox, "Hybrid");
      if (!hdesc || hdesc.configurable) {{
        let hybridValue = hdesc ? hdesc.value : undefined;
        Object.defineProperty(roblox, "Hybrid", {{
          configurable: true,
          get() {{ return hybridValue; }},
          set(v) {{ hybridValue = v; __cordialTryIntercept(v); }},
        }});
      }}
    }} catch (e) {{
      __cordialHybridLog("could not watch Roblox.Hybrid for later assignment: " + String(e && e.message));
    }}
  }};
  try {{
    const rdesc = Object.getOwnPropertyDescriptor(window, "Roblox");
    if (rdesc && "value" in rdesc && rdesc.value) {{
      __cordialArmHybrid(rdesc.value);
    }} else if (!rdesc) {{
      let robloxValue;
      Object.defineProperty(window, "Roblox", {{
        configurable: true,
        get() {{ return robloxValue; }},
        set(v) {{ robloxValue = v; __cordialArmHybrid(v); }},
      }});
    }} else {{
      __cordialHybridLog("window.Roblox already has its own accessor; not watching it");
    }}
  }} catch (e) {{
    __cordialHybridLog("could not watch window.Roblox: " + String(e && e.message));
  }}
  setTimeout(() => {{
    if (!__cordialHybridArmed) {{
      __cordialHybridLog("Roblox.Hybrid.Game.launchGame never appeared within 5s; not installed");
    }}
  }}, 5000);
"#,
            log = HYBRID_LAUNCH_LOG,
        )
    } else {
        String::new()
    }
}

/// The probe adds a `post` helper and wraps `window.webkit.messageHandlers`, so it
/// must run before the plain lookup: one script, not two `UserScript`s, to make
/// that certain. See [`bridge_probe_enabled`].
fn probe_prelude() -> String {
    if bridge_probe_enabled() {
        format!(
            r#"
  const __cordialProbePost = (kind, detail) => {{
    try {{
      const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.{probe};
      if (h) h.postMessage(JSON.stringify({{kind, detail}}));
    }} catch (_) {{ /* the probe must never be the thing that breaks the page */ }}
  }};
  window.addEventListener("error", (e) => {{
    __cordialProbePost("window.onerror", {{
      message: String(e.message), filename: String(e.filename),
      lineno: e.lineno, colno: e.colno,
      stack: (e.error && e.error.stack) ? String(e.error.stack) : null,
    }});
  }});
  window.addEventListener("unhandledrejection", (e) => {{
    __cordialProbePost("unhandledrejection", {{
      reason: (e.reason && e.reason.stack) ? String(e.reason.stack) : String(e.reason),
    }});
  }});
  // `messageHandlers` is a readonly attribute, so assigning it in strict mode
  // can throw. Uncaught, that ends the script before the bridge is installed,
  // hence the descriptor check and the `try`.
  if (window.webkit && window.webkit.messageHandlers) {{
    const desc = Object.getOwnPropertyDescriptor(window.webkit, "messageHandlers");
    const replaceable = !desc || desc.writable || typeof desc.set === "function";
    if (replaceable) {{
      try {{
        window.webkit.messageHandlers = new Proxy(window.webkit.messageHandlers, {{
          get(target, prop, receiver) {{
            const value = Reflect.get(target, prop, receiver);
            if (prop !== "{probe}") {{
              __cordialProbePost("messageHandlers.get", {{ prop: String(prop), present: value !== undefined }});
            }}
            return value;
          }},
          has(target, prop) {{
            __cordialProbePost("messageHandlers.has", {{ prop: String(prop) }});
            return Reflect.has(target, prop);
          }},
        }});
      }} catch (e) {{
        __cordialProbePost("messageHandlers.wrap-failed", {{ message: String(e && e.message) }});
      }}
    }} else {{
      __cordialProbePost("messageHandlers.wrap-skipped", {{ reason: "not configurable/writable on this build" }});
    }}
  }}
  // Reports whether the page looks for a native global we have not named
  // (issue #40). A missing name gets a logging accessor, or a page probing for
  // it would look the same as one that is not. An existing one is only reported.
  {{
    const CANDIDATES = [
      "RobloxWKHybrid", "AndroidBridge", "JSBridge", "ReactNativeWebView",
      "AndroidInterface", "NativeInterface", "WebViewJavascriptBridge",
      "Bridge", "external",
    ];
    // **The getter must carry a setter.** Without one the page's own
    // assignment to the name is silently lost outside strict mode, and its later
    // reads throw. The setter puts back a plain data property.
    for (const name of CANDIDATES) {{
      try {{
        const desc = Object.getOwnPropertyDescriptor(window, name);
        if (!desc) {{
          Object.defineProperty(window, name, {{
            configurable: true,
            get() {{
              __cordialProbePost("global.read", {{ name, present: false }});
              return undefined;
            }},
            set(v) {{
              __cordialProbePost("global.write", {{ name, type: typeof v }});
              Object.defineProperty(window, name, {{
                value: v, writable: true, configurable: true, enumerable: true,
              }});
            }},
          }});
        }} else {{
          __cordialProbePost("global.present", {{ name, type: typeof desc.value }});
        }}
      }} catch (e) {{
        __cordialProbePost("global.probe-failed", {{ name, message: String(e && e.message) }});
      }}
    }}
    // Settles whether a user-agent gate is why the page asks for none of these.
    __cordialProbePost("navigator.userAgent", {{ value: String(navigator.userAgent) }});
  }}
"#,
            probe = BRIDGE_PROBE,
        )
    } else {
        String::new()
    }
}

/// The `bridge` constant: the object the page calls, wrapped in a `Proxy` under the probe.
fn bridge_object() -> String {
    if bridge_probe_enabled() {
        format!(
            r#"const bridgeImpl = {{}};
  Object.defineProperty(bridgeImpl, "{a}", {{
    value: (query) => send("{a}", query),
    enumerable: true, writable: false, configurable: false
  }});
  const bridge = new Proxy(bridgeImpl, {{
    get(target, prop, receiver) {{
      const value = Reflect.get(target, prop, receiver);
      __cordialProbePost("globalRobloxAndroidBridge.get", {{ prop: String(prop), present: value !== undefined }});
      return value;
    }},
    has(target, prop) {{
      __cordialProbePost("globalRobloxAndroidBridge.has", {{ prop: String(prop) }});
      return Reflect.has(target, prop);
    }},
  }});"#,
            a = BRIDGE_EXECUTE_ROBLOX,
        )
    } else {
        format!(
            r#"const bridge = {{}};
  Object.defineProperty(bridge, "{a}", {{
    value: (query) => send("{a}", query),
    enumerable: true, writable: false, configurable: false
  }});"#,
            a = BRIDGE_EXECUTE_ROBLOX,
        )
    }
}

/// The script every view needs, popups included. The page calls
///
/// ```text
/// window.__globalRobloxAndroidBridge__.executeRoblox(jsonString)
/// ```
///
/// and without that global concludes it is not in an app. Adapted from mocktail
/// (`src/webview/webview_helper_policy.cc`, Apache-2.0), except that the page has
/// no message handler of its own: `send` hands the string to [`bridge_relay`].
///
/// Not writable or configurable, so a page cannot replace it. Policy is still
/// checked on every message, as this runs in the page's world. **Never log the
/// payload.** `send` throws when nothing took the message, so that a page is never
/// told a lost command was delivered.
pub(super) fn bridge_shim() -> String {
    let hybrid_launch_prelude = hybrid_launch_prelude();
    let probe_prelude = probe_prelude();
    let bridge_object = bridge_object();
    format!(
        r#"(() => {{
  "use strict";
  const send = (handler, text) => {{
    const message = new CustomEvent("{BRIDGE_EVENT}", {{ cancelable: true, detail: JSON.stringify([handler, text]) }});
    if (document.dispatchEvent(message)) {{ throw new Error("the app did not take the message"); }}
  }};
{hybrid_launch_prelude}
{probe_prelude}
  {bridge_object}
  try {{
    Object.defineProperty(window, "__globalRobloxAndroidBridge__", {{
      value: bridge, enumerable: true, writable: false, configurable: false
    }});
  }} catch (_) {{ /* a page may not replace the native bridge */ }}
}})();"#
    )
}

/// The other half of [`bridge_shim`], in [`super::BRIDGE_WORLD`]: posts what the page
/// hands over to the handler it names.
pub(super) fn bridge_relay() -> String {
    format!(
        r#"document.addEventListener("{BRIDGE_EVENT}", (message) => {{
  const [handler, text] = JSON.parse(message.detail);
  const command = handler === "{BRIDGE_EXECUTE_ROBLOX}" ? JSON.parse(text) : text;
  window.webkit.messageHandlers[handler].postMessage(command);
  message.preventDefault();
}});"#
    )
}

/// [`super::press_probe_enabled`]'s script, injected into **every frame** since the
/// challenge is likely a cross-origin iframe. It reports through [`super::PRESS_PROBE`],
/// registered only while the switch is on, and times holds within the frame.
pub(super) fn press_probe_script() -> String {
    r#"(() => {
  const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.cordialPressProbe;
  if (!h) { return; }
  let isTop = false;
  try { isTop = window.self === window.top; } catch (_) {}
  const here = { href: location.href, isTop: isTop };
  const caps = Object.assign({}, here, {
    pointerEvent: typeof window.PointerEvent !== "undefined",
    maxTouchPoints: navigator.maxTouchPoints,
    hasTouchStart: "ontouchstart" in window,
    pointerFine: matchMedia("(pointer: fine)").matches,
    pointerCoarse: matchMedia("(pointer: coarse)").matches,
    hoverHover: matchMedia("(hover: hover)").matches,
    webdriver: navigator.webdriver === true,
    userAgent: navigator.userAgent
  });
  h.postMessage("press-probe capabilities " + JSON.stringify(caps));
  if (window.__cordialPressProbeInstalled) { return; }
  window.__cordialPressProbeInstalled = true;
  const counts = { pointerdown: 0, pointerup: 0, mousedown: 0, mouseup: 0, touchstart: 0, touchend: 0 };
  let last = null;
  let downAt = null;
  let lastHoldMs = null;
  let maxHoldMs = 0;
  const record = (e) => {
    last = { type: e.type, pointerType: e.pointerType || null, button: e.button,
             target: e.target && e.target.tagName ? e.target.tagName : null,
             x: Math.round(e.clientX || 0), y: Math.round(e.clientY || 0) };
  };
  for (const type of Object.keys(counts)) {
    document.addEventListener(type, (e) => {
      counts[type]++;
      record(e);
      if (type === "pointerdown" || type === "mousedown" || type === "touchstart") {
        downAt = performance.now();
      } else if ((type === "pointerup" || type === "mouseup" || type === "touchend") && downAt !== null) {
        lastHoldMs = Math.round(performance.now() - downAt);
        maxHoldMs = Math.max(maxHoldMs, lastHoldMs);
        downAt = null;
      }
    }, true);
  }
  setInterval(() => {
    h.postMessage("press-probe counts " + JSON.stringify({
      frame: here, counts: counts, last: last, lastHoldMs: lastHoldMs, maxHoldMs: maxHoldMs,
      heldNow: downAt !== null
    }));
  }, 1000);
})()"#
        .to_string()
}

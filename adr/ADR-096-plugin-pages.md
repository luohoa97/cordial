---
title: "ADR-096: A plugin lays out its own page, and what it can send is what is guarded"
---
**Status:** accepted
**Date:** 2026-12-27
**Issue:** #251
**Supersedes:** [ADR-020](/adr/ADR-020-declarative-plugin-preferences)
**Related:** [ADR-003](/adr/ADR-003-plugin-isolation), [ADR-007](/adr/ADR-007-host-resources-are-brokered), [ADR-018](/adr/ADR-018-plugin-sub-sandboxing)
**User page:** [`docs/plugin-api/surface.md`](/plugin-api/surface#preferences-the-users-answers)

## Context

ADR-020 let a plugin declare switches, numbers, choices and text, and refused everything else, because a plugin that can draw in Cordial's window can draw Cordial's sign-in dialog. #251 decided that plugins get full pages. The argument is that a convincing form is harmless when the plugin has nowhere to send what it collects, so the ways out are what need guarding.

## Decision

1. **A page is a richer declaration, not a web view.** Cordial still builds every widget, from `plugin.json`. The page gains sliders, lists, rows that depend on another row, and a preview picture. A web view would have needed its scripts and network taken away again, and `webview_policy.rs` shows how that goes.
2. **The preview is an SVG file the plugin ships**, with `{{key}}` replaced by the answers and redrawn as they change. `{{key|other}}` and the manifest's `samples` let it show what a plugin that fills `{name}` itself would send, without its code running (#255). It is a picture: nothing in it can be pressed or typed into. It is loaded from memory, so an address in it leads nowhere, answers are escaped, and it is drawn into a box of Cordial's size whatever size it claims.
3. **Every page is under a line in Cordial's words** that stays while the page scrolls: whose page it is, never to enter a password, and the ways out this plugin has been allowed. It names the plugin by its id, because a display name can be any sentence.
4. **The page has no reach of its own.** Plugin code never runs in it. It writes answers, and the plugin reads them with `preferences.get`, needing `settings.read`. There is still no `preferences.set`.
5. **The install prompt names the ways out**, from `Capability::outbound`. That match is exhaustive, so a new capability has to be placed.

## What counts as a way out

| Capability | | Why |
|---|---|---|
| `presence.set` | yes | Friends on Discord read the text. |
| `url.open` | yes | An address can carry anything. |
| `events.publish`, `events.declare` | yes | Another plugin may have a way out. Declaring counts because others can find out which names exist. |
| `flags.write`, `flags.write.dynamic` | yes | Some Roblox text flags hold addresses (`DFStringPlatformQoSEmergencyEndpointList` is one). That a plugin could get an answer out this way is `INFERRED`; nobody has tried. |
| `notify.send` | no | Only the user sees it, or devices they mirror notifications to. |
| `assets.override` | no | It picks among files the plugin shipped, and only this client sees them. |
| `log` | no | The log stays on the machine. It leaves if the user sends it to somebody, and the permission now says so. |
| `settings.write` | no | The plugin's own folder. |
| the rest | no | They only read. |

Network access, Roblox API calls and writing files have no capability at all, so there is nothing to grant.

## Measured

`crates/cordial-plugins/tests/page_cannot_send.rs` runs a plugin that reads what was typed on its page and tries to send it. Holding only `settings.read`, `settings.write` and `log`, all ten requests to Cordial were refused. Holding everything, the eight that exist were let through. Either way Deno refused all eight things it tried by itself: a web request, a connection, a name lookup, a remote import, two file writes, a program and an environment variable.

## Consequences

- A page can still only hold what Cordial can build. A new kind of row is a change to `Field` and to the renderer together.
- A plugin does not hear of a change while it runs; it asks again. ADR-020 accepted the same.
- An older Cordial refuses a plugin with a `list`, and ignores `slider`, `show-when` and `preview`.
- The preview needs the system's SVG support (librsvg or glycin). Without it the page says the preview could not be drawn and the rest works. That may be the case in the AppImage, which has not been tried.
- The rest of ADR-020 still holds: where answers are kept, why that is not `settings.json`, and why a declaration is the only sign that a plugin has a page.

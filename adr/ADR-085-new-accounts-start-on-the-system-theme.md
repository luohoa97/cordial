---
title: "ADR-085: New accounts start on the system theme"
---
**Status:** proposed, 2026-12-22.
**Related:** [ADR-012](/adr/ADR-012-profiles-and-instances) (whose storage this is), [#128](https://github.com/luohoa97/cordial/issues/128) (the Mode row and the desktop's answer)

## Decision

Before the engine loads its storage, `cordial-run` changes Mode "Light" to
"System" for every account it has not seen in this profile, and writes the
account's ID to `theme-accounts` beside the engine's files. It never changes that
account again, unless the profile's stored data is cleared: that deletes the saved
themes and the list with them, and Roblox starts over with "Light".

## Why

Measured on 2.749.0.1427 with a test account, on a dark desktop:

- Signed out, Roblox saves no theme. Within 11 seconds of a first sign-in it had
  saved `"light"` for the account in `DeviceLevelTheme`, in `appStorage.json`.
- Light chosen by hand in Device Preferences saves the same value and changes no
  other key. The two cannot be told apart, so Cordial has to remember.
- With `"systemDark"` written before a start, Roblox opened dark, its own Mode row
  read "System", and it kept the value. With `"systemLight"` written, it changed
  the value to `"systemDark"` 3 seconds into the start.

## What it costs

- The session in which an account first signs in is still light. The value is in
  the engine's memory by then, and reaching it there is ruled out by
  [ADR-001](/adr/ADR-001-in-process-hooking).
- Somebody who chose Light before this existed is moved to System once, and has to
  choose Light again. The Mode row only appeared in Cordial 0.36.0, so few people can have.
- It edits a file of Roblox's. Only this one key changes, and a file in any other
  shape is left alone.

## Rejected

- **Changing Light at every start.** Nobody could then choose Light.
- **A setting in Cordial.** Roblox has one already, in Device Preferences.

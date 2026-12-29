---
title: "ADR-099: A Flatpak keeps sign-ins in an encrypted file"
---
**Status:** accepted for the first of two releases
**Date:** 2026-12-28
**Issue:** #603
**Related:** [ADR-012](/adr/ADR-012-profiles-and-instances) (where a sign-in is kept), [ADR-087](/adr/ADR-087-dbus-login-from-a-flatpak)

## Context

The Flatpak holds `--talk-name=org.freedesktop.secrets`, which lets anything in the sandbox read every secret in an open keyring. The [Secret portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Secret.html) gives an application one secret of its own and nothing else. Dropping the permission takes two releases, because the logins have to be read out of the keyring first. This is the first.

## Decision

1. **In a Flatpak, a profile's cookies, identity, web cookies and engine values go into `secrets-<id>.sealed` in the profile.** The key comes from the portal, which keeps it in the keyring. Other builds stay on the keyring: the portal knows an application by its sandbox.
2. **It is a backend under the keyring's own calls** (`secrets/sealed.rs`), so Settings, sign-out markers and the plaintext fallback work as they did.
3. **AES-256-GCM with a key from HKDF-SHA256, both from `ring`**, already in the tree. The specification says to derive a key because the secret's length is not promised. Every write has a new salt and nonce. A secret under 16 bytes is refused.
4. **The file is named after the key.** Another desktop's portal can give another key, and then has a file of its own instead of replacing this one.
5. **A keyring item is deleted only after the file has been synced, read back and compared.** A client moves its whole profile when it loads its sign-in; matching a browser account only looks. An item still in the keyring is therefore newer, from a failed move or an older Cordial, and wins, except that a signed-out cookie jar, the client's or the web windows', does not replace a signed-in one. Engine values have no such guard: a signed-out landing page was only seen to delete one ([flag-init §44.3](https://github.com/luohoa97/cordial/blob/main/docs/analysis/flag-init.md)), and a delete without the file does not reach it. While an item cannot be deleted, nothing newer is written to the file, so that the item cannot replace it later: the save fails instead.
6. **A login that was encrypted is not followed by a plaintext one.** If the keyring cannot be used and the profile has an encrypted file, Automatic saves nothing for that launch and leaves the file. **File only** is still obeyed.
7. **No Secret portal means the keyring, as before.** The same if it refuses, or takes over 1.5 seconds. A refusal holds until the process ends. A portal that was too slow is asked again by the first request 5 seconds later, then 10, 20 and so on, because the launcher runs for days and the portal may only have been starting. If the profile already has an encrypted file, it counts as "cannot be read" and not as signed out, also when such a launch has left a signed-out jar in the keyring, and a sign-out leaves its marker until the file can be opened. The engine also announces a logout when it starts with no login, which such a launch does, so a logout with nobody signed in erases nothing.

## The portal unlocks the keyring

By their source, gnome-keyring, KWallet and oo7 all unlock a locked keyring when the portal asks, which is a password dialog. ADR-012 rules that out. So the portal is asked only when `Locked` reads false, and only when the service that was asked is itself a backend of the portal. KeePassXC can be open while the KWallet behind the portal is locked, so with KeePassXC the keyring stays in use. So does oo7's separate portal program.

**The second release cannot do this**: `Locked` is read over the permission it removes.

## Still open, for the second release

What to do on a desktop with no Secret portal:

- **Keep the permission as an override** the user adds (`flatpak override --talk-name=org.freedesktop.secrets`). Protected, but has to be found.
- **Save nothing.** Safe, and a sign-in at every launch.
- **A plaintext file**, as where there is no keyring today. Convenient, and worse than what those users have now.
- **A passphrase.** Protected, and typed at every launch.

And with a locked keyring: accept the portal's dialog, or go without the login unless the user asks for it.

A profile not opened during the first release still has its login in the keyring, and has to sign in again after the second.

## Measured

2026-12-28, in a sandbox with `/.flatpak-info` on a private bus: xdg-desktop-portal 1.22.2, gnome-keyring 51.1 with a scratch keyring, a made-up login, and `xdg-dbus-proxy` 0.1.9 and Debian 12's 0.1.4.

| Case | Result |
|---|---|
| New login | in the encrypted file, nothing of ours in the keyring but the portal's key |
| Login in the keyring already | moved, keyring item gone, read back by two later processes (both proxies) |
| Sign-out | file gone |
| Keyring locked afterwards | reported locked with nothing unlocked, file untouched |
| No portal | keyring, as before |
| Portal that never answers | keyring, 1.5 seconds later |

On Plasma 6, KWallet's service lists the portal's interface, so it passes the check in the section above.

**Not run:** an installed Flatpak, a real login, KWallet's portal end to end, or oo7.

To repeat it, run the ignored test `the_real_portal_opens_the_file_again` in such a sandbox. `CORDIAL_SEALED_TEST_STEP` is `save`, `load` or `erase`.

## Limits

- Going back to an older Cordial signs you out there: it cannot read the file.
- Whoever can run code in the sandbox can still ask the portal for the key. What they lose, after the second release, is everybody else's secrets.
- A backend that returns a `token` is refused, and the keyring stays in use. xdg-desktop-portal does not pass one on.

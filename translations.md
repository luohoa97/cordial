---
title: "Cordial in your language"
description: "Which parts of the launcher are translated, and how to correct them."
icon: "language"
---
The launcher follows your system's language. It has:

| Language | |
|---|---|
| English | The original |
| Russian | AI-written translations, not checked by a native speaker |
| Brazilian Portuguese | AI-written translations, not checked by a native speaker |

Translated so far: the main page and its menus, signing in with the browser, the page shown when Roblox stops unexpectedly, setting up Roblox, the profile dialogs, Report a Problem, and the General, Graphics, Roblox and Version pages of Settings. The FastFlags, Plugins and VR pages, the update window and most error messages are in English, and so is any text that has no translation yet. The game itself uses the language chosen in Roblox.

Logs, `cordial --doctor` and the diagnostics in Report a Problem stay in English on purpose, so that whoever reads your report can help.

## Use another language

Start Cordial with `LANGUAGE` set:

```bash
LANGUAGE=en cordial        # English
LANGUAGE=pt_BR cordial     # Brazilian Portuguese
```

This does nothing where the system language is plain `C`. In the Flatpak, use `flatpak run --env=LANGUAGE=en io.github.luohoa97.Cordial`.

## Correct a translation

If something reads wrong or unnatural, please say so. Open an [issue](https://github.com/luohoa97/cordial/issues) with the text you saw and what it should say. Or edit the file in [`po/`](https://github.com/luohoa97/cordial/tree/main/po) and open a pull request: no programming is needed, and [its README](https://github.com/luohoa97/cordial/blob/main/po/README.md) says how. New languages are welcome too.

Why it works this way: [ADR-107](https://github.com/luohoa97/cordial/blob/main/docs/adr/ADR-107-the-launcher-is-translated-with-gettext.md).

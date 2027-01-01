# ADR-107: The launcher is translated with gettext, and a missing text is English

**Status:** proposed, 2027-01-01.
**Related:** [ADR-055](ADR-055-the-launcher-and-the-runtime-are-two-programs.md), [ADR-104](ADR-104-how-the-flatpak-remote-is-published.md)
**User page:** [Cordial in your language](../translations.md)

## Context

All of the launcher's text was English. Translating it must not make every later change to a text
need a translator.

## Decision

**GNU gettext**, which GTK and libadwaita use for their own text. `po/*.po` is the source, each
package compiles it with `msgfmt` into `<prefix>/share/locale`, and the launcher looks there
relative to its own program, as it does for plugins. The language is the system's, or `LANGUAGE`.

**A text without a translation is shown in English**, and CI does not ask for one. CI only refuses a
file that does not compile or that lost a `{name}`.

**Only some of it, so far**, in Russian and Brazilian Portuguese: the main page and its menus,
browser sign-in, the crash page, setting up Roblox, the profile dialogs, Report a Problem, and the
General, Graphics, Roblox and Version pages of Settings. Still English: the FastFlags, Plugins and VR
pages, the Rosemary and Android VR build lists, the update window, and errors, which are also logged.

**These are AI-written translations, not checked by a native speaker.** The files and the user page
say so and ask for corrections.

**What maintainers read stays English**: logs, `--doctor`, the diagnostics and checks in Report a
Problem, and the details the crash page copies.
`i18n::tr` does nothing until the launcher calls `i18n::init`, so the client and the tests are never
translated either, whatever is installed in `/usr/share/locale`.

**In the Flatpak the catalogs stay in the app** (`separate-locales: false`). By default they become
a second ref, `Cordial.Locale`. A single-file bundle does not contain it, and
`packaging/flatpak-stable.sh` only moves the app's ref to `stable`.

## Consequences

- Packages need `gettext` to build. Running needs nothing new, as the functions are in glibc.
- The template is not committed: it would change with every text. `just translations` makes it when
  it is wanted, with gettext 0.24 or newer, for its Rust support.
- A changed English text loses its translation until somebody does it again. `msgmerge`'s guesses are
  turned off, because a wrong guess looks like a translation.
- Longer words need room. The page already measured its buttons. What is typed in the Join bar did
  not end before a wide button, and now does. While something is typed there, the smallest window in
  Russian is about 450 pixels wide and not 400, because its word for Join is long.
- The sign-in question is what stands between a web page and an account of its choosing
  ([ADR-089](ADR-089-sign-in-with-your-browser.md)). Have that text checked first.

## Alternatives

- **The `gettext-rs` crate** brings 10 MB of gettext's source to call four functions that glibc has.
- **`glib::dgettext`** needs no `unsafe`, but the time played and the NVIDIA hints are in
  `cordial-host-core`, which has no GLib, and finding the catalogs needs `bindtextdomain` anyway.
- **Fluent** is a second format and toolchain beside the one GTK brings, and packagers and
  translators know gettext.
- **Catalogs inside the program** would need no install step, but glibc only reads files.

## Unverified

- The translations, by anybody who speaks the languages.
- Right-to-left languages: there is none yet.

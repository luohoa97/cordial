# Translations of the launcher

One `.po` file per language, in GNU gettext's format. `ru.po` and `pt_BR.po` are AI-written
translations, not checked by a native speaker. Corrections are welcome.

## Correct or translate a text

Edit the `msgstr` under the English `msgid`, by hand or with a program such as Poedit.

- Keep every `{name}` as it is. Its place in the sentence may change.
- Keep the names of things in Roblox (Place ID), programs, commands and settings that are still in
  English (`FastFlags`, `Get it from your Quest`).
- A `_` marks the letter that works with Alt in a menu.
- An empty `msgstr` shows the English text.

To look at it, with gettext installed:

```bash
cargo build -p cordial-shell
packaging/install-translations.sh target
LANGUAGE=ru target/debug/cordial-shell
```

Check a narrow window too: some languages need much more room than English.

## Add a language

```bash
just translations                                           # bring the files up to date
msgfilter -i po/ru.po --keep-header -o po/de.po sed d       # the same texts, not translated
```

Name the file as the locale is named, such as `de.po` or `pt_BR.po`, and correct its header:
`Language`, `Plural-Forms` and who or what wrote it. Every package picks up what is in this folder.
Add the language to `docs/translations.md`.

## Show a new text in the launcher

Use `cordial_shell::i18n`:

```rust
tr("Play")
fill(&tr("Join {game}"), &[("game", &name)])
trn("{n} day ago", "{n} days ago", n)       // and fill() for {n}
```

- The text has to be a literal inside the call, or `xgettext` does not find it. Where a constant is
  needed, mark it with `noop("…")` and call `tr` on it when it is shown.
- Write whole sentences. Do not put one together from pieces.
- Do not use it for logs, `--doctor`, or what is copied into a report.
- `window::alert` logs what it shows, so give it English text marked with `noop`. It translates for the dialog.

Nothing else is needed: until somebody translates it, the text is in English. `just translations`
(gettext 0.24 or newer) adds new texts to the `.po` files and retires old ones. It can wait until
somebody translates.

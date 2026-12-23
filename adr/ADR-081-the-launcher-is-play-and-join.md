---
title: "ADR-081: The launcher is a page with Play and Join"
---
**Status:** accepted, 2026-12-22

## Context

The launcher was one accent-coloured button labelled "Roblox", a caption, and a
row for pasting a link. It did not say which Cordial or which Roblox it was about
to run, and the commit in the header bar was the only version on screen.

## Decision

The page (`crates/cordial-shell/src/landing.rs`) is the name, what is installed,
**Play**, and **Join**, which grows into the field for a link or a place ID.

1. **The page starts nothing itself.** Play activates `win.launch` and Join
   activates `win.join`, so a desktop link, `--play` and a press are one path.
2. **"Stable" means no commit in the build; "Nightly" means there is one.** A
   build of a release tag carries none, which `packaging/version.sh` and the rpm
   spec now honour; they stamped one on releases too. A Flatpak goes by the
   branch in `/.flatpak-info`, because one build can be published as both.
   A Nix build of a release tag still reads "Nightly": a flake is told its
   revision and not its tag.
3. **The commit leaves the header bar, not the window title.** The title, About
   and `--diagnostics` keep the full string that AGENTS.md asks reports to quote.
4. **The date is when Cordial filed the build.** Entries in Roblox's archive are
   dated 1981, and nothing else on disk says when a build came out.
5. **The page is matte and wears Adwaita's own colours**, since 2026-12-23. The
   name is plain text on the window, Play is a `suggested-action` button in the
   system accent, and Join, the search field and the game cards use Adwaita's
   named colours and corner sizes. Light, dark and every accent follow from that
   with no colours of our own. The solid logo (ADR-084) is lit but reflects nothing.

   In 0.37.0 the name was on a blob of paint that changed with the month: the
   accent, teal or sage, and a glossy green in April, August and December. It
   needed three rendered pictures and its own contrast rules, and next to
   libadwaita's header bar and dialogs it looked like another application.
   `CORDIAL_MONTH`, which only chose the paint, is gone with it.

   The logo makes room for the text. The title is sized in pixels where
   everything else follows the desktop's text size: 64 pixels can be read at any
   setting, and at twice that it did not fit.
6. **The logo, the page's icons and the main menu's are drawn in code.** The
   Roblox build button is the exception: it was drawn too, as a download arrow
   with a dot, in 0.37.0, and went back to the desktop's package icon because
   that was preferred. Its other themed icon says a newer build is waiting.
   Elsewhere a themed icon looks different on Breeze and Adwaita, and the
   application icon looked up by name is a page of "missing image" when Cordial
   runs from a build directory.

`chooser.rs` and its `EntrySource` trait are gone. It was the place where
plugin-contributed entries would arrive (ADR-002) and nothing ever did; the
capability in ADR-002 stands and will need a place on this page when it is built.

This replaces the picture of the launcher in ADR-012 and ADR-053, decision 7,
which describe one Roblox button. What they decide, the profile menu in the
header bar and VR living in Settings, is unchanged.

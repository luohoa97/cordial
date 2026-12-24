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
   system accent, and Join, the search field and the games use Adwaita's
   named colours and corner sizes. Light, dark and every accent follow from that
   with no colours of our own. The solid logo (ADR-084) is lit but reflects nothing.

   In 0.37.0 the name was on a blob of paint that changed with the month: the
   accent, teal or sage, and a glossy green in April, August and December. It
   needed three rendered pictures and its own contrast rules, and next to
   libadwaita's header bar and dialogs it looked like another application.
   `CORDIAL_MONTH`, which only chose the paint, is gone with it.

   The title is sized in pixels where everything else follows the desktop's text
   size: 64 pixels can be read at any setting, and at twice that it did not fit.
6. **The logo, the page's icons and the main menu's are drawn in code.** The
   Roblox build button is the exception: it was drawn too, as a download arrow
   with a dot, in 0.37.0, and went back to the desktop's package icon because
   that was preferred. Its other themed icon says a newer build is waiting.
   Elsewhere a themed icon looks different on Breeze and Adwaita, and the
   application icon looked up by name is a page of "missing image" when Cordial
   runs from a build directory.

7. **Without a choice in Settings there are two layouts, and the window's size
   chooses**, since 2026-12-23. The *shelf* has the name and the buttons beside the whole logo, and
   the games played (ADR-083) along the bottom. The *pocket* is one column: logo,
   name, Play, Join, and the last game. It is for a window less than 700 wide or
   600 high, and for a larger one in which large text leaves no room for the
   shelf. The pocket has no setting: a small window is the choice.

   What does not fit in the pocket goes in this order: the last game (in a window
   under about 657 high), the logo's size, the logo (under about 407), and last
   Join moves from under Play to beside it, which only large text can cause in the
   smallest window. Play and Join are always whole. `landing/layout.rs` is the only place that decides any of
   this, from numbers that are the same in both layouts, so that choosing one
   cannot change the choice. Both are the same widgets in other places, so a
   window that is made smaller keeps its focus and an open bar.

   Before, the logo was larger than the window and cut off by its edge, and a
   small window showed less of it.

8. **Three more layouts can be chosen in Settings**, `launcher_layout`, since
   2026-12-23: *sidebar*, *backdrop* and *player card*. The shelf stays the default.
   Their places are in `landing/others.rs`, which says no when one does not fit, and
   then decision 7 applies: in a window under 700 by 600, with text too large, and,
   for the sidebar and the backdrop, before a game was played.

   In the sidebar and the backdrop the page is about one game, so Play joins that
   game, and a button that the shelf does not have, Home, opens Roblox. Everywhere
   else Play opens Roblox. While a link waits, Play opens the link in all of them,
   and Home neither carries it nor uses it up. The sidebar's buttons stay where the
   longest name would put them. Placed under the name, they moved 69 pixels as a
   game was chosen, and a click on Play landed beside it.

   The page goes under the header bar in all three, unless a banner is up. The
   version is left out of the backdrop. On Frostbite days they have its name, icon
   and colours but no sleigh, which belongs to the large logo. The player's name on
   the card is Roblox's public one, asked for by user ID without the account and only
   while a required VPN check passes.

`chooser.rs` and its `EntrySource` trait are gone. It was the place where
plugin-contributed entries would arrive (ADR-002) and nothing ever did; the
capability in ADR-002 stands and will need a place on this page when it is built.

This replaces the picture of the launcher in ADR-012 and ADR-053, decision 7,
which describe one Roblox button. What they decide, the profile menu in the
header bar and VR living in Settings, is unchanged.

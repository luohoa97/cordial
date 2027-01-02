---
title: "ADR-110: Every release carries the function names of its programs"
---
**Status:** proposed, 2027-01-01.
**Related:** [ADR-078](/adr/ADR-078-a-crash-describes-itself) (the addresses), [ADR-101](/adr/ADR-101-log-reports-are-opt-in-and-filtered) (the reports)

## Decision

Beside each package on the release page there is a
`<package file>.symbols.txt.gz`, written by `packaging/symbols.sh`: for each of
Cordial's programs, its GNU build id and then the `nm -n -C` address and name of
every function. Each program logs its build id once, which says which file
answers a report's `cordial-run+0x1234`: search the files for the id, then take
the last address in that program's section that is not above the offset.

A copy that no package claims also logs the top folder it runs from, such as
`/opt`, and nothing below it.

## Why a text file for each package

Each package compiles its own programs, so one release's addresses differ
between the AppImage, the `.deb`, each Fedora's `.rpm`, the Arch package and the
Flatpak. Full debug info is hundreds of megabytes; names and addresses are what
a report needs. The script fails the build when a program has no build id, has
no function names or does not load at address 0.

The Flatpak workflow no longer sets `strip: true`, so that flatpak-builder
writes debug files to read the names from. It spends about a minute and a half
more on each architecture, and the debug extension is still not published.

Packages built elsewhere (the AUR source package, Nix, a checkout) log a build
id that no published file matches.

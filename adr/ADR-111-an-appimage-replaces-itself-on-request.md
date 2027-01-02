---
title: "ADR-111: An AppImage replaces itself, when asked, with what the release workflow signed"
---
**Status:** proposed, 2027-01-02.
**Related:** [ADR-105](/adr/ADR-105-one-shared-job-attaches-and-signs-release-files) (what is signed, and how), [ADR-032](/adr/ADR-032-appimage-build-base-moves-to-ubuntu-24-04), [ADR-068](/adr/ADR-068-cordial-downloads-rosemary) (the other AppImage Cordial downloads)
**User page:** [AppImage](/install#appimage)

## Context

Every other way to install Cordial has a package manager that updates it. An AppImage is a
file the user downloaded, and the launcher's notice could only open the page to download the
next one. Replacing it is replacing a program that runs as the user, so the question is what
makes the new file trustworthy.

A release has a `SHA256SUMS`. On its own it protects against a broken download and nothing
else: whoever can change the AppImage on the page can change the list beside it. ADR-105 already
signs the list, with no key of ours: GitHub tells Sigstore which workflow is running, and Sigstore
issues a certificate that says so.

## Decision

**The Update button downloads, checks and replaces. Nothing happens before it is pressed.** Only
in an AppImage: a `.deb` or `.rpm` without a repository still gets the page.

**The list has to be signed, and the check is in Cordial** (`cordial_update::sigstore`). It works
without asking Sigstore anything, from two public keys in the source: the log's (`rekor.sigstore.dev`)
and the intermediate CA's (`fulcio.sigstore.dev`), both from Sigstore's `trusted_root.json`. It
requires all of these:

1. The log signed the entry, and the entry names this `SHA256SUMS`.
2. The CA issued the certificate, and it was valid when the log took the entry.
3. The certificate's key signed `SHA256SUMS`.
4. The certificate says: GitHub Actions; `attach-to-release.yml` at `refs/tags/v<version>`; a run in
   repository number 1318877553; started for that same tag.

Then the AppImage has to have the SHA-256 the list gives for its exact name, and be a program for
this architecture.

**The repository's number matters as much as the workflow's path.** `attach-to-release.yml` is a
reusable workflow in a public repository, so anybody can call it from theirs, and the
certificate's subject is then identical to ours. (INFERRED from GitHub's `job_workflow_ref` and our own
certificates, where `release.yml` calls it and the subject still names the called file. Not
tried from another repository.) `docs/install.md` and `sign_checksums.sh` checked
only the subject, and now check the repository as well.

**The version is in the signature**, because the tag is. An old release's files put on a newer
page are refused, and so is a version that is not newer than the running one.

**The file:**

- It is downloaded beside the old one as `.<name>.cordial-update`, not executable, and renamed
  over it only after every check. A rename is atomic: there is the old file or the new one.
- It keeps the old file's name and permissions. The name may hold the old version, but menu
  entries and autostart point at it.
- A running Cordial or game keeps the old file open and is not affected.
- It has to be the file Cordial was started from, by device and inode, before and after the download.
- `$APPIMAGE` is inherited, so a packaged Cordial started from another program's AppImage has that
  program's. It counts only if Cordial's own program is inside `$APPDIR`.
- The lock is on the AppImage itself, so two Cordials, or two users, cannot both replace it.

**Every failure keeps the old file, says why and opens the release page.**

**Restarting goes through `systemd-run --user`.** `AppRun` runs Cordial inside bubblewrap, whose
children cannot use the setuid `fusermount` an AppImage mounts itself with. Without systemd, or with
a game running, Cordial says the new version starts next time.

## What this does not protect against

- **Somebody who can push a tag here, or change what the workflow does at one.** Their build is
  signed like any other. So is one made from a compromised dependency or Action.
- **The first download**, which nobody checked unless they followed
  [Check what you downloaded](/install#check-what-you-downloaded).
- **Sigstore or GitHub Actions themselves** issuing a false certificate. The check does not look for
  the certificate in a certificate log or ask the log whether it still has the entry, so it would
  not notice. Somebody watching the logs could.
- **Being told there is nothing new.** The version comes from GitHub's API over HTTPS, unsigned.
  Whoever can answer for GitHub can hide a release, not fake one.
- **A program already running as the user**, which can replace the AppImage without Cordial.

## Alternatives

- **The checksum alone.** What an update must survive is a changed release page, and it does not.
- **The `sigstore` crate.** It brings an async runtime, a second HTTP client and a TUF client, to
  check one signature. `ring` and a DER reader are already here. The price is that keys do not
  refresh themselves: when Sigstore replaces one, or cosign's bundle format changes, updates are
  refused and the page opens, until a Cordial release follows. The CA's certificate ends in October 2031.
  A test checks the bundle v0.37.9 was published with.
- **A signing key of our own**, which ADR-105 turned down for reasons that have not changed.
- **zsync**, which `appimagetool` embeds and `appimageupdatetool` reads. It saves most of a 90 MB
  download, but needs a zsync client, and the result has to be checked the same way.
- **Updating by itself.** Not wanted.

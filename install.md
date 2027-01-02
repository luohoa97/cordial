---
title: "Installing Cordial"
description: "Install Cordial from a Flatpak, AppImage, deb, rpm, Arch package, Nix or source, and get a Roblox build into it."
icon: "download"
---
**Use the Flatpak unless you have a reason not to.** It is sandboxed, updates in
place, and runs on one fixed runtime (GNOME 50), so the GTK, WebKit, Vulkan and
audio libraries are the ones Cordial is tested against. Most compatibility
problems reported with the other formats come from those libraries differing.

## What you need

- **x86-64 Linux, or aarch64.** On ARM, start with the `.deb` if your system can
  install it: it is the package reported playing a game on a Raspberry Pi 5.
  [`multiarch.md`](/multiarch) says what else has been tried.
- **A Wayland session.** Wayland is the primary backend. X11 works too
  ([ADR-024](/adr/ADR-024-x11-is-supported-again)) and is the rougher one:
  what you type into a text box is drawn by a small window laid over the box
  ([ADR-062](/adr/ADR-062-the-x11-editor-is-an-override-redirect-window)),
  which has been tried under openbox, xfwm4, icewm and Xwayland, and not under
  KWin, Mutter's X11 mode or a tiling window manager.
- **A Roblox client.** Cordial ships no Roblox code, APK or assets. Cordial
  (android) uses Roblox's official Android build, which Cordial fetches or you
  supply (below). Cordial (rosemary) uses the macOS client, which Cordial
  downloads for you when you press Play with it chosen
  ([Cordial (rosemary)](/cordial-rosemary)). It needs an x86-64 machine; on
  ARM the choice is greyed out in Settings.

### Getting Roblox's Android build

On first run, press **Download Roblox**; later, the same button is in
**Settings → Version**, under Android. Cordial fetches the newest build from a
mirror, checks that Roblox's own signing certificate signed it, and keeps its own
copy in `~/.local/share/cordial/builds/` (in the Flatpak,
`~/.var/app/io.github.luohoa97.Cordial/data/cordial/builds/`). Why:
[ADR-015](/adr/ADR-015-fetching-the-roblox-build),
[ADR-025](/adr/ADR-025-fetching-from-a-third-party-mirror),
[ADR-054](/adr/ADR-054-cordial-owns-its-roblox-builds).

- **Without a window:** `cordial --update-roblox` does the same from a terminal or a
  script, for a machine nobody sits at (since 0.37.4).
- **Sober is installed:** the first-run screen also offers **Copy Sober's
  build**, and **Settings → Version** has an **Import from Sober** row while Sober
  holds a build Cordial does not. Either copies the files into Cordial's own
  store after the same signature check. Cordial does not change Sober's files
  and does not follow its updates: from then on the build changes when you
  update it in Cordial (**Settings → Version**), not when Sober updates.
- **You have your own APK:** **Settings → Version → Import from a file** copies
  it into the store the same way. Keep `base.apk` and `split_config.x86_64.apk`
  in one folder: on a split build the engine is in the split, and Cordial says
  which file it looked for if it finds none. In the Flatpak the file chooser may
  hand Cordial only the file you picked, so a split build's other half would not
  be seen (INFERRED, not tried): import a single combined APK there, or copy
  Sober's build. To run one APK for a single launch
  without filing it, start Cordial with `CORDIAL_APK=/path/to/base.apk`.
- **Upgrading from an older Cordial:** the first launch files whatever the old
  layout ran (Cordial's own download, Sober's copy, or an APK chosen in Settings)
  into the store, once. An APK chosen in Settings is imported, every profile with
  no pinned version is pinned to it so it keeps running that file, and the saved
  path is cleared.

Each profile runs the newest build in the store (**Latest**) or one version you
pinned on **Settings → Version**. The store keeps the newest build, the one
before it, the last one that loaded, any build a profile is pinned to and any a
client is running; an update removes the rest. **Settings → Version** lists what is kept, where each
build came from, how much disk it takes and which profiles use it, and removes a
build that nothing needs.

### Builds that do not work yet

A new Roblox build can need something Cordial does not have yet. Cordial's developers
list such builds in
[a file on GitHub](https://github.com/luohoa97/cordial/blob/main/known-broken-builds.json),
which Cordial gets each time it checks for a new build. While the newest build is listed,
Cordial does not download it by itself, and **Latest** stays on the last build that
loaded for you. The launcher and **Settings → Version** say so.

- **To run the listed build anyway**, choose it on **Settings → Version**. A build you
  chose yourself is never changed.
- **To turn this off**, use **Avoid builds known not to work**, also there. Cordial then
  does not ask for the file.
- It only helps until Roblox stops accepting the older build, which Cordial cannot see
  coming or prevent.

The file only names versions, so it cannot make Cordial download or run anything.
GitHub sees your IP address and Cordial's version. Why it works this way:
[ADR-106](/adr/ADR-106-a-list-of-builds-known-not-to-work).

### Where the files go

The engine and the game's assets are unpacked next to the build they came from,
and there is nothing to configure for either.

Nothing else is needed to run a package. The Flatpak carries its own toolchain
and libraries.

## Install

Every file on a release page can be verified before you install it; see
[Check what you downloaded](#check-what-you-downloaded).

<Tabs>
<Tab title="Flatpak">


Recommended.

```bash
flatpak install https://luohoa97.github.io/cordial/cordial.flatpakref
```

Or download [that file](https://luohoa97.github.io/cordial/cordial.flatpakref) and open it with
your software centre, such as GNOME Software or Discover (**INFERRED:** only the command was
tried). Either way it adds the `cordial` remote, and
[Flathub](https://flathub.org/) if you do not have it, because the GNOME runtime Cordial needs
comes from there.

Launch it from your application list, or with
`flatpak run io.github.luohoa97.Cordial`.

| To | Run |
|---|---|
| Update | `flatpak update` |
| Uninstall | `flatpak uninstall io.github.luohoa97.Cordial` |
| Uninstall and delete profiles, sign-in and the Roblox builds | `flatpak uninstall --delete-data io.github.luohoa97.Cordial` |

**Branches.** The install above is `stable`, which moves only on a tagged
release. `master` moves on every commit to `main`. The remote once published
only `master`, so an install from before `stable` existed is still on it. To
move it (add `--user` to both if that is how you installed):

```bash
flatpak uninstall io.github.luohoa97.Cordial//master
flatpak install cordial io.github.luohoa97.Cordial//stable
```

To follow `main` on purpose, install `io.github.luohoa97.Cordial//master`.

**The `.flatpak` file** on the
[release page](https://github.com/luohoa97/cordial/releases/latest) installs the
same thing from one download, and `flatpak update` then keeps it on `stable`:

```bash
flatpak install --user ./Cordial-*-x86_64.flatpak    # or -aarch64
```

The files on releases up to 0.36.2 never update and are labelled `master`. If you
installed one, run `flatpak uninstall --user io.github.luohoa97.Cordial//master`
first (drop `--user` if you installed it system-wide). Your profiles are kept.

**Metered connections.** The updater asks NetworkManager whether your connection
is metered, which the Flatpak is allowed to do. Yes, a guess of yes, and no answer
at all count as metered; no and a guess of no do not. On a metered connection no
Roblox build is downloaded in the background unless you turn on *Download on
metered connection*. Downloads you start yourself are unaffected.

The [Flatpak workflow](https://github.com/luohoa97/cordial/actions/workflows/flatpak.yml)
publishes only on a green run, so a red run on `main` means the remote is still
serving the previous build.


</Tab>
<Tab title="AppImage">


One file, any distribution, nothing installed system-wide. Download
`Cordial-<version>-x86_64.AppImage` (or `-aarch64`) from the
[releases page](https://github.com/luohoa97/cordial/releases):

```bash
chmod +x Cordial-*.AppImage
./Cordial-*.AppImage
```

**App menu and the website's Play button.** On first start the AppImage asks
whether to add itself to your app menu, which also makes Play on roblox.com open
it instead of any other app, such as Sober. The switch is **Settings → General → Show in the app menu**; turn it off to
remove the entry, for example before deleting the file or installing a package of
Cordial. If you move or replace the AppImage, start it once by hand so the entry
follows it.

It carries GTK4, libadwaita, WebKitGTK and its TLS module, and uses your
system's graphics drivers and the `libwayland-client` they link. Delete the file
to remove it; profiles stay in `~/.local/share` until you delete them. It needs
FUSE; if it refuses to start, run it with `--appimage-extract-and-run` to unpack
to a temporary directory instead.

To update, press **Update** in the launcher's header bar when it says there is a
new version. Cordial downloads it, checks that this project's release workflow
signed it, and puts it in place of the file you started, under the same name. A
game that is running is not disturbed. If anything goes wrong the old file stays and
the release page opens. This needs the file to be somewhere you can write. What the
check covers and what it does not:
[ADR-111](/adr/ADR-111-an-appimage-replaces-itself-on-request).

Cordial 0.37.9 and older does not have the button. For those, or to download only
what changed, run
[appimageupdatetool](https://github.com/AppImage/AppImageUpdate/releases) on the
file. It downloads only what changed and puts the new version beside the old one,
under its own name. If it says it could not find update information, your copy is
from before this was added: download the new version by hand once.

```bash
./appimageupdatetool-x86_64.AppImage Cordial-<version>-x86_64.AppImage
```

**On Ubuntu 24.04 and newer, use the `.deb` or the Flatpak.** The AppImage's web windows, some
sign-in checks among them, need unprivileged user namespaces, which Ubuntu
restricts by default. Where they are refused Cordial tells you instead of opening
one, and `--doctor` has a line about it. HTTPS also needs
`/etc/ssl/certs/ca-certificates.crt`, which a Fedora upgraded to 44 can lack. No
built image has been tested signing in. The Flatpak is unaffected. Background:
[ADR-032](/adr/ADR-032-appimage-build-base-moves-to-ubuntu-24-04).


</Tab>
<Tab title="Hearing about new versions">


Nothing updates an AppImage, or a `.deb` or `.rpm` installed without a
repository, so the launcher puts a small **Update** button in its header bar when
GitHub has a newer release. In an AppImage it installs the new one, as above.
Elsewhere it opens the download page. **Skip This Version** hides it until the next one. It asks GitHub once a day (GitHub sees your IP
address) and says nothing when offline. Turn it off with **Settings → General →
Tell me about new versions**. Flatpak, Arch, Nix and repository installs never
ask.


</Tab>
<Tab title="Debian / Ubuntu">


The `.deb` on the [release page](https://github.com/luohoa97/cordial/releases/latest)
installs with no repository:

```bash
sudo apt install ./cordial_*_amd64.deb     # or _arm64.deb
```

<Warning>

**The package loosens an Ubuntu security restriction.** Ubuntu 24.04 blocks user
namespaces, because they have been used in attacks on the kernel. The sandbox around
Roblox's web pages and around plugins needs one, so the package installs an AppArmor profile,
`/etc/apparmor.d/cordial`, that allows it. **Any program already running as you can use this
profile to get user namespaces**, even while Cordial is closed. A stock Ubuntu 24.04 has
other profiles that allow the same, so this matters most if you have removed those.

</Warning>

Cordial 0.37.8 and older does not have the profile.

To keep the restriction, run this. Roblox's web windows, some sign-in checks among
them, then do not open, and Cordial says so:

```bash
sudo ln -s /etc/apparmor.d/cordial /etc/apparmor.d/disable/
sudo apparmor_parser -R /etc/apparmor.d/cordial
```

Removing Cordial unloads the profile, and `sudo apt purge cordial` deletes it too.
Background: [ADR-108](/adr/ADR-108-an-apparmor-profile-in-the-deb).

Cordial's own apt repository keeps you current through `apt upgrade`. It is
Cordial's repository, not a package in Debian or Ubuntu
([design note](https://github.com/luohoa97/cordial/blob/main/docs/design/apt-repository.md)):

```bash
sudo install -m 0755 -d /etc/apt/keyrings
sudo curl -fsSL https://luohoa97.github.io/cordial/apt/cordial-archive-keyring.gpg \
    -o /etc/apt/keyrings/cordial-archive-keyring.gpg
echo "deb [signed-by=/etc/apt/keyrings/cordial-archive-keyring.gpg] https://luohoa97.github.io/cordial/apt stable main" \
    | sudo tee /etc/apt/sources.list.d/cordial.list
sudo apt update
sudo apt install cordial
```

`sudo apt remove cordial` uninstalls; profiles stay in `~/.local/share`. Check
the key against its fingerprint before trusting it, see
[Check what you downloaded](#check-what-you-downloaded).


</Tab>
<Tab title="Fedora / RHEL">


The `.rpm` on the [release page](https://github.com/luohoa97/cordial/releases/latest)
installs with no repository:

```bash
sudo dnf install ./cordial-*.x86_64.rpm    # or .aarch64.rpm
```

**Fedora 44 and 45 have builds.** The `.fcNN` in the filename is the Fedora
release it was built for: pick yours. The repository is split by
`$releasever`, so on any other release the command below returns a 404 rather
than installing a build meant for a different Fedora. That is by design, not a
bug to report ([design note](https://github.com/luohoa97/cordial/blob/main/docs/design/rpm-repository.md)).

Cordial's own dnf repository, on Fedora 44 or 45:

```bash
sudo curl -fsSL https://luohoa97.github.io/cordial/cordial.repo \
    -o /etc/yum.repos.d/cordial.repo
sudo dnf install cordial
```

Check the key first, see [Check what you downloaded](#check-what-you-downloaded).


</Tab>
<Tab title="Arch">


Install the package from the [release page](https://github.com/luohoa97/cordial/releases/latest).
It is built by the same `makepkg` run an AUR user would do, and needs no key:

```bash
sudo pacman -U cordial-*-x86_64.pkg.tar.zst
```

Arch is x86-64 only; Arch Linux does not build for aarch64.

Or from the AUR, with a helper such as `yay`:

```bash
yay -S cordial-bin
```

`cordial-bin` repackages the release-page package. `cordial` builds the same
release from source, and `cordial-git` builds the latest `main`. Only one of the
three can be installed. They are updated by hand and can lag behind a release.

Cordial's own pacman repository. Import its key, then add the stanza to
`pacman.conf`:

```bash
curl -fsSL https://luohoa97.github.io/cordial/arch/cordial-archive-keyring.asc \
    | sudo pacman-key --add -
sudo pacman-key --lsign-key C82BBD7D82744F804A68DA8B3A69D3241BA6288F
```

```ini
[cordial]
Server = https://luohoa97.github.io/cordial/arch/$arch
SigLevel = DatabaseRequired PackageNever
```

The database is signed and the packages are not, which is what
`DatabaseRequired PackageNever` says
([design note](https://github.com/luohoa97/cordial/blob/main/docs/design/pacman-repository.md)). **INFERRED:** `pacman -Sy` and
this `pacman.conf` stanza have not been run; the `SigLevel` line comes from
`pacman.conf(5)`.


</Tab>
<Tab title="Nix">


The flake provides a package for x86-64 Linux and needs Nix 2.27 or newer. To run it without installing:

```bash
nix run 'git+https://github.com/luohoa97/cordial'
```

Use `git+https`, not `github:`, which [cannot fetch submodules](https://github.com/NixOS/nix/issues/14982).

To install it system-wide on NixOS, add the flake to your inputs and put the package in `environment.systemPackages`, for example:

```nix
{
  inputs = {
    nixpkgs.url = "https://channels.nixos.org/nixos-unstable/nixexprs.tar.zst";

    cordial = {
      url = "git+https://github.com/luohoa97/cordial";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, cordial, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      modules = [
        {
          environment.systemPackages = [ cordial.packages.x86_64-linux.default ];
        }
      ];
    };
  };
}
```

Games launch on both Cordial (android) and Cordial (rosemary) on NixOS. The Rosemary AppImage carries its own glibc, so it doesn't require `nix-ld`.


</Tab>
<Tab title="From source">


You do not need this to run Cordial. Build from source if you are changing it,
want your own patches in, or would rather not extend trust to a remote signed by a
key held as a CI secret.

```bash
git clone --recursive https://github.com/luohoa97/cordial
cd cordial
cargo build --release
```

You need:

- **Clang.** AOSP bionic uses C11 `_Atomic` inside C++ headers and GCC rejects it.
- **GTK4 (4.12 or newer) and libadwaita (1.5 or newer) development packages.**
  Fedora: `dnf install gtk4-devel libadwaita-devel`. Debian/Ubuntu:
  `apt install libgtk-4-dev libadwaita-1-dev`. Arch: `pacman -S gtk4 libadwaita`.
- **Boost's headers**, only for Play in VR, which a plain `cargo build` leaves
  out: build with `--features cordial-runtime/vr` and install `boost-devel`,
  `libboost-dev` or `boost`. It is for dynarmic, the VR mode's translator, which
  `--recursive` fetches. Every package built from this repository's recipes has
  VR turned on; the unsubmitted nixpkgs draft in `packaging/nix/` pins v0.23.2,
  which predates the feature, and does not name it.
- **PipeWire's development headers** (`pipewire-devel`, `libpipewire-0.3-dev`),
  optional. With them the build includes the OpenSL ES audio backend; without
  them there is no sound and everything else works. `libpipewire-0.3.so` is
  loaded at run time, never linked, so a build made with the headers still runs
  on a machine that only has the runtime library, or neither.
- **gettext**, optional, for the launcher in your language.
  `packaging/install-translations.sh target` puts the
  [translations](/translations) where a build in `target/` finds them.

To build the Flatpak yourself, which produces what the remote serves, no
submodules needed:

```bash
git clone https://github.com/luohoa97/cordial
cd cordial
packaging/build-flatpak.sh --install
```

If you change a dependency, run `python3 packaging/cargo-sources.py` in the same
commit as the `Cargo.lock` change, or the Flatpak build fails with
`no matching package`
([issue #3](https://github.com/luohoa97/cordial/issues/3)).


</Tab>
</Tabs>

## Check what you downloaded

Files on a release page and the package repositories are verified differently.

<Accordion title="Release-page files (cosign)">


Every release page has a `SHA256SUMS` listing its packages, and a
`SHA256SUMS.cosign.bundle` signing that list. The signature is keyless: there is
no Cordial signing key to trust or lose. It proves the list came out of this
repository's own release workflow at that tag. Install
[cosign](https://docs.sigstore.dev/cosign/system_config/installation/), put both
files beside your download, then:

```bash
cosign verify-blob \
  --bundle SHA256SUMS.cosign.bundle \
  --certificate-identity-regexp '^https://github\.com/luohoa97/cordial/\.github/workflows/attach-to-release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-repository luohoa97/cordial \
  SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
```

You want `Verified OK` from the first command and `OK` beside your file from the
second. Older releases have a `.cosign.bundle` beside each file instead: give the
first command that bundle and that file, and skip the second.

**Do not drop the three `--certificate-*`
flags.** Without them cosign confirms that somebody signed the file, which is not
the question you are asking. Without the last one, a file signed by somebody else's
copy of this project's workflow would pass. Every signature is recorded in Sigstore's public
transparency log.

This covers the release page only. The Flatpak remote and the apt, dnf and
pacman repositories use OpenPGP keys, below.


</Accordion>

<Accordion title="Flatpak remote key">


The published `cordial.flatpakref` and `cordial.flatpakrepo` carry a GPG key, and the
repository summary has a detached signature, so `flatpak install` checks the download was signed by
it. Fingerprint:

```text
8364 5E9B 8F6C 4B29 227D  4629 4310 E617 967A BDD8
```

**A remote added while it was unsigned stays unverified.** Flatpak recorded
`gpg-verify=false` then, and a later signed definition does not change it. If you
added the remote before the key existed, remove it with `flatpak remote-delete cordial` and
add it again:

```bash
flatpak remote-add cordial https://luohoa97.github.io/cordial/cordial.flatpakrepo
```

**INFERRED:** the fingerprint was read from the published file on 2026-09-30, not
confirmed out of band. That day `summary.sig` was published and `ostree remote
refs` verified the summary against the key in a throwaway repository;
`flatpak install` was not run against it.

A signature does not make GitHub Pages trustworthy: whoever holds the private
key, a repository secret, can sign anything. That is a weaker arrangement than
Flathub's, and if you would rather not extend that trust, build from source.
Cordial is not on Flathub and, on its current generative-AI policy, cannot be; the
remote is the distribution channel, not a stopgap
([why](https://github.com/luohoa97/cordial/blob/main/docs/HANDOVER.md#flathub-and-why-it-is-not-the-plan),
[signing procedure](https://github.com/luohoa97/cordial/blob/main/docs/design/flatpak-remote-signing.md)).


</Accordion>

<Accordion title="apt repository key">


```bash
gpg --show-keys --with-fingerprint /etc/apt/keyrings/cordial-archive-keyring.gpg
```

```text
E6BE 3043 5BD6 3471 FD1A  B331 DC05 1D16 7161 8AA6
```

`dists/stable/InRelease` carries an OpenPGP signature from this key. **INFERRED:**
the fingerprint was read from the published keyring on 2026-09-30, not confirmed
out of band. `InRelease` verified against that keyring; `apt install` was not
run.


</Accordion>

<Accordion title="dnf repository key">


```bash
curl -fsSL https://luohoa97.github.io/cordial/rpm/RPM-GPG-KEY-cordial | gpg --show-keys
```

```text
E5FA CC1B D170 8EC9 4FFF  5817 FDD1 0A8B 6D7F 10B9
```

The `.repo` file sets `repo_gpgcheck=1` and `gpgcheck=0`: each release
directory's `repodata/repomd.xml` is signed, not the individual `.rpm`
([design note](https://github.com/luohoa97/cordial/blob/main/docs/design/rpm-repository.md)). **INFERRED:** the fingerprint was read
from the published site on 2026-09-30, not confirmed out of band.
`rpm/44/x86_64/repodata/repomd.xml.asc` verified against it; `dnf install` was
not run.


</Accordion>

<Accordion title="pacman repository key">


Fingerprint, as used in the `pacman-key --lsign-key` command above:

```text
C82BBD7D82744F804A68DA8B3A69D3241BA6288F
```

**INFERRED:** read from the published keyring on 2026-09-30, not confirmed out of
band. `cordial.db.sig` verified against it. The release-page package needs no key
at all, see the cosign section.


</Accordion>

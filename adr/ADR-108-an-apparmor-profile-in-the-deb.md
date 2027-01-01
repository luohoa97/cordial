---
title: "ADR-108: The .deb installs an AppArmor profile, so Roblox's web pages open on Ubuntu 24.04"
---
**Status:** proposed, 2027-01-01.
**Extends:** [ADR-032](/adr/ADR-032-appimage-build-base-moves-to-ubuntu-24-04) (what the restriction does to a web window)
**Related:** [ADR-003](/adr/ADR-003-plugin-isolation), [ADR-018](/adr/ADR-018-plugin-sub-sandboxing) (plugins use the same bubblewrap)
**User page:** [Debian / Ubuntu](/install#debian--ubuntu)

## Context

WebKitGTK runs pages in bubblewrap, which needs a user namespace in which it has
capabilities. Ubuntu 24.04 gives those only to programs with an AppArmor profile that
allows it, and has none for bubblewrap. So no Roblox web page opened there, some
sign-in checks among them.

## Decision

The `.deb` installs `/etc/apparmor.d/cordial` (`packaging/deb/apparmor`).

**This loosens a system restriction.** Ubuntu added it because user namespaces let an
ordinary program reach kernel code that only root could reach before, and that code has had
exploitable bugs. **Any program already running as the user can use this profile to get a user
namespace with every capability in it**, whether or not Cordial is running. The profile is not
limited to Cordial in that sense, and cannot be (see below). No system setting is changed.

Who gets what when nobody is trying to get round it:

| Profile | Runs under it | User namespaces |
|---|---|---|
| `cordial` | `/usr/bin/cordial-run`, `cordial-session` and `cordial-shell` | refused |
| `cordial-bwrap` | `/usr/bin/bwrap`, only when one of those starts it | allowed |
| `cordial-sandboxed` | what that bubblewrap starts: pages and plugins | refused |

Everything else Cordial starts is as it was: a browser gets its own profile or none.
`cordial-bwrap` is Ubuntu's own `bwrap-userns-restrict`, which 26.04 applies to every
bubblewrap on the system.

The launcher is covered because `--doctor` runs there and asks the same question
as the game.

`cordial-session` is covered because it starts the plugins of a game run through Rosemary.
Where its bubblewrap is refused, they run with no operating system sandbox, only Deno's
permissions and the broker.

**What another program can take, and why no rule stops it.** All of these worked on 24.04 from
an ordinary program:

- `aa-exec -p cordial-bwrap` starts any program under the profile. AppArmor lets a program with
  no profile change to any other, and a profile cannot refuse that.
  `kernel.apparmor_restrict_unprivileged_unconfined=1` does, but 24.04 leaves it at 0.
- A program can join the namespace of a running bubblewrap, and is then not under these
  profiles at all. The namespace can be opened through `/proc`, or a program inside the
  sandbox can hand it out over a socket.

So `cordial-bwrap` has no shorter list of capabilities and no rule against `ptrace`. Neither was
tried: a program that joins is not under the profile, and the socket needs no `ptrace` access
(`INFERRED`).

**A stock 24.04 already allows the same.** Its `apparmor` package has 91 profiles that allow
user namespaces, for programs that need not be installed. `aa-exec -p chrome` gave an ordinary
program a namespace with every capability on a machine without Chrome. On 26.04 the sysctl is
set, and joining a namespace of the system's own bubblewrap worked. So this profile gives
such a program nothing new there. It does on a machine whose administrator has removed those,
or has set the sysctl above, which stops `aa-exec` and not the joining. They should
[turn the profile off](/install#debian--ubuntu).

**What is tightened is the sandbox's inside**, where a hostile page or plugin would be.
`cordial-sandboxed` is narrower than Ubuntu's equivalent. Measured with one program in
bubblewrap, under Ubuntu's rules and then these:

| | Ubuntu's rules | `cordial-sandboxed` |
|---|---|---|
| Another user namespace | allowed | refused |
| Sockets: IPv4, IPv6, netlink with netfilter, vsock, AF_ALG | allowed | refused |
| POSIX message queues | allowed | refused |
| Unix sockets, files | allowed | allowed |

On 24.04 and 26.04. Debian 13's kernel refuses the same sockets, and not the message queues.

WebKitGTK's own system call filter may refuse pages some of this already. Plugins have none.
GStreamer's plugin scanner is refused a netlink socket, which it uses to find video decoding
hardware, so a video may be decoded in software (`INFERRED`).

`cordial` restricts nothing but namespaces. It is not a sandbox for Cordial.

**Installing.** The profile is a conffile, so an administrator's changes survive an
upgrade. `postinst` loads it where AppArmor is on, and a failure there does not fail the
install. Removing the package unloads it, and a purge deletes it. Where there is no AppArmor
the file does nothing. AppArmor 3 cannot read it, so the package now asks for glibc 2.39,
which its programs need anyway and which no Debian or Ubuntu release with AppArmor 3 has.

## Measured

Virtual machines from the distributions' cloud images. The package was the `.deb` CI built
from `main` at 524bc629 with these files added. A page was opened by a Python program
installed in place of `cordial-run`, using the distribution's WebKitGTK:

| | with the profile | with it unloaded |
|---|---|---|
| Ubuntu 24.04, AppArmor 4.0.1, restricted | page loads and runs its script | process ends, SIGTRAP |
| Ubuntu 26.04, AppArmor 5.0.2, restricted | page loads | page loads |
| Debian 13, AppArmor 4.1.0 | page loads | page loads |

On 24.04, with the profile loaded: `--doctor` went from a warning to `ok`; `cordial-run`
was refused a namespace of its own; the same bubblewrap started from a shell, with no attempt
to get round it, was still refused; and Deno ran in it with a plugin's arguments.

Also on 24.04: an upgrade from a package without the profile, an upgrade with a changed one,
a remove, a reinstall, a purge, a reboot, a profile the administrator had disabled, and an
install with no AppArmor tools. These were tried before `cordial-sandboxed` was tightened.

In the game, signed out, on GitHub's Ubuntu 24.04 runner with the restriction on, with
the `.deb` CI built from this change and a new runner for each run
([run](https://github.com/luohoa97/cordial/actions/runs/53102849276), from a temporary commit
since removed). Clicking Terms:

- with the profile, the window opened and loaded Roblox's help site, and the game was still
  running 15 seconds later (2 of 2). The page was Cloudflare's "Verify you are human", which
  that site shows to CI's addresses, so the article itself was not seen;
- with it unloaded, no window opened and the game showed its message (2 of 2).

`tools/signed-out-client.py` passed under the profile (1 of 1), and the kernel logged no denial
for Cordial in any of the five. An earlier run with Ubuntu's looser inner profile gave the same
five results. Another put three starts on one runner. The second,
without the profile, and the third, with it, stopped drawing at the landing page. Why is not
known.

`release.yml` checks each x86-64 `.deb` on a stock Ubuntu 24.04 runner: `--doctor` has to say
that web windows can open with the profile and cannot without, and a purge has to unload it. It also checks that
`cordial-session` runs under `cordial`. A plugin started by it on such a system has not been
measured.

## Alternatives

- **`flags=(unconfined)` with `userns`**, as Ubuntu does for its browsers. Three lines, but
  Cordial and everything it starts would get namespaces.
- **Ubuntu's `bwrap-userns-restrict` itself.** It applies to every program's bubblewrap.
- **Turning off the sysctl, or WebKitGTK's sandbox.** The first is for the whole system, and
  the second gives Roblox's pages the user's own files.
- **A profile for the AppImage.** It has no fixed path and installs nothing.

## Unverified

- The profile on aarch64. The package builds and installs there.
- A game joined while signed in under the profile, and a graphics card's driver under it.
- Finishing a sign-in check in a window opened this way.
- Linux Mint and other distributions based on Ubuntu 24.04.

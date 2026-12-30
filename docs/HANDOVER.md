# Handover

Things that are true, cost somebody time to establish, and are not obvious from
the tree. Start with [AGENTS.md](../AGENTS.md); what is open is in
[NEXT.md](NEXT.md).

Unconfirmed threads, recorded in [analysis/handover.md](analysis/handover.md)
and not re-checked: the fullscreen content offset, wrong textures and fonts,
Shift+F5 not opening the stats menu, and why Roblox reports a client-integrity
problem. That file also holds the VR routes, voice, `onFlagsFailed`, rbx-storage
and the ADR index as of 2026-09-30.

## Releases, and how they reach people

State on 2026-09-30: 0.20.1 is the latest release and everything below is
current at it. The release pages run v0.2.0 to v0.20.1 (`gh release list`).
v0.6.0 is a tag with no release page. Notes for 0.8.0 onward are in
`docs/releases/`; 0.7.0's exist only on its release page, and `CHANGELOG.md`
stops at 0.6.0 by design.

| Route | State | Follows |
|---|---|---|
| Flatpak remote (`cordial`, on GitHub Pages) | Signed. `stable` exists and is the default, for x86_64 and aarch64. | `stable` moves only on a release commit; `master` moves on every push to `main` |
| apt, dnf (Fedora 44 and 45), pacman repositories | Published and signed, on the same Pages site under `/apt/`, `/rpm/`, `/arch/`. At 0.20.1 on 2026-09-30: the apt `Packages` file, the dnf `repomd.xml` (with its `.asc`) and the pacman `cordial.db` (with its `.sig`) were fetched and read; no package was installed from them. | Tags only |
| GitHub release assets | AppImage (with a `.zsync` for updaters), `.deb`, `.rpm`, `.pkg.tar.zst` and the Flatpak bundle, with one `SHA256SUMS` and its keyless Sigstore `.cosign.bundle` | Tags only |
| AUR | Pushed by hand, and lags. See below. | Whatever was last pushed |

### Cutting one

[`docs/releases/README.md`](releases/README.md) is the procedure and it is
accurate. The parts that matter to a new maintainer:

- **The version lives in six files.** 40a42a5 ("Cordial 0.20.1") is the worked
  example: `Cargo.toml`, `Cargo.lock`, `docs/releases/v0.20.1.md`,
  `packaging/aur/cordial/PKGBUILD`, its `.SRCINFO`, and the newest `<release>`
  in `packaging/io.github.luohoa97.Cordial.metainfo.xml`. CI checks two of
  them; v0.15.1 was tagged with four done and went red.
- **`docs/releases/vX.Y.Z.md` is the body of the GitHub release page.**
  `.github/workflows/attach-to-release.yml` creates the release from that file
  (`--notes-file`) if nothing has created it yet, and refuses rather than fall
  back to a list of commit subjects. So the notes must exist before the tag.
- **`packaging/aur/cordial-bin/` is bumped afterwards, in its own commit**,
  because its PKGBUILD pins the release asset's sha256, which does not exist
  until CI has built the package. The same commit gives `cordial` the tag's
  checksum, so never move a tag afterwards. The commands are in
  `packaging/aur/PUBLISHING.md`.
- **Tagging is what publishes apt, dnf and pacman.** A push to `main` builds
  them and the publishers skip on purpose.
- **The Flatpak `stable` channel is the exception, and it is published by the
  main-branch run, not the tag run.** The `github-pages` environment has a
  deployment branch policy naming `main` only, so a tagged deploy is refused.
  The `merge` job asks the remote whether a `v*` tag sits on the commit it
  built (step "Work out which release tag this commit carries"), late, after
  every build has finished, and `packaging/flatpak-stable.sh` then points
  `stable` at that build or carries the live one forward. So push `main` and
  the tag together, and do not expect `stable` to move from a tag pushed alone.
  The script never moves `stable` to a lower version than the one live. Do not
  fix this by gating the deploy on tags; v0.6.0 is the run that showed why.
  If a run warns that the newest tag is ahead of `stable`, the run that built
  that tag was dropped from the queue; `gh run rerun` it.
- **Do not push to `main` again while the release runs are going.** Each push
  cancels the previous run through its concurrency group, and a list full of
  `cancelled` reads like breakage.

### The Flatpak pipeline

`.github/workflows/flatpak.yml`, three jobs. `build` is a matrix of
`ubuntu-latest` (x86_64) and `ubuntu-24.04-arm` (aarch64), each producing its
own OSTree repository and a bundle. `merge` combines the two repositories,
decides `stable` from the live site (`packaging/flatpak-stable.sh`), rewrites
and signs the summary, assembles the Pages tree and, on `main` with the
repository variable `PUBLISH_PAGES` set to `true`, deploys it. It holds the
`flatpak-pages` concurrency group for all of that, so the read of the live
site and the replacement of it are one critical section. The Pages site also
carries `/apt/`, `/rpm/` and `/arch/`, assembled from the latest successful
`apt.yml`, `yum.yml` and `pacman.yml` runs, so those trees lag by one push.
`publish` runs on tags and attaches the bundles through `attach-to-release.yml`.

Pages has no incremental publish, which is why carrying `stable` forward is a
step at all: without it the first ordinary push after a release would delete
the release channel. It used to happen in `build` at the start of a run, and on
2026-10-15 a run that began before 0.28.0 deployed thirty seconds after the
0.28.0 run and put `stable` back at 0.27.0.

Two failures on 2026-09-29, both fixed on `main` and both worth knowing because
neither showed as a code problem:

- **fc04d22.** 0.19.0's `cordial-debug` pacman package was over Pages' 100 MB
  per-file limit, so the payload check failed on every run from 2026-09-28 and
  the remote stopped updating. Users saw `flatpak update` find nothing until
  0.20.1. `pacman.yml` now leaves `-debug` packages out of the repository
  (they stay on the release page), and `flatpak.yml` drops `/arch/` with a
  warning instead of failing if a file that size ever reaches it.
- **2050e35.** Carrying `stable` forward pulls it as a `pages-live:` remote
  ref and left that ref behind; the merge's `pull-local` then failed with
  "Invalid ref name", so no untagged run could publish once `stable` existed.
  The carry-forward now deletes the remote ref and the merge pulls named refs
  only. That commit says it was checked against throwaway local repositories
  and not yet in CI; main runs since then have passed, apart from the flake described next.

One more, found afterwards. Run 36518320870 (the commit that bumped
`cordial-bin`) failed in `merge`, step "Report the payload size": a diagnostic
`find | sort -rn | head -5` under `set -o pipefail` printed `sort: fflush
failed: Broken pipe` and exited 2, because `head` closed the pipe early. Runs
36555156089 and 36563959547 passed on the same tree, so it is an intermittent
race and not a payload problem. It could have cost a release its Pages deploy.
The workflows now use `sed -n 1,5p` for these listings (commit "Workflows: stop
early-closing pipes failing under pipefail"); until that is pushed and has run
in CI, it is fixed in the tree and unobserved in the pipeline.

### The signing keys

Four separate GPG keys sign the four repositories: Flatpak, apt, rpm and
pacman. Separate on purpose, so one leaked secret does not compromise all
four. Each private half is a repository secret (`FLATPAK_GPG_PRIVATE_KEY`,
`APT_GPG_PRIVATE_KEY`, `RPM_GPG_PRIVATE_KEY`, `ARCH_GPG_PRIVATE_KEY`, each
with a `*_GPG_KEY_ID` beside it). Read from the published keys on 2026-09-30,
all four were created 2026-08-30 and **all four expire on 2028-08-29**:

| Key | Fingerprint |
|---|---|
| Flatpak | 8364 5E9B 8F6C 4B29 227D 4629 4310 E617 967A BDD8 |
| apt | E6BE 3043 5BD6 3471 FD1A B331 DC05 1D16 7161 8AA6 |
| rpm | E5FA CC1B D170 8EC9 4FFF 5817 FDD1 0A8B 6D7F 10B9 |
| pacman | C82B BD7D 8274 4F80 4A68 DA8B 3A69 D324 1BA6 288F |

**GitHub secrets are write-only.** They can be replaced and never read back, so
if the private halves exist only as secrets, nobody can recover them, and a new
maintainer cannot rotate anything gracefully. Where the offline copies are is
not recorded anywhere in this repository, and this page does not guess: **ask
the maintainer**, and write the answer here. What happens to users when a key
expires is `INFERRED` (signature checks start failing until they fetch a new
key); nobody has run it. The generation and rotation procedures are in
`docs/design/flatpak-remote-signing.md`, `apt-repository.md`, `rpm-repository.md`
and `pacman-repository.md`. Those notes' later paragraphs still describe the
time before the keys existed; their "The key" sections are current.

### The AUR

`cordial`, `cordial-bin` and `cordial-git` on the AUR are maintained by
`taxin-404` and co-maintained by `LimesKey`. They are meant to mirror
`packaging/aur/`. `aur-push.yml` only previews until it is given a key, so they
are pushed by hand with `packaging/aur/push.sh`. `packaging/aur/PUBLISHING.md`
is the procedure.

### Secrets and repository settings

Anyone with write access can read every Actions secret, the Cloudflare deploy
token and the Discord webhook included, by editing a workflow. Keep write access
to people you trust.

`publish-arch-packaging.yml` passes without updating anything: it skips its push
while `PACKAGING_REPO_TOKEN` is not set, and on 2026-12-29 it was not. Until then
`luohoa97/cordial-pkgbuild` keeps the release it last held.

GitHub Actions are pinned to commit SHAs and nothing updates them: Dependabot is
not configured.

### The Rosemary fork

Cordial downloads Rosemary from `luohoa97/rosemary`, branch `cordial`, a patch
series on `microlift/rosemary`. `cordial-release.yml` there builds the AppImages.
`cordial-upstream-sync.yml` rebases it weekly, opening a pull request when the
rebase is clean and an issue naming the patch when it is not. Both repositories
are in the original author's account, and the download is only as trustworthy as
who can publish releases there
([Sigstore review](analysis/rosemary-sigstore-review.md)).

## Per-profile network egress (ADR-016), and what is still missing

A profile's `network.json` can now say `"mode": "vpn-required"`, which refuses
to start the client at all unless the profile's own `check` command exits zero and reports traffic actually
passing — checked at both the shell's `launch.rs` and `cordial-run`'s own
`main`, so starting the client directly cannot skip it. Read ADR-016 before
touching any of this; the short version is below, with what to trust and what
not to.

**What this actually guarantees, and does not.** A `vpn-required` profile will
never make even Cordial's own client-settings request on the machine's
ordinary route while believing itself protected. It does **not** isolate two
profiles running at once from each other — a machine-wide tunnel is one, global,
machine-wide route, and ADR-012's own two-windows-at-once case means a second
profile running alongside a `vpn-required` one shares whatever route is
active, VPN or not. Read the mechanism's name literally: a launch gate, not a
sandbox.

**Why it stops at a gate rather than a namespace, and this is the load-bearing
fact for whoever picks this up next.** the VPN wrapper this originally brokered drove a client
which brings its tunnel up as a NetworkManager connection — confirmed by
reading that client, not assumed. NetworkManager is a
system service in the host's own network namespace, so the interface it
creates lands there regardless of which namespace the command that asked for
it was run inside. bringing such a tunnel up under `ip netns exec cordial-<profile>` would not produce
a namespace-scoped tunnel; it would produce the same machine-wide one such a
client always produces. A real per-profile tunnel needs a client (or something
alongside it) to hand over the WireGuard parameters an established connection
negotiated, so a second, namespace-local interface can be brought up directly
with `wg-quick`, bypassing NetworkManager entirely. Nothing in the client
this was written against exposed
that today. **This is the concrete next step**, not "make the namespace work"
in the abstract — the namespace mechanics themselves (veth, routing, `ip netns
exec`) are ordinary and not the hard part; extracting a usable tunnel
definition out of a NetworkManager-managed Proton connection is.

**`unshare --net -- ip link` fails with `Operation not permitted` in an
ordinary unprivileged shell** — measured directly, on the machine this was
written on, not assumed from `CAP_NET_ADMIN` documentation. Building the
namespace path also means deciding how Cordial's packaging (Flatpak in
particular) gets that capability at all, which ADR-007's existing argument
against broad sandbox permissions bears on directly.

**`INFERRED`, and deliberately not leaned on:** whether Roblox's own curl
usage inside the engine honours `http_proxy`/`HTTPS_PROXY` is unresolved —
the structural path for it to work is real (same process, same `environ`,
`bionic/mod.rs` does not shim `getenv`), but whether Roblox's code explicitly
disables that via `CURLOPT_PROXY` was not observed and cannot be without
tracing a signed-in client. It does not matter for anything built here: the
decision not to ship an `http_proxy`-shaped setting rests on `RtcIoRna` (the
real-time game transport) not being HTTP at all, which holds regardless.

**A measurement trap this work tripped over and is worth adding to the list
above:** `CORDIAL_PROFILE_ROOT` was being guarded by three *different*,
mutually unaware mutexes — one each in `profile.rs`, `profile_switcher.rs`,
and (new, in this change) `launch.rs`. Each looked correct in isolation and
none of them stopped a different file's tests setting the same process-wide
variable at the same moment. It surfaced as one failure in several runs of
`cargo test -p cordial-shell`, reading another test's scratch directory back
mid-assertion — exactly the "passed anyway on the first run" shape
`profile.rs`'s own tests already warn about. Fixed by sharing one mutex
(`crate::PROFILE_ROOT_ENV`, declared in `main.rs`) across every file in that
binary that touches the variable. If a future file needs to point
`CORDIAL_PROFILE_ROOT` at a scratch directory in a test, use that one rather
than adding a fourth private mutex that looks like it works.

## A local Sober issue corpus for triage (ADR-017)

`tools/sober-corpus/` is a Deno tool, not Rust, and it does not touch the
engine — worth saying plainly because everything else in this file does.
It pulls vinegarhq/sober's issue tracker (another Roblox-on-Linux project,
closed source, so its GitHub repo is purely an issue tracker) into a local,
gitignored, PII-redacted corpus. Sober's tracker is prior art: real users
hitting real problems on the same engine Cordial loads, with a
maintainer's actual answer attached. `just sober-corpus-fetch` pulls it;
`just sober-corpus-derive` filters it down to the cases with a substantive
maintainer reply. Read `tools/sober-corpus/README.md` for day-to-day use
and ADR-017 for the reasoning.

**Run and verified, this session, not assumed:** a cold run against the
live tracker completed in 91.9s, 22 pages, ~44 GraphQL points of a
5,000/hour budget, and produced 2,195 issues (2,194 at the time the
original version of this tool was measured elsewhere; the tracker gained
one issue in the interim, which is itself a small proof the fetch is
talking to the real, current API). SIGKILLing it mid-run (confirmed dead:
exit 137) and re-running showed "Resuming an interrupted pass: 3 page(s) /
300 issue(s) already done this pass" and continued from page 4 rather than
restarting — the checkpoint scheme works as designed. A warm re-run with
nothing new to fetch cost one page, 2 points, 4.1s. `grep`ing the full
corpus for `/home/` turned up zero unredacted username paths (1,786
occurrences of the redaction marker, one benign non-match that was a
literal `"me"` string in a user's own malformed `$HOME`, not a real
username). Cross-checked against `gh api repos/vinegarhq/sober/pulls
?state=all` — zero of the repo's 20 real pull request numbers appear among
the 2,195 fetched issue numbers, confirming the GraphQL `issues` connection
this fetcher uses does not leak pull requests the way REST's `/issues`
endpoint would.

**Dropped on purpose:** an LLM-scoring harness (`evaluate.ts`, `model.ts`,
`sampling.ts`, a Cordial-context builder) existed alongside the fetcher in
the project this was ported from. It called an external LLM API to
auto-judge diagnoses against the derived set, and the founder explicitly
cancelled it ("No openrouter"). It is not in this tree and nothing here
depends on it — what ships is the fetcher and the maintainer-reply quality
filter that makes the raw corpus worth searching by hand.

## The application ID, and why it is not org.cordial.Cordial

**It was, until 2026-08-05, and that was a claim on a domain this project does
not own.** `cordial.org` was registered on 1999-04-16, is held through InterNetX
GmbH with `clientTransferProhibited` set, resolves to 185.148.170.48 behind
iwelt.de nameservers and does not expire until 2027-04-16. It is a
twenty-seven-year-old domain in active use. **"Just register cordial.org" is not
on the table**, and anyone who assumes it is will spend an afternoon finding that
out — which is the only reason this section still exists now that the rename is
done.

It mattered because **Flathub requires an application ID over a domain or forge
account you demonstrably control**, and rejects a submission claiming one it does
not. It is not a formality: the ID is what a user's machine trusts for the
lifetime of the install.

The ID is now **`io.github.luohoa97.Cordial`**, which needs no domain, matches
the homepage, and is what `<developer id="io.github.luohoa97">` in the metainfo
had been saying all along.

**It was done on the same day the remote first went live, on purpose.** A rename
after a package has users is a support burden; before, it is a `git mv` and a
sed. If you are reading this because you want to move to a real domain later,
that is fine — buy it first, and expect the cost below rather than the cost
above.

**What a rename touches**, recorded because the next one will need it:

- `app-id` in the manifest, and `APP_ID` in `.github/workflows/flatpak.yml`
- the manifest, desktop, metainfo and **both** icon filenames — all of which must
  match the ID, and one of which is the README banner rather than the app icon
- `<id>` and `<launchable>` in the metainfo
- `const APP_ID` in `crates/cordial-shell/src/main.rs`, which is also what makes
  Cordial single-instance
- two `include_str!` paths that pin the desktop file's contents from tests
- the `Icon=` URL in `packaging/cordial.flatpakrepo`
- the README's install, uninstall and plugin-directory paths
- **user data**, which is the one that bites. A Flatpak's data lives at
  `~/.var/app/<app-id>/`, so a rename orphans every profile, sign-in and
  extracted Roblox build behind it. Nobody had any at the time of this one. Next
  time somebody will, and they are owed either a migration or a release note
  saying plainly what is being left behind — and since [ADR-012](adr/ADR-012-profiles-and-instances.md)
  holds profiles under an `flock`, a migration running while an instance is up is
  its own problem.

**Do not do a blanket `sed` over the tree and call it done.** This rename did,
and it rewrote prose in this very file that was *about* the old identifier,
turning a true sentence into a false one. Grep the diff for the new string in
running text, not just in code.

## Flathub, and why it is not the plan

**Flathub's generative-AI policy does not allow applications containing
AI-generated or AI-assisted code, documentation, or any other content**, and it
extends to the submission itself: the pull request, manifest, metadata, patches,
build scripts and every review comment on it must not be LLM-generated either.
Submissions that violate it can be rejected without further review, and repeat
violations can earn a permanent ban.

**Cordial is squarely inside that.** Large parts of the tree, this document
included, were written with an LLM, and the git history says so in
`Co-Authored-By` trailers on dozens of commits. That was recorded deliberately
and it should stay recorded.

So the honest position is: **the GitHub Pages remote is Cordial's distribution
channel**, not a waiting room. Anything in the tree that reads as "until we get
on Flathub" is wrong and should be corrected where you find it.

The policy does say **exceptions may be granted for mature, well-maintained
projects.** That is the only route, and it is a route that starts with saying
plainly what is in the tree, in a pull request a human wrote. It is not a route
that starts with rewriting history to remove the trailers — that is deceiving the
reviewers the policy exists to serve, and it would cost this project the one
property that makes its claims worth anything.

**If somebody does pursue an exception**, three technical things still stand in
the way and are worth fixing regardless, because they are what a self-hosted
remote wants anyway:

1. ~~**The build needs the network**~~ **Done**
   ([issue #3](https://github.com/luohoa97/cordial/issues/3)). Both halves are
   pinned now: `libjnivm` and `mcpelauncher-linker` as `git` sources by commit,
   and all 212 crates as `archive` sources carrying the sha256 that was already
   in `Cargo.lock`, generated into `packaging/cargo-sources.json` by
   `packaging/cargo-sources.py`. `--share=network` is gone from
   `build-options.build-args`, and the compile now runs with the network
   unshared — measured with a control, as a manifest pair differing only in
   `build-args`: without it a build-command gets `getaddrinfo` failure, a
   refused TCP connect and no routes; with it, all three succeed. Note that
   probing the *build directory* with `flatpak build` answers the wrong
   question, because that reads the finished `metadata` and the finish-args
   include `--share=network` for the game itself; that mistake was made here
   before the manifest pair replaced it.
   The generator is stdlib-only rather than `flatpak-builder-tools`'
   `flatpak-cargo-generator.py`, because every dependency here is a registry
   crate and the checksum for one is the lock file's own; a git dependency
   would make it exit rather than emit a list quietly missing that crate.
   A CI step regenerates the list and fails on a diff, which is the guard
   against the one way this arrangement breaks.
2. ~~**The application ID.**~~ **Done** — `io.github.luohoa97.Cordial`, see the
   section above.
3. **No screenshots.** The metainfo has none, and Flathub's linter requires at
   least one. Cheap, and worth having for the software-centre listing on the
   existing remote whatever happens with Flathub.

**What would not have stopped you, for the record:** being a third-party Roblox
client is not itself disqualifying — Sober ships on Flathub as
`org.vinegarhq.Sober` — and Cordial's case is the easier one, since it ships no
Roblox code, asset or APK at all and the user supplies the client where Sober
fetches it. That was never the obstacle. The AI policy is.

**Checked again on 2026-08-27, against the primary sources rather than repeated
from memory**, because a claim this load-bearing for a maintainer's week is
worth re-verifying rather than trusting the paragraph above on faith:

- `docs.flathub.org/docs/for-app-authors/requirements`, "Generative AI policy"
  section, quoted directly: *"Applications containing AI-generated or
  AI-assisted code, documentation, or any other content are not allowed"*, with
  *"exceptions may be granted for mature, well-maintained projects"* and no
  published criteria or application process for that exception beyond asking —
  case by case, in a GitHub issue on `flathub/flathub` or the Flathub Matrix
  room, per public reporting on the policy (effective 2026-05-29). Confirms the
  paragraph above is still accurate a season later, not that it always will be.
- **Sober's own published manifest**, `flathub/org.vinegarhq.Sober`, fetched and
  read directly: `finish-args` grants `--share=network` with the comment "Both
  Sober & Roblox require network access to work. Non-optional", and the
  manifest contains no `extra-data` source for the Roblox client at all. So
  Sober does not smuggle Roblox in at build time through the one Flathub
  mechanism built for non-redistributable content (`extra-data`) — it fetches
  the proprietary APK itself, over the network, after install, at runtime,
  exactly the shape `crates/cordial-update` uses. This is the strongest
  available evidence that the runtime-download shape is not what Flathub's
  build-from-source rule is policing, because a project doing precisely that
  has been live on the store throughout. It does not settle every question a
  reviewer might raise — a submission is still a human decision — but "we
  cannot know until we ask" is no longer the honest position on this one point.

## Traps that have already caught people

**Do not use present counts as a frame rate.** Every figure recorded before
2026-08-02 is an idle throttle integrated over a window, and several were quoted
as evidence.

**Do not measure timing under `WAYLAND_DEBUG=1`.** Three findings taken that way
vanished on untraced repeats minutes later.

**`CORDIAL_TRACE=1` aborts the engine.** It wraps variadic functions ABI-unsafely.

**`/proc/locks` names the wrong process.** Its PID column is whoever *acquired*
the lock, which `Claim::hand_to` makes the launcher — and the launcher has
usually exited. Scan `/proc/*/fd` instead. Observed: `/proc/locks` naming a PID
that no longer existed while a live process held the descriptor.

**Cumulative counters are not rates.** `pgsteal_kswapd` and friends integrate
since boot; reading one as a rate produced a confident and wrong diagnosis of
system-wide thrashing in this very project's history. Sample twice.

**`mutter --headless` segfaults** within a second of Cordial's window mapping,
on unmodified HEAD, with and without GPU rendering, while `gtk4-demo` in the
same nested compositor runs indefinitely. AGENTS.md offers nesting a headless
compositor as the way to drive Cordial's own window without touching the
developer's session, and it does not currently work. That is why
`crates/cordial-runtime/examples/pointer_capture_probe.rs` exists.

**Never synthesise input at the compositor.** `XTestFake*`, `ydotool`,
`wlr-virtual-keyboard`, the RemoteDesktop portal — all land on whatever has
focus, which is the developer's session. This has hijacked a developer's cursor
once already, mid-session.

**`CORDIAL_TRACE_PATHS=1` does not trace `dlopen`.** It wraps nine filesystem
calls — `stat`, `lstat`, `access`, `opendir`, `realpath`, `readlink`, `fopen`,
`open`, `statvfs` — and nothing else. A VR investigation used its silence as
proof the engine never tried to open a VR runtime library; it was never capable
of showing that either way. Retracted in `docs/analysis/vr-reachability.md`.

**A background task's reported exit code is not the build's exit code.** Three
times in one day a task reported success while the captured `BUILD_EXIT` was
101. Capture the exit status into the log and read it from there.

**A subagent's pasted build output is not proof it built.** One reported success
with real pasted output that was a cached replay from before it created a file
it then forgot to declare; `cordial-runtime` did not compile at all. The check
that works is `grep "Compiling <crate>"` in the log — a `Finished` line with no
`Compiling` line above it is not a build.

**One whole class of error, which is most of the above.** On 2026-09-16 seven
conclusions were reached and retracted in a day, and every one was the same
shape: *an instrument that could not distinguish two states, reported as a
finding.* `grep -iE "quest"` matching `Request`. A grep run against `main` when
the work was on another branch, read as "nothing there". `df` straight after
`rm -rf` on btrfs with `discard=async`, which reclaims lazily. `grep -c` exiting
1 on zero matches and killing an `&&` chain before its later steps ran. `head -4`
on a Python traceback, cutting off the exception. **Before believing a negative,
ask what that instrument prints when the answer is yes.**

**Two test failures are not regressions.**
`android::accessibility::tests::connecting_registers_a_root_object_a_real_at_spi_client_can_read`
needs a real AT-SPI bus and fails in any container without one.
`secrets::tests::a_plaintext_store_is_adopted_and_destroyed` waits five seconds
on gnome-keyring and times out under parallel load; it passes alone in 0.09 s.
Re-run before believing that one.

## Layout

    crates/cordial-linker-sys  builds the C++ side: bionic linker port, shims
    crates/cordial-runtime   the loader, bionic shim, Android framework layer
    crates/cordial-shell     the launcher; also owns the shared window definition
    crates/cordial-plugins   registry, dependency resolution, unpacking
    crates/cordial-update    version check, download, verification, metered
    native/                  C++ shims: OpenSL ES, PipeWire, Java classes
    third_party/             the AOSP bionic linker port
    docs/adr/                decisions, including the reversed ones
    docs/traces/             a logcat capture of the same APK on real Android

**`docs/traces/` is the single most under-used thing in this repository.** Grep
it before disassembling anything. Note that the startup log is gzipped, so a
plain `grep -r` silently misses it — use `zgrep`, and do not read a zero hit as
evidence of absence.

## The two profile modules

`cordial_shell::profile` and `cordial_runtime::profile` implement the same
contract twice. That is not a design; `cordial-runtime` depends on
`cordial-shell` for `host_window`, so the dependency cannot be inverted without
a cycle. The shell's copy is the live one — `cordial-run` never calls its own.
Unifying them is a genuinely good first contribution.

## A whole class of bug: hooks that register and never bind

**libjnivm binds by descriptor, and a mismatch fails silently in both
directions.** The hook registers, the symbol resolves, and the engine still
reports `Constructed Unresolved symbol` — or worse, calls a default and gets a
zero. `tools/dex_method.py`'s docstring has warned about this since it was
written; what is new is that **two live instances were found in one evening**,
both in code that had been committed and believed to be working. The first of
them was a misreading:

**`LocalStorageManager.getAllocatableBytes` is an instance method**, by the dex's
`ACC_STATIC` bit, and is hooked as one. A JNI trace line with a `java/lang/Class`
receiver names the receiver's class and does not show that a call is static.

**`GameActivity.getWindowInsets`/`getWaterfallInsets` return the wrong type.**
They are hooked correctly, as instance methods on the right class, and they still
do not bind: the hooks return `std::shared_ptr<Object>`, so libjnivm registers
`(I)Ljava/lang/Object;` while the engine looks up
`(I)Landroidx/core/graphics/Insets;`. **The insets work has therefore never taken
effect**, months after it was committed and while it was being cited in the
fullscreen investigation.

*The fix for that one is not in the tree.* Moving `Insets` into a shared header so
both files have the complete type made the process abort at `JNI_OnLoad` with
"Rust cannot catch foreign exceptions" — almost certainly a duplicate class
registration once the type appears in two translation units. Reverted rather
than shipped. **Anyone attempting it again should check the run actually
started**: the aborted build reported *zero* unanswered JNI methods, which looks
like a total fix and means the opposite.

**The general rule this suggests:** if a hook must return a specific Java class,
the C++ return type has to *be* that class. `Object` is not a wildcard, and
nothing warns you.

## What Cordial does not answer, measured rather than derived

`docs/analysis/unanswered-jni-observed.tsv` — 19 distinct methods across 9
classes, from one traced run that joined a game and played to the 304. Notable:
`NativeGLJavaInterface` accounts for 6 (purchases, advertising id, analytics
callback, VR, save-image), `GameActivity` for 4 (including the two insets above,
which are the bug rather than a gap), and `ActivityThread`, `JNIBaseUrlSetter`,
`JNIAppRestarter`, `CookieProtocol.setCookie` and
`NetworkUtils.getPublicIPv4Addresseses` one each.

Only 2 of the 648 generated libc stubs were called: `ZSTD_trace_compress_begin`
and `ZSTD_trace_decompress_begin`. **Those are not gaps.** They are zstd's
tracing hooks, imported by `libzstd-jni` as well as by the engine, and returning
zero is what "not tracing" means to zstd — demonstrated by 324 calls to
`decompress_begin` in one run with every asset decompressing correctly.

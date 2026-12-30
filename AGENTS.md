# AGENTS.md

Instructions for any coding agent working in this repository. Human contributors
should read [CONTRIBUTING.md](CONTRIBUTING.md).

Cordial loads Roblox's official Android x86-64 `libroblox.so` natively on Linux:
a ported AOSP bionic linker, a bionic/glibc shim, libjnivm in place of Android's
ART, and a framework layer that answers the calls the client makes into the
platform.

This file is the rules. The reasons and the incidents behind them are in
[`docs/agents/`](docs/agents/).

## Reach for the MCP first

**`tools/cordial-mcp.py` is how this client is driven, inspected and debugged.
Prefer it to anything you would otherwise write yourself.**

```bash
just dev --play      # opens the window and starts playing, no button press
just mcp             # what an agent's MCP configuration runs; finds the socket itself
```

**`just mcp` looks only under its own `XDG_DATA_HOME`, and takes the newest
socket there.** For a client with its own data root (see
[Practical cautions](#practical-cautions)), start it with the same
`XDG_DATA_HOME`, or as `just mcp --socket PATH`. Otherwise it misses your client
and may drive the user's.

- `cordial_screenshot` reads the engine's swapchain, so occlusion does not
  matter. It cannot see the GTK editor over a focused TextBox;
  `cordial_textbox` is the only readback of typed text.
- `cordial_info` twice, a few seconds apart, is the best test for a wedged
  client: the present count stays fixed. It counts Vulkan presents only. On
  OpenGL ES it stays at 0 in a healthy client, and there is no screenshot; in VR,
  read `xr_frames` instead.
- `cordial_fps` measures a frame rate and drives input while it does.
- `cordial_loopers` separates a stuck client from an idle one.
- `cordial_log_filter` changes what a running client logs, without a restart.
- `cordial_backtrace` quotes CPU beside the stacks; `cordial_debugger` runs
  arbitrary debugger commands.
- `cordial_click`, `_move`, `_key`, `_text`, `_scroll` drive Cordial's own input.
  Coordinates and pixels only: Roblox publishes no accessibility tree, and
  engine introspection is ruled out (ADR-001, ADR-003).

**Write a bespoke harness only when the MCP genuinely cannot answer the
question, and say why in the commit.** More: [docs/agents/mcp.md](docs/agents/mcp.md),
[ADR-019](docs/adr/ADR-019-development-control-surface.md).

## The one rule

**Search `docs/traces/` before disassembling anything, and use `zgrep`.** It
holds a logcat capture of the same APK on real Android, so what the engine
expects is a lookup, not an investigation. The capture is gzipped, so plain
`grep` skips it without saying so. Conclusions from reading the stripped binary
have repeatedly been wrong; conclusions from running something have held.

## Search Sober's issues before investigating a user-facing bug

`tools/sober-corpus/data/raw.jsonl` is a local copy of Sober's tracker
([ADR-017](docs/adr/ADR-017-sober-issue-corpus.md)). Sober runs the same engine
on the same kind of desktop. The file is not committed: in a fresh clone or
worktree, fetch it with `just sober-corpus-fetch`.

```bash
python3 - <<'EOF'
import json, re
pat = re.compile(r'textbox|cannot see.*typ', re.I)
for line in open('tools/sober-corpus/data/raw.jsonl'):
    d = json.loads(line)
    if pat.search(str(d.get('title',''))):
        print(d['number'], d.get('state'), d['title'])
EOF
```

**Read the comments, not just the title, and check whether it was actually
fixed.** `CLOSED` there often means closed by inactivity.

## Verify by running. Do not report what you have not observed

- **Never state a result you did not see.** Run it and paste what it printed. If
  you cannot run it, say that plainly.
- If a claim cannot be tested, label it **`INFERRED`** in the comment and in the
  pull request. Presenting it as established is not acceptable.
- Stability and timing claims need **repetition**. One clean run is not a result.
- Use a **control**: the behaviour changes when your change is turned off, in
  the same session.
- If something written down is wrong (a comment, `docs/NEXT.md`, an ADR), **say
  so plainly and correct it**.

## Which issue this is

Use the templates in `.github/ISSUE_TEMPLATE/`; their required fields carry the
diagnostics.

| Shape | Template | Recognise it by |
|---|---|---|
| A new Roblox build fails to load, or needs symbols we lack | `roblox_update.yml` | `cannot locate symbol` at load, or a called stub on exit |
| An Android expectation is unanswered, so a feature silently does nothing | `broken_feature.yml` | `Constructed Unresolved symbol` in the jnivm log |
| Something Cordial or a plugin should be able to do | `feature.yml` | No engine call is involved |
| Cordial misbehaves at something it already does | `bug_report.yml` | It used to work, or clearly should |
| You established or disproved something | `finding.yml` | The output is knowledge, not code |

**Missing symbols.** To find what a build needs that the stub table lacks:

```bash
just symbols /path/to/lib/x86_64      # the folder that holds libroblox.so
```

Ordinary libc and libm imports resolve from the host without that file
([ADR-034](docs/adr/ADR-034-symbol-resolution-asks-the-library.md));
regenerating it is housekeeping. A symbol nothing can answer still stops the
client by name, deliberately, and a missing data symbol fails at load time.

## Never make a stub lie

A stub that returns success is worse than one that returns failure: the engine
proceeds on an untrue answer and fails somewhere unrelated. Report failure, as
`native/opensles.cpp` does with `SL_RESULT_FEATURE_UNSUPPORTED`.

More on the sections above: [docs/agents/investigating.md](docs/agents/investigating.md).

## Permanently out of scope

**No in-process code execution against the Roblox process.** No hooking, no
memory patching, no injected script environment, and no API by which a plugin
could request one. Not disabled but *absent*, so a fork has no primitive to
re-enable. [ADR-001](docs/adr/ADR-001-in-process-hooking.md),
[ADR-003](docs/adr/ADR-003-plugin-isolation.md).

**No Roblox code, ever.** No APK, asset, or decompiled material committed,
vendored, or pasted into an issue. Observing a running binary is fine (call
order, load order, argument shapes, syscalls, timing, method prototypes declared
in the dex). Transcribing a decompilation of *how it implements* something is
not. Any `decompiled/` directory is off-limits.

**No client-side integrity flags, watermarks, or obfuscation-as-security.**

Asset overlays **are** in scope, non-destructively and off by default
([ADR-010](docs/adr/ADR-010-plugin-asset-overlays.md)).

## Plugin capabilities expose effects, not channels

A plugin never receives a socket, a D-Bus connection, or a file descriptor.
Cordial holds the permission and performs the effect; the plugin sends a payload.
A broker is a payload type and an effect. If a proposed capability needs a design
document, it is too broad and wants splitting.
[ADR-007](docs/adr/ADR-007-host-resources-are-brokered.md).

## The ADRs are the decision record

Search `docs/adr/` for your topic, and read what it finds, before proposing
something: `git grep -il WORD docs/adr`. **Arguing with an ADR is welcome**;
quietly contradicting one in code is not. If a change makes an ADR wrong, update
it in the same change, and mark the old one superseded rather than deleting its
reasoning.

Before numbering a new ADR, check the open pull requests as well as `main`:
branches have taken the same number several times.

## Style

Read the surrounding file before writing and match its voice.

**Comments**

- A comment states what is true now and why the code must be this way, usually
  in one to three sentences.
- Dates, who reported it, earlier wrong explanations and measurement logs go in
  an ADR or `docs/analysis/`, linked in one line.
- A wrong comment is replaced, not annotated. The retraction goes in the commit
  message or the ADR.
- A trap that would catch the next editor stays in the code.

British-ish prose. No emoji in code or comments. No bullet-list comment blocks.
A comment that lies costs more than no comment.

**Commit messages are short.** A subject line and a few lines of body: what
changed, what you measured, what is still unverified. Reasoning, controls,
alternatives and history belong in an ADR; link it.

**Do not paste the conversation into them.** No quotes from chat, chat handles
or screenshots. Write the fact: which symptom, on what, and what the run showed.

## Documentation is part of the change, not after it

- **If a change makes a document wrong, fix it in the same change.**
- **Document what exists, never what is planned.** Where something does not
  exist, say so.
- **Check the claim against the thing, not against your memory of it.**
- A commit message is documentation: no unobserved results in it.
- **A user page says what to do; the ADR says why.** Lead with what the feature
  does and how to use it, then what is broken. Reasoning, history, measurements
  and retractions go in the ADR, linked in one line. Anything the reader acts on
  stays: commands, paths, Settings labels, and `INFERRED`.
  [`docs/plugins-overview.md`](docs/plugins-overview.md) is the model.
- **The README has a length ceiling.** It is a short description, install, FAQ.
  Add one or two lines and link out; anything needing a paragraph needs a file.
- **Write so it reads as though somebody read it.** Length and exhaustiveness
  are most of what makes writing read as generated.
- **Release notes say what is broken**, and are addressed to somebody who just
  installed the version: what they can do and what will bite them. How it was
  fixed goes in the commit, or an ADR. `CHANGELOG.md` stops at 0.6.0 and is kept
  as history.

| Where | For |
|---|---|
| `README.md` | Somebody deciding whether to install it, then installing it |
| `docs/plugin-api.md`, `plugins/README.md` | Somebody writing a plugin |
| `docs/adr/` | Somebody about to contradict a decision |
| `docs/analysis/`, `docs/NEXT.md` | Somebody continuing an investigation |
| `docs/releases/` | Somebody who just installed it and hit something |

**`docs/` is also the docs site.** Pages listed in `docs/docs.json` are published
by Mintlify from a generated `mintlify` branch; never edit that branch. Internal
notes go in `docs/.mintignore`. Write plain Markdown that reads well on GitHub;
`tools/docs-site/build.py` translates:

- `> [!NOTE]`/`[!TIP]`/`[!WARNING]`/`[!CAUTION]`/`[!IMPORTANT]` callouts
- `<details><summary>` for an accordion
- `<!-- steps -->`/`<!-- tabs -->` regions, one heading per step or tab
- `<!-- cards -->` around a `- [Title](page.md): text` list
- the page's `#` heading plus `<!-- description: ... -->` and `<!-- icon: ... -->`
  for frontmatter

Keep links relative with `.md`. A published page must parse as MDX: a
`<placeholder>` or a `{` goes in backticks that open and close on the same line,
and code blocks are fenced, not indented. CI runs `mint validate` and
`mint broken-links` on changes to `docs/`.

More: [docs/agents/writing.md](docs/agents/writing.md).

## Build and test

```bash
cargo build --release      # Clang required; AOSP bionic does not build with GCC
just check                 # formatting, Clippy, build and tests, as CI runs them
```

`just check` must pass before a pull request. Run it; do not assume. It tests with
the web view and VR on, so it needs WebKitGTK and Boost's headers. Without `lld`
and `llvm` some VR tests are ignored, and without Deno the plugin tests skip
themselves and still pass. Any Clippy warning fails it; CI pins the Rust version,
so a newer one here can report more. While working, `cargo test -p CRATE` is
quicker.

**A plain `cargo build` or `cargo test` has no web view and no VR**, though every
package ships both. Its web windows open in the browser, which is not a bug. To
get them, add
`--features cordial-shell/webview,cordial-runtime/webview,cordial-runtime/vr`.

A change to the launcher or to a window also needs
`tools/display-tests.sh --workspace`, with those features and `weston` installed.

**Two builds must never share one `target/`.** It produces code that looks
compiled and has no effect. Give a worktree its own `CARGO_TARGET_DIR` on disk
and delete it afterwards. If a symbol visible in the source is undefined at link
time, check the `.o` timestamp under
`target/*/build/cordial-linker-sys-*/out/build` and whether anything else was
building.

Running the client needs an APK the user supplies. On the development machine it
is at
`~/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk`,
with the extracted library at `~/.cache/cordial/lib/x86_64`. **Look there before
concluding no APK exists.**

```bash
cargo run --release --bin cordial-run -- \
  --lib-dir /path/to/lib/x86_64 --apk /path/to/base.apk \
  --host-libc --game-activity --run 30
```

Useful switches: `CORDIAL_LOG=input::text=trace`,
`CORDIAL_LOG=linker::paths=trace`
([ADR-075](docs/adr/ADR-075-one-log-filter.md)), `--dump-classes <file>`.
**`CORDIAL_TRACE=1` aborts the engine.** Do not reach for it.

## Do not use present counts as a frame rate

Presents drop to 1.0 a second when idle: that is a throttle, not a frame rate.
If you need a frame rate, **drive input for the whole measurement** and report
the input rate beside it. `cordial_fps` does both.

**Do not measure timing under `WAYLAND_DEBUG=1`.** It changes what it measures.

## Say which build you are talking about

Quote the full window title, `Cordial <version> (<commit>[-dirty])`, or better
the block from `cordial --diagnostics`, in any report. A release build has no
commit in it, except that a stable Flatpak may. `-dirty` means built from a tree
with uncommitted changes. `Cargo.toml` is the version, and CI refuses a tag that
disagrees with it (`crates/cordial-host-core/src/version.rs`).

## Ask a debugger before you theorise

On a frozen client, `cordial_backtrace` or `thread apply all bt` is the fastest
answer there is. Installing and using lldb and gdb:
[docs/agents/debugging.md](docs/agents/debugging.md).

- **A one-frame backtrace is not an answer.** lldb cannot unwind some glibc
  syscall frames; retry with gdb.
- **Read the main thread, and quote the process's CPU beside the stack.** Polling
  and blocked looks identical in a backtrace.
- A thread named `zruntime` in `epoll_wait` is zbus, idle. It is not the looper.
- **Zero CPU does not disprove a deadlock.**
- Sample twice.

## Practical cautions

**Kill only processes you started, by PID.** Never `$PPID`: a test script's
parent can be the user's `systemd --user`, and killing that logs them out. Never
`pkill -f` or `pgrep -f` with a Cordial pattern, which also match the shell
running them. `pgrep -x cordial-run` finds nothing, because the engine renames its
main thread. `pidof cordial-run` works, and lists the user's own client too.

**Never print a sign-in.** A Roblox cookie is full access to the account, and a
transcript or a log keeps it. Do not run `secret-tool search`: it prints the
secrets along with their names.

**Never synthesise input with `XTestFake*`, `ydotool`, `wlr-virtual-keyboard`,
the `RemoteDesktop` portal, or anything else that injects at the compositor.**
It lands on the developer's session. To drive Cordial's own input call
`input::pass_key_event`/`input::pass_text`. To drive another window, or to test
with real input devices:

- nest a headless compositor with `tools/headless_compositor.py`, not a new
  config ([ADR-077](docs/adr/ADR-077-headless-harnesses-ask-for-capabilities-not-a-compositor.md));
- to type real keys at Cordial's widgets, hold the virtual devices open with the
  clients from `tools/build-wl-holders.sh`; `wlrctl` and `swaymsg` exit too soon.
  `tools/text-input-e2e.py` is the worked example.

**Do not test with an account anyone cares about**, and keep test accounts on a
separate IP.

**Give your runs their own data root.** A profile is held by one instance at a
time, so a second launch against it exits 3 with `already open in another Cordial
client`. That is the lock working. Redirect **all three** variables, on disk
rather than `/tmp`, and delete the directory when you are done. Redirecting only
`XDG_DATA_HOME` has lost a real build store.

```bash
XDG_DATA_HOME=~/.cache/cordial-agent-<yours>/data \
XDG_CACHE_HOME=~/.cache/cordial-agent-<yours>/cache \
XDG_CONFIG_HOME=~/.cache/cordial-agent-<yours>/config just client --run 30
```

Start a test shell under its own `dbus-run-session`, or it owns
`io.github.luohoa97.Cordial` on the real bus and the user's Cordial will not
start. Give that bus a private `XDG_RUNTIME_DIR` as well (mode 700, a short path,
`WAYLAND_DISPLAY` absolute), or it can replace the desktop's accessibility socket.
`CORDIAL_PROFILE_ROOT` moves `profile.rs` for unit tests only, not the
client. More: [docs/agents/testing.md](docs/agents/testing.md).
